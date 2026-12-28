import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type { ShellPort } from '@/components/shell/contracts'
import {
  SAMPLE_TIME,
  logEntry,
  logPage,
  navSnapshot,
  pagesPort,
  renderApp,
  serviceDetail,
  serviceSession,
  serviceSessionDetail,
  serviceSessionHistoryItem,
  serviceSessionHistoryPage,
} from './helpers'

describe('服务日志定位与高亮', () => {
  it('点击“查看日志”后滚动到页底日志区并短暂高亮，焦点移到日志标题', async () => {
    const scrollIntoView = vi.fn()
    Element.prototype.scrollIntoView = scrollIntoView
    const port = pagesPort({
      getServiceDetail: vi.fn().mockResolvedValue(readyDetail()),
      getServiceLogPage: vi.fn().mockResolvedValue(
        logPage({
          entries: [logEntry({ seq: 1, offset: 1, stream: 'stdout', text: 'session line' })],
          byteCursor: 1,
          nextCursor: 1,
          eof: false,
          totalBytes: 20,
          byteLimit: 1024,
        }),
      ),
    })
    renderService(port)

    const current = await screen.findByRole('region', { name: '当前会话' })
    fireEvent.click(within(current).getByRole('button', { name: '查看日志' }))

    const logSection = screen.getByRole('region', { name: '日志' })
    await waitFor(() => expect(scrollIntoView).toHaveBeenCalled())
    expect(scrollIntoView).toHaveBeenCalledWith({ behavior: 'smooth', block: 'start' })
    expect(logSection).toHaveAttribute('data-highlight', 'log')
    const heading = within(logSection).getByRole('heading', { name: '日志' })
    expect(heading).toHaveAttribute('tabindex', '-1')
    expect(heading).toHaveFocus()

    // 高亮是短暂提示，随后自动移除。
    await waitFor(() => expect(logSection).not.toHaveAttribute('data-highlight'), {
      timeout: 4000,
    })
  })

  it('历史会话行点击“查看日志”同样定位到日志区并高亮', async () => {
    const scrollIntoView = vi.fn()
    Element.prototype.scrollIntoView = scrollIntoView
    const sess2 = serviceSessionHistoryItem({ sessionId: 'sess-2', logAvailable: true })
    const port = pagesPort({
      getServiceDetail: vi.fn().mockResolvedValue(readyDetail()),
      getServiceSessionHistory: vi
        .fn()
        .mockResolvedValue(serviceSessionHistoryPage([sess2])),
      getServiceLogPage: vi.fn().mockResolvedValue(logPage()),
    })
    renderService(port)

    const section = await screen.findByRole('region', { name: '历史会话' })
    const row = await within(section).findByRole('listitem', { name: '会话 sess-2' })
    fireEvent.click(within(row).getByRole('button', { name: '查看日志' }))

    const logSection = screen.getByRole('region', { name: '日志' })
    await waitFor(() => expect(scrollIntoView).toHaveBeenCalled())
    expect(within(logSection).getByText('正在查看会话 sess-2 的日志')).toBeInTheDocument()
    expect(logSection).toHaveAttribute('data-highlight', 'log')
  })
})

function basePort(overrides: Partial<ShellPort> = {}): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
    ...overrides,
  }
}

function renderService(port: ReturnType<typeof pagesPort>, path = '/services/s1') {
  return renderApp(basePort(), path, { pagesPort: port })
}

const readyActions = [
  { action: 'start', allowed: false, reason: 'service is already running' },
  { action: 'stop', allowed: true },
  { action: 'restart', allowed: true },
]

function readyDetail() {
  return serviceDetail({
    state: 'ready',
    summaryKind: 'running',
    currentSession: serviceSession({ sessionId: 'sess-live' }),
    allowedActions: readyActions,
  })
}

describe('4.4 服务历史会话', () => {
  it('历史会话首屏、游标分页、详情事件与查看日志/刷新新日志', async () => {
    const sess2 = serviceSessionHistoryItem({
      sessionId: 'sess-2',
      state: 'ready',
      summary: '第二次启动',
      durationMs: 30000,
      logAvailable: true,
    })
    const sess1 = serviceSessionHistoryItem({
      sessionId: 'sess-1',
      state: 'stopped',
      summary: null,
      finishedAt: '2026-12-26T01:02:33.000Z',
      exitCode: 0,
      logAvailable: false,
    })
    const getServiceSessionHistory = vi
      .fn()
      .mockResolvedValueOnce(serviceSessionHistoryPage([sess2], { nextCursor: 5 }))
      .mockResolvedValueOnce(serviceSessionHistoryPage([sess1]))
    const getServiceSessionDetail = vi.fn().mockResolvedValue(
      serviceSessionDetail({
        session: sess2,
        structuredEvents: [
          {
            id: 1,
            seq: 1,
            eventType: 'service.ready',
            payload: { url: 'http://127.0.0.1:8080/' },
            createdAt: SAMPLE_TIME,
          },
        ],
      }),
    )
    const getServiceLogPage = vi.fn().mockResolvedValue(
      logPage({
        entries: [logEntry({ seq: 1, offset: 1, stream: 'stdout', text: 'session line' })],
        byteCursor: 1,
        nextCursor: 1,
        eof: false,
        totalBytes: 20,
        byteLimit: 1024,
      }),
    )
    const tailServiceLog = vi.fn().mockResolvedValue(
      logPage({
        direction: 'forward',
        entries: [
          logEntry({ seq: 1, offset: 1, stream: 'stdout', text: 'session line' }),
          logEntry({ seq: 20, offset: 20, stream: 'stdout', text: 'later line' }),
        ],
        byteCursor: 40,
        nextCursor: 40,
        eof: true,
        totalBytes: 40,
        byteLimit: 1024,
      }),
    )
    const port = pagesPort({
      getServiceDetail: vi.fn().mockResolvedValue(readyDetail()),
      getServiceSessionHistory,
      getServiceSessionDetail,
      getServiceLogPage,
      tailServiceLog,
    })
    renderService(port)

    const section = await screen.findByRole('region', { name: '历史会话' })
    const row = await within(section).findByRole('listitem', { name: '会话 sess-2' })
    expect(getServiceSessionHistory).toHaveBeenCalledWith('s1', {})
    expect(within(row).getByText('sess-2')).toBeInTheDocument()
    expect(within(row).getByText('已就绪')).toBeInTheDocument()
    expect(within(row).getByText('日志可查看')).toBeInTheDocument()
    expect(within(row).getByText('耗时：00:30')).toBeInTheDocument()
    expect(within(row).getByText('第二次启动')).toBeInTheDocument()
    expect(within(row).getByText('手动')).toBeInTheDocument()
    expect(within(row).getByRole('button', { name: '查看日志' })).toBeInTheDocument()

    fireEvent.click(within(section).getByRole('button', { name: '加载更多' }))
    await waitFor(() =>
      expect(getServiceSessionHistory).toHaveBeenLastCalledWith('s1', { beforeId: 5 }),
    )
    const row1 = await within(section).findByRole('listitem', { name: '会话 sess-1' })
    expect(within(row1).getByText('sess-1')).toBeInTheDocument()
    expect(within(row1).getByText('已停止')).toBeInTheDocument()
    expect(within(row1).getByText('日志已清理')).toBeInTheDocument()
    expect(within(row1).queryByRole('button', { name: '查看日志' })).toBeNull()
    expect(within(section).queryByRole('button', { name: '加载更多' })).toBeNull()

    fireEvent.click(within(row).getByRole('button', { name: '查看详情' }))
    await waitFor(() => expect(getServiceSessionDetail).toHaveBeenCalledWith('sess-2'))
    const detail = await within(row).findByRole('region', { name: '会话 sess-2 详情' })
    expect(within(detail).getByText('def-s1')).toBeInTheDocument()
    expect(within(detail).getByText('#1 · service.ready')).toBeInTheDocument()
    expect(within(detail).getByText(/"url": "http:\/\/127\.0\.0\.1:8080\/"/)).toBeInTheDocument()

    fireEvent.click(within(detail).getByRole('button', { name: '查看日志' }))
    await waitFor(() => expect(getServiceLogPage).toHaveBeenCalledWith('sess-2', {}))
    const logSection = screen.getByRole('region', { name: '日志' })
    expect(within(logSection).getByText('正在查看会话 sess-2 的日志')).toBeInTheDocument()
    expect(await within(logSection).findByText('session line')).toBeInTheDocument()

    fireEvent.click(within(logSection).getByRole('button', { name: '刷新新日志' }))
    await waitFor(() => expect(tailServiceLog).toHaveBeenCalledWith('sess-2', { afterOffset: 1 }))
    expect(await within(logSection).findByText('later line')).toBeInTheDocument()
    expect(within(logSection).getAllByText('session line')).toHaveLength(1)
  })

  it('当前会话查看日志：首读失败可重试，展示降级/截断/摘要并仅保留受管流筛选', async () => {
    const getServiceLogPage = vi
      .fn()
      .mockRejectedValueOnce(new Error('服务日志不可读'))
      .mockResolvedValueOnce(
        logPage({
          entries: [
            logEntry({ seq: 0, offset: 0, stream: 'stdout', text: 'ready on 8080' }),
            logEntry({ seq: 14, offset: 14, stream: 'stderr', text: 'warn line' }),
          ],
          byteCursor: 0,
          nextCursor: null,
          eof: true,
          totalBytes: 30,
          byteLimit: 1024,
          loggingState: 'degraded',
          degradedReason: '磁盘空间不足',
          truncated: true,
          truncatedAt: SAMPLE_TIME,
          summary: '服务运行中',
        }),
      )
    const port = pagesPort({
      getServiceDetail: vi.fn().mockResolvedValue(readyDetail()),
      getServiceLogPage,
    })
    renderService(port)

    const current = await screen.findByRole('region', { name: '当前会话' })
    const logSection = screen.getByRole('region', { name: '日志' })
    expect(
      within(logSection).getByText('在上方当前会话或历史会话中选择“查看日志”，即可查看该会话的日志。'),
    ).toBeInTheDocument()

    fireEvent.click(within(current).getByRole('button', { name: '查看日志' }))
    await waitFor(() => expect(getServiceLogPage).toHaveBeenCalledWith('sess-live', {}))
    expect(within(logSection).getByText('正在查看会话 sess-live 的日志')).toBeInTheDocument()
    expect(await within(logSection).findByText('日志读取失败：服务日志不可读')).toBeInTheDocument()
    fireEvent.click(within(logSection).getByRole('button', { name: '重试' }))
    await waitFor(() => expect(getServiceLogPage).toHaveBeenCalledTimes(2))

    expect(await within(logSection).findByText('ready on 8080')).toBeInTheDocument()
    expect(within(logSection).getByText('摘要：服务运行中')).toBeInTheDocument()
    expect(within(logSection).getByText('日志记录已降级')).toBeInTheDocument()
    expect(within(logSection).getByText('原因：磁盘空间不足')).toBeInTheDocument()
    expect(within(logSection).getByText('已截断')).toBeInTheDocument()
    expect(within(logSection).getByText('已到最早日志')).toBeInTheDocument()
    expect(within(logSection).queryByRole('button', { name: '加载更早日志' })).toBeNull()
    const filters = within(logSection).getByRole('group', { name: '日志流筛选' })
    expect(within(filters).getByRole('button', { name: '全部，2 行' })).toBeInTheDocument()
    expect(within(filters).getByRole('button', { name: '标准输出，1 行' })).toBeInTheDocument()
    expect(within(filters).getByRole('button', { name: '错误输出，1 行' })).toBeInTheDocument()
    expect(within(filters).queryByRole('button', { name: /协议事件/ })).toBeNull()
    expect(within(filters).queryByRole('button', { name: /协议警告/ })).toBeNull()
  })

  it('详情迟到响应不覆盖新结果；详情读取失败显示错误', async () => {
    const sess2 = serviceSessionHistoryItem({ sessionId: 'sess-2' })
    const sess1 = serviceSessionHistoryItem({ sessionId: 'sess-1', state: 'stopped' })
    const sess3 = serviceSessionHistoryItem({ sessionId: 'sess-3', state: 'stopped' })
    const pending: Array<(detail: ReturnType<typeof serviceSessionDetail>) => void> = []
    const getServiceSessionDetail = vi.fn((sessionId: string) => {
      if (sessionId === 'sess-2') {
        return new Promise<ReturnType<typeof serviceSessionDetail>>((resolve) => {
          pending.push(resolve)
        })
      }
      if (sessionId === 'sess-3') {
        return Promise.reject(new Error('会话记录已过期'))
      }
      return Promise.resolve(
        serviceSessionDetail({
          session: sess1,
          structuredEvents: [
            {
              id: 2,
              seq: 2,
              eventType: 'second.event',
              payload: { ok: true },
              createdAt: SAMPLE_TIME,
            },
          ],
        }),
      )
    })
    const port = pagesPort({
      getServiceDetail: vi.fn().mockResolvedValue(readyDetail()),
      getServiceSessionHistory: vi
        .fn()
        .mockResolvedValue(serviceSessionHistoryPage([sess2, sess1, sess3])),
      getServiceSessionDetail,
    })
    renderService(port)

    const section = await screen.findByRole('region', { name: '历史会话' })
    const row2 = await within(section).findByRole('listitem', { name: '会话 sess-2' })
    const row1 = within(section).getByRole('listitem', { name: '会话 sess-1' })
    const row3 = within(section).getByRole('listitem', { name: '会话 sess-3' })

    fireEvent.click(within(row2).getByRole('button', { name: '查看详情' }))
    await waitFor(() => expect(getServiceSessionDetail).toHaveBeenCalledWith('sess-2'))
    expect(within(row2).getByText('正在读取会话详情…')).toBeInTheDocument()

    fireEvent.click(within(row1).getByRole('button', { name: '查看详情' }))
    expect(await within(row1).findByText('#2 · second.event')).toBeInTheDocument()
    expect(within(row2).queryByText(/#2 ·/)).toBeNull()

    fireEvent.click(within(row2).getByRole('button', { name: '收起详情' }))
    fireEvent.click(within(row2).getByRole('button', { name: '查看详情' }))
    await waitFor(() => expect(getServiceSessionDetail).toHaveBeenCalledTimes(3))
    pending[1]?.(
      serviceSessionDetail({
        session: sess2,
        structuredEvents: [
          {
            id: 3,
            seq: 3,
            eventType: 'fresh.event',
            payload: null,
            createdAt: SAMPLE_TIME,
          },
        ],
      }),
    )
    expect(await within(row2).findByText('#3 · fresh.event')).toBeInTheDocument()

    pending[0]?.(
      serviceSessionDetail({
        session: sess2,
        structuredEvents: [
          {
            id: 4,
            seq: 4,
            eventType: 'stale.event',
            payload: null,
            createdAt: SAMPLE_TIME,
          },
        ],
      }),
    )
    await new Promise((resolve) => setTimeout(resolve, 10))
    expect(within(row2).queryByText(/stale\.event/)).toBeNull()
    expect(within(row2).getByText('#3 · fresh.event')).toBeInTheDocument()

    fireEvent.click(within(row3).getByRole('button', { name: '查看详情' }))
    expect(await within(row3).findByText('详情读取失败：会话记录已过期')).toBeInTheDocument()
  })
})
