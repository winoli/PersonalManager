import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type { ShellPort } from '@/components/shell/contracts'
import {
  executionCard,
  executionHistoryItem,
  executionHistoryPage,
  logEntry,
  logPage,
  navSnapshot,
  pagesPort,
  renderApp,
  requestHistoryAttempt,
  requestHistoryExecution,
  requestHistoryItem,
  requestHistoryPage,
  taskDetail,
} from './helpers'

function basePort(overrides: Partial<ShellPort> = {}): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
    ...overrides,
  }
}

function renderTask(port: ReturnType<typeof pagesPort>, path = '/tasks/t1') {
  return renderApp(basePort(), path, { pagesPort: port })
}

describe('4.3 任务历史（请求 / 执行）', () => {
  it('请求历史首屏、加载更多游标与未创建执行的请求不显示退出码/耗时/日志按钮', async () => {
    const firstItem = requestHistoryItem({
      requestId: 'req-new',
      status: 'started',
      execution: requestHistoryExecution({
        executionId: 'exec-9',
        state: 'succeeded',
        attemptCount: 2,
        exitCode: 0,
        failureReason: null,
        durationMs: 65000,
        summary: '第二次成功',
        attempts: [
          requestHistoryAttempt({
            runId: 'run-a',
            attemptNo: 1,
            state: 'failed',
            exitCode: 1,
            failureReason: 'non_zero_exit',
            logAvailable: true,
          }),
          requestHistoryAttempt({
            runId: 'run-b',
            attemptNo: 2,
            state: 'succeeded',
            exitCode: 0,
            failureReason: null,
          }),
        ],
      }),
    })
    const oldItem = requestHistoryItem({
      requestId: 'req-old',
      outcome: 'queued',
      status: 'cancelled',
      reason: 'user',
      execution: null,
    })
    const getTaskRequestHistory = vi
      .fn()
      .mockResolvedValueOnce(requestHistoryPage([firstItem], { nextCursor: 10 }))
      .mockResolvedValueOnce(requestHistoryPage([oldItem]))
    const port = pagesPort({ getTaskRequestHistory })
    renderTask(port)

    const section = await screen.findByRole('region', { name: '请求历史' })
    const row = await within(section).findByRole('listitem', { name: '请求 req-new' })
    expect(getTaskRequestHistory).toHaveBeenCalledWith('t1', {})
    expect(within(row).getByText('req-new')).toBeInTheDocument()
    expect(within(row).getByText('已开始执行')).toBeInTheDocument()
    expect(within(row).getByText('已成功')).toBeInTheDocument()
    expect(within(row).getByText('2 次尝试')).toBeInTheDocument()
    expect(within(row).getByText('耗时：01:05')).toBeInTheDocument()
    expect(within(row).getByText('退出码：0')).toBeInTheDocument()
    expect(within(row).getByText('第二次成功')).toBeInTheDocument()
    expect(within(row).getByRole('button', { name: '查看日志' })).toBeInTheDocument()

    fireEvent.click(within(section).getByRole('button', { name: '加载更多' }))
    await waitFor(() => expect(getTaskRequestHistory).toHaveBeenLastCalledWith('t1', { beforeId: 10 }))
    const oldRow = await within(section).findByRole('listitem', { name: '请求 req-old' })
    expect(within(oldRow).getByText('已取消')).toBeInTheDocument()
    expect(within(oldRow).getByText('原因：用户取消')).toBeInTheDocument()
    expect(within(oldRow).getByText('此请求未创建执行。')).toBeInTheDocument()
    expect(within(oldRow).queryByRole('button', { name: '查看日志' })).toBeNull()
    expect(within(oldRow).queryByText(/退出码/)).toBeNull()
    expect(within(oldRow).queryByText(/耗时/)).toBeNull()
    expect(within(section).queryByRole('button', { name: '加载更多' })).toBeNull()
  })

  it('请求详情按需读取 getRequestDetail：尝试列表、日志状态、日志按钮与收起', async () => {
    const listed = requestHistoryItem({
      requestId: 'req-1',
      execution: requestHistoryExecution({
        executionId: 'exec-1',
        attempts: [requestHistoryAttempt({ runId: 'run-1' })],
      }),
    })
    const detail = requestHistoryItem({
      requestId: 'req-1',
      execution: requestHistoryExecution({
        executionId: 'exec-1',
        attemptCount: 2,
        attempts: [
          requestHistoryAttempt({
            runId: 'run-a',
            attemptNo: 1,
            state: 'failed',
            exitCode: 2,
            failureReason: 'non_zero_exit',
            logAvailable: false,
            summary: '第一次失败',
          }),
          requestHistoryAttempt({
            runId: 'run-b',
            attemptNo: 2,
            state: 'succeeded',
            exitCode: 0,
            failureReason: null,
            logAvailable: true,
            summary: null,
          }),
        ],
      }),
    })
    const getRequestDetail = vi
      .fn()
      .mockResolvedValueOnce(detail)
      .mockRejectedValueOnce(new Error('请求记录已过期'))
    const port = pagesPort({
      getTaskRequestHistory: vi.fn().mockResolvedValue(requestHistoryPage([listed])),
      getRequestDetail,
    })
    renderTask(port)

    const section = await screen.findByRole('region', { name: '请求历史' })
    const row = await within(section).findByRole('listitem', { name: '请求 req-1' })
    fireEvent.click(within(row).getByRole('button', { name: '查看详情' }))
    await waitFor(() => expect(getRequestDetail).toHaveBeenCalledWith('req-1'))

    const attempt1 = await within(row).findByRole('article', { name: '第 1 次尝试' })
    const attempt2 = within(row).getByRole('article', { name: '第 2 次尝试' })
    expect(within(row).getByText('尝试列表')).toBeInTheDocument()
    expect(within(attempt1).getByText('该次尝试的日志已按保留策略清理')).toBeInTheDocument()
    expect(within(attempt1).queryByRole('button', { name: '查看日志' })).toBeNull()
    expect(within(attempt2).getByText('日志文件仍保留')).toBeInTheDocument()
    expect(within(attempt2).getByRole('button', { name: '查看日志' })).toBeInTheDocument()

    fireEvent.click(within(attempt2).getByRole('button', { name: '查看日志' }))
    await waitFor(() => expect(port.getRunLogPage).toHaveBeenCalledWith('run-b', {}))
    expect(
      within(screen.getByRole('region', { name: '日志' })).getByText('正在查看运行 run-b 的日志'),
    ).toBeInTheDocument()

    fireEvent.click(within(row).getByRole('button', { name: '收起详情' }))
    expect(within(row).queryByText('尝试列表')).toBeNull()

    fireEvent.click(within(row).getByRole('button', { name: '查看详情' }))
    expect(await within(row).findByText('详情读取失败：请求记录已过期')).toBeInTheDocument()
  })

  it('请求历史首读失败可重试；刷新失败保留旧数据并提示', async () => {
    const item = requestHistoryItem({ requestId: 'req-1' })
    const getTaskRequestHistory = vi
      .fn()
      .mockRejectedValueOnce(new Error('历史数据库不可用'))
      .mockResolvedValueOnce(requestHistoryPage([item]))
      .mockRejectedValueOnce(new Error('后端忙'))
    const port = pagesPort({ getTaskRequestHistory })
    renderTask(port)

    const section = await screen.findByRole('region', { name: '请求历史' })
    expect(await within(section).findByText('历史读取失败：历史数据库不可用')).toBeInTheDocument()
    fireEvent.click(within(section).getByRole('button', { name: '重试' }))
    expect(await within(section).findByText('req-1')).toBeInTheDocument()
    expect(within(section).getByText('共 1 条')).toBeInTheDocument()

    fireEvent.click(within(section).getByRole('button', { name: '刷新' }))
    expect(
      await within(section).findByText('刷新历史失败：后端忙。当前显示的是上次成功读取的数据。'),
    ).toBeInTheDocument()
    expect(within(section).getByText('req-1')).toBeInTheDocument()
  })

  it('执行历史展开详情、按 runId 查看日志与游标分页', async () => {
    const first = executionHistoryItem({
      executionId: 'exec-1',
      requestId: 'req-1',
      runId: 'run-1',
      state: 'failed',
      exitCode: 2,
      failureReason: 'non_zero_exit',
      summary: '导出失败',
    })
    const second = executionHistoryItem({
      executionId: 'exec-2',
      requestId: 'req-2',
      runId: null,
      state: 'cancelled',
      attemptCount: 0,
      exitCode: null,
      failureReason: null,
      summary: null,
    })
    const getExecutionHistory = vi
      .fn()
      .mockResolvedValueOnce(executionHistoryPage([first], { nextCursor: 7 }))
      .mockResolvedValueOnce(executionHistoryPage([second]))
    const port = pagesPort({ getExecutionHistory })
    renderTask(port)

    const section = await screen.findByRole('region', { name: '执行历史' })
    const row = await within(section).findByRole('listitem', { name: '执行 exec-1' })
    expect(getExecutionHistory).toHaveBeenCalledWith('t1', {})
    expect(within(row).getByText('exec-1')).toBeInTheDocument()
    expect(within(row).getByText('失败')).toBeInTheDocument()
    expect(within(row).getByText('退出码：2')).toBeInTheDocument()
    expect(within(row).getByText('导出失败')).toBeInTheDocument()
    expect(within(row).queryByText('run-1')).toBeNull()

    fireEvent.click(within(row).getByRole('button', { name: '查看详情' }))
    expect(within(row).getByText('run-1')).toBeInTheDocument()
    expect(within(row).getByText('任务名称')).toBeInTheDocument()
    expect(within(row).getByText('非零退出码')).toBeInTheDocument()
    expect(within(row).getByRole('button', { name: '收起详情' })).toBeInTheDocument()

    fireEvent.click(within(row).getByRole('button', { name: '查看日志' }))
    await waitFor(() => expect(port.getRunLogPage).toHaveBeenCalledWith('run-1', {}))
    expect(
      within(screen.getByRole('region', { name: '日志' })).getByText('正在查看运行 run-1 的日志'),
    ).toBeInTheDocument()

    fireEvent.click(within(section).getByRole('button', { name: '加载更多' }))
    await waitFor(() => expect(getExecutionHistory).toHaveBeenLastCalledWith('t1', { beforeId: 7 }))
    const row2 = await within(section).findByRole('listitem', { name: '执行 exec-2' })
    expect(within(row2).getByText('exec-2')).toBeInTheDocument()
    expect(within(row2).queryByRole('button', { name: '查看日志' })).toBeNull()
    fireEvent.click(within(row2).getByRole('button', { name: '查看详情' }))
    expect(within(row2).getByText('req-2')).toBeInTheDocument()
  })
})

describe('4.3 任务受管日志查看器', () => {
  function activeTask(runId = 'run-1') {
    return taskDetail({
      activeExecutions: [executionCard({ executionId: 'exec-1', runId })],
    })
  }

  it('初页、行截断、受管流筛选、加载更早、暂停后刷新尾部去重与摘要', async () => {
    const getRunLogPage = vi
      .fn()
      .mockResolvedValueOnce(
        logPage({
          direction: 'backward',
          entries: [
            logEntry({ seq: 10, offset: 10, stream: 'stdout', text: 'third line' }),
            logEntry({
              seq: 20,
              offset: 20,
              stream: 'stderr',
              text: 'fourth line',
              lineTruncated: true,
            }),
          ],
          byteCursor: 10,
          nextCursor: 10,
          eof: false,
          totalBytes: 30,
          byteLimit: 1024,
          summary: '退出码 2',
        }),
      )
      .mockResolvedValueOnce(
        logPage({
          direction: 'backward',
          entries: [logEntry({ seq: 0, offset: 0, stream: 'stdout', text: 'first line' })],
          byteCursor: 0,
          nextCursor: null,
          eof: true,
          totalBytes: 30,
          byteLimit: 1024,
          summary: '退出码 2',
        }),
      )
    const tailRunLog = vi.fn().mockResolvedValue(
      logPage({
        direction: 'forward',
        entries: [
          logEntry({
            seq: 20,
            offset: 20,
            stream: 'stderr',
            text: 'fourth line',
            lineTruncated: true,
          }),
          logEntry({ seq: 30, offset: 30, stream: 'stdout', text: 'fifth line' }),
        ],
        byteCursor: 40,
        nextCursor: 40,
        eof: true,
        totalBytes: 40,
        byteLimit: 1024,
        summary: '退出码 0',
      }),
    )
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(activeTask()),
      getRunLogPage,
      tailRunLog,
    })
    renderTask(port)

    const card = await screen.findByRole('article', { name: '执行 exec-1' })
    fireEvent.click(within(card).getByRole('button', { name: '查看日志' }))
    const logSection = screen.getByRole('region', { name: '日志' })
    expect(within(logSection).getByText('正在查看运行 run-1 的日志')).toBeInTheDocument()
    await waitFor(() => expect(getRunLogPage).toHaveBeenCalledWith('run-1', {}))

    expect(await within(logSection).findByText('third line')).toBeInTheDocument()
    expect(within(logSection).getByText('摘要：退出码 2')).toBeInTheDocument()
    expect(within(logSection).getByText('当前大小 30 B')).toBeInTheDocument()
    expect(within(logSection).getByText('上限 1.0 KiB')).toBeInTheDocument()
    const marker = within(logSection).getByText('行已截断')
    expect(marker).toHaveAttribute('data-line-truncated', 'true')
    expect(marker).toHaveAttribute('title', '该行超过单行上限，已截断显示')

    const filters = within(logSection).getByRole('group', { name: '日志流筛选' })
    expect(within(filters).getByRole('button', { name: '全部，2 行' })).toBeInTheDocument()
    expect(within(filters).queryByRole('button', { name: /协议事件/ })).toBeNull()
    expect(within(filters).queryByRole('button', { name: /协议警告/ })).toBeNull()
    fireEvent.click(within(filters).getByRole('button', { name: '错误输出，1 行' }))
    expect(within(logSection).getByText('fourth line')).toBeInTheDocument()
    expect(within(logSection).queryByText('third line')).toBeNull()
    fireEvent.click(within(filters).getByRole('button', { name: '全部，2 行' }))

    fireEvent.click(within(logSection).getByRole('button', { name: '加载更早日志' }))
    await waitFor(() =>
      expect(getRunLogPage).toHaveBeenLastCalledWith('run-1', { beforeOffset: 10 }),
    )
    expect(await within(logSection).findByText('first line')).toBeInTheDocument()
    expect(within(logSection).getByText('已到最早日志')).toBeInTheDocument()
    expect(within(logSection).queryByRole('button', { name: '加载更早日志' })).toBeNull()

    fireEvent.click(within(logSection).getByRole('button', { name: '暂停跟随' }))
    expect(within(logSection).getByRole('button', { name: '继续跟随' })).toBeInTheDocument()
    fireEvent.click(within(logSection).getByRole('button', { name: '刷新新日志' }))
    await waitFor(() => expect(tailRunLog).toHaveBeenCalledWith('run-1', { afterOffset: 20 }))
    expect(await within(logSection).findByText('fifth line')).toBeInTheDocument()
    expect(within(logSection).getAllByText('fourth line')).toHaveLength(1)
    expect(within(logSection).getByText('摘要：退出码 0')).toBeInTheDocument()
    expect(within(logSection).getByText('当前大小 40 B')).toBeInTheDocument()
  })

  it('日志首读失败可重试；已清理日志显示缺失说明与摘要，刷新被禁用', async () => {
    const getRunLogPage = vi
      .fn()
      .mockRejectedValueOnce(new Error('日志文件不可读'))
      .mockResolvedValueOnce(
        logPage({
          logAvailable: false,
          entries: [],
          totalBytes: 0,
          eof: true,
          nextCursor: null,
          summary: '日志已按保留策略清理',
        }),
      )
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(activeTask()),
      getRunLogPage,
    })
    renderTask(port)

    const card = await screen.findByRole('article', { name: '执行 exec-1' })
    fireEvent.click(within(card).getByRole('button', { name: '查看日志' }))
    const logSection = screen.getByRole('region', { name: '日志' })
    expect(await within(logSection).findByText('日志读取失败：日志文件不可读')).toBeInTheDocument()
    fireEvent.click(within(logSection).getByRole('button', { name: '重试' }))
    await waitFor(() => expect(getRunLogPage).toHaveBeenCalledTimes(2))

    expect(await within(logSection).findByText('日志已按保留策略清理')).toBeInTheDocument()
    expect(within(logSection).getByText('摘要：日志已按保留策略清理')).toBeInTheDocument()
    expect(within(logSection).queryByRole('button', { name: '加载更早日志' })).toBeNull()
    const refresh = within(logSection).getByRole('button', { name: '刷新新日志' })
    expect(refresh).toBeDisabled()
    expect(refresh).toHaveAttribute('title', '日志已按保留策略清理，无法刷新')
  })

  it('加载更早与刷新新日志失败时保留现有内容并提示，可再次重试', async () => {
    const getRunLogPage = vi
      .fn()
      .mockResolvedValueOnce(
        logPage({
          entries: [logEntry({ seq: 10, offset: 10, text: 'line 2' })],
          byteCursor: 10,
          nextCursor: 10,
          eof: false,
          totalBytes: 20,
          byteLimit: 1024,
        }),
      )
      .mockRejectedValueOnce(new Error('游标越界'))
      .mockResolvedValueOnce(
        logPage({
          entries: [logEntry({ seq: 0, offset: 0, text: 'line 1' })],
          byteCursor: 0,
          nextCursor: null,
          eof: true,
          totalBytes: 20,
          byteLimit: 1024,
        }),
      )
    const tailRunLog = vi
      .fn()
      .mockRejectedValueOnce(new Error('后端暂不可用'))
      .mockResolvedValueOnce(
        logPage({
          direction: 'forward',
          entries: [logEntry({ seq: 20, offset: 20, text: 'line 3' })],
          byteCursor: 30,
          nextCursor: 30,
          eof: true,
          totalBytes: 30,
          byteLimit: 1024,
        }),
      )
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(activeTask()),
      getRunLogPage,
      tailRunLog,
    })
    renderTask(port)

    const card = await screen.findByRole('article', { name: '执行 exec-1' })
    fireEvent.click(within(card).getByRole('button', { name: '查看日志' }))
    const logSection = screen.getByRole('region', { name: '日志' })
    expect(await within(logSection).findByText('line 2')).toBeInTheDocument()

    fireEvent.click(within(logSection).getByRole('button', { name: '加载更早日志' }))
    expect(
      await within(logSection).findByText('加载更早日志失败：游标越界'),
    ).toBeInTheDocument()
    expect(within(logSection).getByText('line 2')).toBeInTheDocument()
    fireEvent.click(within(logSection).getByRole('button', { name: '加载更早日志' }))
    expect(await within(logSection).findByText('line 1')).toBeInTheDocument()
    expect(within(logSection).getByText('已到最早日志')).toBeInTheDocument()

    fireEvent.click(within(logSection).getByRole('button', { name: '刷新新日志' }))
    expect(
      await within(logSection).findByText('刷新新日志失败：后端暂不可用'),
    ).toBeInTheDocument()
    expect(within(logSection).getByText('line 1')).toBeInTheDocument()
    fireEvent.click(within(logSection).getByRole('button', { name: '刷新新日志' }))
    expect(await within(logSection).findByText('line 3')).toBeInTheDocument()
    expect(tailRunLog).toHaveBeenLastCalledWith('run-1', { afterOffset: 10 })
  })

  it('迟到的日志响应不会覆盖新选择的日志源', async () => {
    const staleResolvers: Array<(page: ReturnType<typeof logPage>) => void> = []
    const getRunLogPage = vi.fn((runId: string) => {
      if (runId === 'run-1') {
        return new Promise<ReturnType<typeof logPage>>((resolve) => {
          staleResolvers.push(resolve)
        })
      }
      return Promise.resolve(
        logPage({
          entries: [logEntry({ seq: 0, offset: 0, text: 'fresh run 2 line' })],
          totalBytes: 20,
          byteCursor: 0,
          nextCursor: null,
          eof: true,
        }),
      )
    })
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(activeTask('run-1')),
      getExecutionHistory: vi
        .fn()
        .mockResolvedValue(
          executionHistoryPage([
            executionHistoryItem({ executionId: 'exec-2', runId: 'run-2' }),
          ]),
        ),
      getRunLogPage,
    })
    renderTask(port)

    const card = await screen.findByRole('article', { name: '执行 exec-1' })
    const execSection = await screen.findByRole('region', { name: '执行历史' })
    const row = await within(execSection).findByRole('listitem', { name: '执行 exec-2' })
    fireEvent.click(within(card).getByRole('button', { name: '查看日志' }))
    const logSection = screen.getByRole('region', { name: '日志' })
    expect(within(logSection).getByText('正在查看运行 run-1 的日志')).toBeInTheDocument()
    fireEvent.click(within(row).getByRole('button', { name: '查看日志' }))
    expect(within(logSection).getByText('正在查看运行 run-2 的日志')).toBeInTheDocument()
    expect(await within(logSection).findByText('fresh run 2 line')).toBeInTheDocument()

    staleResolvers[0]?.(
      logPage({
        entries: [logEntry({ seq: 0, offset: 0, text: 'stale run 1 line' })],
        byteCursor: 0,
        nextCursor: null,
        eof: true,
        totalBytes: 20,
      }),
    )
    await new Promise((resolve) => setTimeout(resolve, 10))
    expect(within(logSection).queryByText('stale run 1 line')).toBeNull()
    expect(within(logSection).getByText('fresh run 2 line')).toBeInTheDocument()
  })
})
