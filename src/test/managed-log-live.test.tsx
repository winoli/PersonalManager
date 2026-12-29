import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

const listenMock = vi.hoisted(() => vi.fn())
const invokeMock = vi.hoisted(() => vi.fn())
const eventState = vi.hoisted(() => ({
  logListener: null as ((event: { payload: unknown }) => void) | null,
  unlisten: vi.fn(),
  otherUnlisten: vi.fn(),
}))

vi.mock('@tauri-apps/api/event', () => ({ listen: listenMock }))
vi.mock('@tauri-apps/api/core', () => ({ invoke: invokeMock }))

import type { ShellPort } from '@/components/shell/contracts'
import type { LogEntryDto } from '@/api/client'
import {
  logEntry,
  logPage,
  navSnapshot,
  pagesPort,
  renderApp,
  requestHistoryAttempt,
  requestHistoryExecution,
  requestHistoryItem,
  requestHistoryPage,
  serviceDetail,
  serviceSession,
  serviceSessionHistoryPage,
} from './helpers'

function basePort(): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
  } as ShellPort
}

function logAppendPayload(
  sessionId: string,
  entries: LogEntryDto[],
  registrationId = 't1',
): { payload: unknown } {
  return { payload: { sessionId, registrationId, entries } }
}

beforeEach(() => {
  // ServicePage 的日志定位依赖 scrollIntoView（jsdom 未实现）。
  Element.prototype.scrollIntoView = vi.fn()
  eventState.logListener = null
  eventState.unlisten.mockClear()
  eventState.otherUnlisten.mockClear()
  invokeMock.mockReset()
  listenMock.mockReset()
  listenMock.mockImplementation(
    async (event: string, handler: (e: { payload: unknown }) => void) => {
      if (event === 'pm-log-append') {
        eventState.logListener = handler
        return eventState.unlisten
      }
      // 其它通道（如 pm-invalidation）各回各的退订函数，互不混淆。
      return eventState.otherUnlisten
    },
  )
})

describe('受管日志实时增量（pm-log-append · 评审 2.2 前端）', () => {
  it('任务 run 日志：初始页后登记订阅（afterOffset 衔接游标），增量去重追加', async () => {
    const historyItem = requestHistoryItem({
      requestId: 'req-1',
      registrationId: 't1',
      execution: requestHistoryExecution({
        executionId: 'exec-1',
        attempts: [requestHistoryAttempt({ runId: 'run-1', logAvailable: true })],
      }),
    })
    const getRunLogPage = vi.fn().mockResolvedValue(
      logPage({
        entries: [
          logEntry({ seq: 0, offset: 0, text: 'line a' }),
          logEntry({ seq: 1, offset: 12, text: 'line b' }),
        ],
        byteCursor: 12,
        nextCursor: null,
        totalBytes: 12,
        eof: true,
      }),
    )
    const port = pagesPort({
      getTaskRequestHistory: vi
        .fn()
        .mockResolvedValue(requestHistoryPage([historyItem])),
      getRunLogPage,
    })
    const view = renderApp(basePort(), '/tasks/t1', { pagesPort: port })

    const row = await screen.findByRole('listitem', { name: '请求 req-1' })
    fireEvent.click(within(row).getByRole('button', { name: '查看日志' }))
    await waitFor(() => expect(getRunLogPage).toHaveBeenCalledWith('run-1', {}))
    expect(await screen.findByText('line b')).toBeInTheDocument()

    // 先监听事件，再以已加载的前向游标登记增量（衔接初始页，不丢行不重复）。
    expect(invokeMock).toHaveBeenCalledWith('subscribe_log_append', {
      kind: 'run',
      sessionId: 'run-1',
      afterOffset: 12,
    })
    expect(listenMock).toHaveBeenCalledWith('pm-log-append', expect.any(Function))

    // 与初始页重叠的批次：按 seq 去重合并，只新增 live line。
    eventState.logListener?.(
      logAppendPayload('run-1', [
        logEntry({ seq: 1, offset: 12, text: 'line b' }),
        logEntry({ seq: 2, offset: 20, text: 'live line' }),
      ]),
    )
    expect(await screen.findByText('live line')).toBeInTheDocument()
    expect(screen.getAllByText('line b')).toHaveLength(1)

    // 其它会话的增量不会串入本面板。
    eventState.logListener?.(
      logAppendPayload('run-2', [logEntry({ seq: 3, offset: 30, text: 'other line' })]),
    )
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(screen.queryByText('other line')).toBeNull()

    // 卸载：事件退订 + 后端登记取消。
    view.unmount()
    expect(eventState.unlisten).toHaveBeenCalledTimes(1)
    expect(invokeMock).toHaveBeenCalledWith('unsubscribe_log_append', {
      kind: 'run',
      sessionId: 'run-1',
    })
  })

  it('服务会话日志：kind=service 登记与退订；切换会话时取消旧会话登记', async () => {
    const getServiceLogPage = vi
      .fn()
      .mockResolvedValue(
        logPage({
          entries: [logEntry({ seq: 0, offset: 12, text: 'session line' })],
          byteCursor: 12,
          nextCursor: null,
          totalBytes: 12,
          eof: true,
        }),
      )
    const port = pagesPort({
      getServiceDetail: vi.fn().mockResolvedValue(
        serviceDetail({
          state: 'ready',
          summaryKind: 'running',
          currentSession: serviceSession({ sessionId: 'sess-1' }),
          allowedActions: [
            { action: 'start', allowed: false, reason: 'service is already running' },
            { action: 'stop', allowed: true },
            { action: 'restart', allowed: true },
          ],
        }),
      ),
      getServiceSessionHistory: vi
        .fn()
        .mockResolvedValue(serviceSessionHistoryPage([])),
      getServiceLogPage,
    })
    const view = renderApp(basePort(), '/services/s1', { pagesPort: port })

    const current = await screen.findByRole('region', { name: '当前会话' })
    fireEvent.click(within(current).getByRole('button', { name: '查看日志' }))
    await waitFor(() => expect(getServiceLogPage).toHaveBeenCalledWith('sess-1', {}))
    expect(await screen.findByText('session line')).toBeInTheDocument()
    expect(invokeMock).toHaveBeenCalledWith('subscribe_log_append', {
      kind: 'service',
      sessionId: 'sess-1',
      afterOffset: 12,
    })

    eventState.logListener?.(
      logAppendPayload('sess-1', [logEntry({ seq: 1, offset: 20, text: 'live session line' })], 's1'),
    )
    expect(await screen.findByText('live session line')).toBeInTheDocument()

    view.unmount()
    expect(invokeMock).toHaveBeenCalledWith('unsubscribe_log_append', {
      kind: 'service',
      sessionId: 'sess-1',
    })
  })

  it('登记失败（无事件桥/命令失败）时保持现有手动刷新行为，不伪造增量', async () => {
    invokeMock.mockRejectedValue(new Error('no bridge'))
    const historyItem = requestHistoryItem({
      requestId: 'req-1',
      registrationId: 't1',
      execution: requestHistoryExecution({
        executionId: 'exec-1',
        attempts: [requestHistoryAttempt({ runId: 'run-1', logAvailable: true })],
      }),
    })
    const getRunLogPage = vi.fn().mockResolvedValue(
      logPage({
        entries: [logEntry({ seq: 0, offset: 7, text: 'line a' })],
        byteCursor: 7,
        nextCursor: null,
        totalBytes: 7,
        eof: true,
      }),
    )
    const tailRunLog = vi.fn().mockResolvedValue(
      logPage({
        direction: 'forward',
        entries: [logEntry({ seq: 1, offset: 7, text: 'tail line' })],
        byteCursor: 16,
        nextCursor: 16,
        eof: false,
        totalBytes: 16,
      }),
    )
    const port = pagesPort({
      getTaskRequestHistory: vi
        .fn()
        .mockResolvedValue(requestHistoryPage([historyItem])),
      getRunLogPage,
      tailRunLog,
    })
    renderApp(basePort(), '/tasks/t1', { pagesPort: port })

    const row = await screen.findByRole('listitem', { name: '请求 req-1' })
    fireEvent.click(within(row).getByRole('button', { name: '查看日志' }))
    await waitFor(() => expect(getRunLogPage).toHaveBeenCalledWith('run-1', {}))
    expect(await screen.findByText('line a')).toBeInTheDocument()
    expect(invokeMock).toHaveBeenCalledWith('subscribe_log_append', {
      kind: 'run',
      sessionId: 'run-1',
      afterOffset: 7,
    })

    // 手动「刷新新日志」仍可用（现有回退行为保持）。
    fireEvent.click(screen.getByRole('button', { name: '刷新新日志' }))
    await waitFor(() => expect(tailRunLog).toHaveBeenCalledWith('run-1', { afterOffset: 7 }))
    expect(await screen.findByText('tail line')).toBeInTheDocument()
  })
})
