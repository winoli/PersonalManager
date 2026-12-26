import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type { ShellPort } from '@/components/shell/contracts'
import {
  SAMPLE_TIME,
  executionCard,
  executionDetail,
  executionResult,
  executionSnapshot,
  navSnapshot,
  pagesPort,
  renderApp,
  requestReceipt,
  requestView,
  taskDetail,
} from './helpers'

function basePort(overrides: Partial<ShellPort> = {}): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
    ...overrides,
  }
}

function renderTask(port: ReturnType<typeof pagesPort>, path = '/tasks/t1') {
  const view = renderApp(basePort(), path, { pagesPort: port })
  const header = () => view.container.querySelector('header.pm-page__header') as HTMLElement
  return { ...view, header }
}

const runAllowed = { action: 'run', allowed: true }
const stopAllowed = { action: 'stopExecution', allowed: true }
const stopAllAllowed = { action: 'stopAll', allowed: true }
const cancelAllowed = { action: 'cancelQueued', allowed: true }
const stopDenied = { action: 'stopExecution', allowed: false, reason: 'no active execution' }
const stopAllDenied = {
  action: 'stopAll',
  allowed: false,
  reason: 'fewer than two active executions',
}
const cancelDenied = { action: 'cancelQueued', allowed: false, reason: 'no queued request' }

const queuedOne = {
  requestId: 'req-q',
  registrationId: 't1',
  queuedAt: SAMPLE_TIME,
  triggerType: 'schedule',
  principalType: 'scheduler',
  principalId: 'local',
  inputsSummary: 'keys: q',
}

describe('4.3 任务详情页', () => {
  it('页头展示状态、可用性与计划；没有执行时显示空态', async () => {
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(
        taskDetail({
          schedule: {
            scheduleId: 'sch-1',
            spec: { type: 'daily', localTime: '09:00:00', timeZone: 'Asia/Shanghai' },
            enabled: true,
            lastOccurrenceUtc: null,
            nextOccurrenceUtc: SAMPLE_TIME,
          },
        }),
      ),
    })
    renderTask(port)

    expect(await screen.findByRole('button', { name: '运行' })).toBeEnabled()
    expect(screen.getByText('每天 09:00:00（Asia/Shanghai）')).toBeInTheDocument()
    expect(screen.getByText('已启用')).toBeInTheDocument()
    expect(screen.queryByText('没有下次计划')).toBeNull()
    expect(screen.getByText('当前没有活动执行。')).toBeInTheDocument()
    expect(screen.getByText('还没有执行结果')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '停止指定执行' })).toBeNull()
    expect(screen.queryByRole('button', { name: '全部停止' })).toBeNull()
    expect(await screen.findByText('还没有请求历史。')).toBeInTheDocument()
    expect(screen.getByText('还没有执行历史。')).toBeInTheDocument()
    expect(
      screen.getByText('在上方的执行历史、尝试列表或当前执行中选择“查看日志”，即可查看对应运行的日志。'),
    ).toBeInTheDocument()
    expect(screen.getByText(/AI 网关访问策略、计划参数预设、协议诊断/)).toBeInTheDocument()
    expect(port.getTaskDetail).toHaveBeenCalledWith('t1')
  })

  it('运行调用真实端口并带幂等键；回执可复制并刷新详情；明确失败不进入待确认', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    const getTaskDetail = vi
      .fn()
      .mockResolvedValueOnce(taskDetail())
      .mockResolvedValue(taskDetail({ revision: 2 }))
    const runTask = vi
      .fn()
      .mockResolvedValueOnce(
        requestReceipt({ requestId: 'req-9', outcome: 'started', executionId: 'exec-9' }),
      )
      .mockRejectedValueOnce(
        Object.assign(new Error('脚本不可用或尚未确认信任'), {
          code: 'unavailable',
          retryable: false,
        }),
      )
    const port = pagesPort({ getTaskDetail, runTask })
    renderTask(port)

    fireEvent.click(await screen.findByRole('button', { name: '运行' }))
    await waitFor(() => expect(runTask).toHaveBeenCalledTimes(1))
    expect(runTask).toHaveBeenCalledWith('t1', null, expect.any(String))
    expect(String(runTask.mock.calls[0][2]).length).toBeGreaterThan(0)

    const receipt = await screen.findByRole('region', { name: '运行回执' })
    expect(within(receipt).getByText('req-9')).toBeInTheDocument()
    expect(within(receipt).getByText('exec-9')).toBeInTheDocument()
    expect(within(receipt).getByText('已开始执行')).toBeInTheDocument()
    await waitFor(() => expect(getTaskDetail).toHaveBeenCalledTimes(2))

    fireEvent.click(within(receipt).getByRole('button', { name: '复制请求 ID' }))
    await waitFor(() => expect(writeText).toHaveBeenCalledWith('req-9'))
    fireEvent.click(within(receipt).getByRole('button', { name: '复制执行 ID' }))
    await waitFor(() => expect(writeText).toHaveBeenCalledWith('exec-9'))

    fireEvent.click(screen.getByRole('button', { name: '运行' }))
    expect(
      await screen.findByText('运行请求失败：脚本不可用或尚未确认信任'),
    ).toBeInTheDocument()
    expect(screen.queryByRole('alert', { name: '提交结果待确认' })).toBeNull()
  })

  it('提交结果待确认：重试沿用同一幂等键，“另起一次运行”换新键', async () => {
    const runTask = vi
      .fn()
      .mockRejectedValueOnce(new Error('IPC 调用超时'))
      .mockResolvedValueOnce(requestReceipt({ requestId: 'req-retry' }))
      .mockResolvedValueOnce(requestReceipt({ requestId: 'req-fresh' }))
      .mockRejectedValueOnce(new Error('再次超时'))
      .mockResolvedValueOnce(requestReceipt({ requestId: 'req-new' }))
    const port = pagesPort({ runTask })
    const { header } = renderTask(port)

    fireEvent.click(await screen.findByRole('button', { name: '运行' }))
    const panel = await screen.findByRole('alert', { name: '提交结果待确认' })
    expect(panel).toHaveTextContent('IPC 调用超时')
    const firstKey = runTask.mock.calls[0][2]
    expect(typeof firstKey).toBe('string')
    const runButton = within(header()).getByRole('button', { name: '运行' })
    expect(runButton).toBeDisabled()
    expect(runButton).toHaveAccessibleDescription(
      '有一次提交结果待确认，请先在下方选择重试或另起一次运行。',
    )

    fireEvent.click(within(panel).getByRole('button', { name: '重试同一提交' }))
    await waitFor(() => expect(runTask).toHaveBeenCalledTimes(2))
    expect(runTask.mock.calls[1][2]).toBe(firstKey)
    expect(await screen.findByText('req-retry')).toBeInTheDocument()
    expect(screen.queryByRole('alert', { name: '提交结果待确认' })).toBeNull()

    fireEvent.click(within(header()).getByRole('button', { name: '运行' }))
    await waitFor(() => expect(runTask).toHaveBeenCalledTimes(3))
    expect(runTask.mock.calls[2][2]).not.toBe(firstKey)
    expect(await screen.findByText('req-fresh')).toBeInTheDocument()

    fireEvent.click(within(header()).getByRole('button', { name: '运行' }))
    const panel2 = await screen.findByRole('alert', { name: '提交结果待确认' })
    const thirdKey = runTask.mock.calls[3][2]
    fireEvent.click(within(panel2).getByRole('button', { name: '另起一次运行' }))
    await waitFor(() => expect(runTask).toHaveBeenCalledTimes(5))
    expect(runTask.mock.calls[4][2]).not.toBe(thirdKey)
    expect(await screen.findByText('req-new')).toBeInTheDocument()
  })

  it('声明了输入参数或 allowedActions 禁止时保留运行按钮并给出原因', async () => {
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(
        taskDetail({ inputSpecs: [{ name: 'query', type: 'string' }] }),
      ),
    })
    const first = renderTask(port)
    const runButton = await screen.findByRole('button', { name: '运行' })
    expect(runButton).toBeDisabled()
    expect(runButton).toHaveAccessibleDescription(
      '该任务声明了输入参数，参数化运行表单尚未接入，暂时不能从界面运行。',
    )
    fireEvent.click(runButton)
    expect(port.runTask).not.toHaveBeenCalled()
    expect(
      screen.getAllByText('该任务声明了输入参数，参数化运行表单尚未接入，暂时不能从界面运行。')
        .length,
    ).toBeGreaterThanOrEqual(2)
    first.unmount()

    const port2 = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(
        taskDetail({
          available: false,
          trusted: false,
          activeExecutions: [executionCard()],
          allowedActions: [
            { action: 'run', allowed: false, reason: 'script is unavailable or not trusted' },
            stopDenied,
            stopAllDenied,
            cancelDenied,
          ],
        }),
      ),
    })
    renderTask(port2)
    const run2 = await screen.findByRole('button', { name: '运行' })
    expect(run2).toBeDisabled()
    expect(run2).toHaveAccessibleDescription('脚本不可用或尚未确认信任')
    const stops = screen.getAllByRole('button', { name: '停止指定执行' })
    for (const stop of stops) {
      expect(stop).toBeDisabled()
      expect(stop).toHaveAccessibleDescription('当前没有可停止的执行')
    }
    expect(screen.getByText('不可用')).toBeInTheDocument()
    expect(screen.getByText('未确认信任')).toBeInTheDocument()
  })

  it('多个活动执行可单独停止与全部停止；失败就近展示且不刷新', async () => {
    const getTaskDetail = vi
      .fn()
      .mockResolvedValueOnce(
        taskDetail({
          activeExecutions: [
            executionCard({ executionId: 'exec-1', requestId: 'req-1' }),
            executionCard({ executionId: 'exec-2', requestId: 'req-2', attempt: 2 }),
          ],
          allowedActions: [runAllowed, stopAllowed, stopAllAllowed, cancelDenied],
        }),
      )
      .mockResolvedValue(
        taskDetail({
          revision: 2,
          activeExecutions: [
            executionCard({ executionId: 'exec-1', requestId: 'req-1' }),
            executionCard({ executionId: 'exec-2', requestId: 'req-2', attempt: 2 }),
          ],
          allowedActions: [runAllowed, stopAllowed, stopAllAllowed, cancelDenied],
        }),
      )
    const stopExecution = vi
      .fn()
      .mockResolvedValueOnce(executionSnapshot({ executionId: 'exec-2' }))
      .mockRejectedValueOnce(
        Object.assign(new Error('执行已结束'), { code: 'conflict', retryable: false }),
      )
    const stopTaskExecutions = vi
      .fn()
      .mockResolvedValueOnce([executionSnapshot()])
      .mockRejectedValueOnce(
        Object.assign(new Error('应用正在关闭'), { code: 'unavailable', retryable: false }),
      )
    const port = pagesPort({ getTaskDetail, stopExecution, stopTaskExecutions })
    const { header } = renderTask(port)

    await screen.findByRole('button', { name: '全部停止' })
    expect(within(header()).queryByRole('button', { name: '停止指定执行' })).toBeNull()
    const card1 = screen.getByRole('article', { name: '执行 exec-1' })
    const card2 = screen.getByRole('article', { name: '执行 exec-2' })
    expect(within(card2).getByText('exec-2')).toBeInTheDocument()

    fireEvent.click(within(card2).getByRole('button', { name: '停止指定执行' }))
    await waitFor(() => expect(stopExecution).toHaveBeenCalledWith('exec-2'))
    await waitFor(() => expect(getTaskDetail).toHaveBeenCalledTimes(2))

    fireEvent.click(within(card1).getByRole('button', { name: '停止指定执行' }))
    expect(await within(card1).findByRole('alert')).toHaveTextContent('停止执行失败：执行已结束')
    expect(getTaskDetail).toHaveBeenCalledTimes(2)

    fireEvent.click(within(header()).getByRole('button', { name: '全部停止' }))
    await waitFor(() => expect(stopTaskExecutions).toHaveBeenCalledWith('t1'))
    expect(await screen.findByText('已提交全部停止请求。')).toBeInTheDocument()
    await waitFor(() => expect(getTaskDetail).toHaveBeenCalledTimes(3))

    fireEvent.click(within(header()).getByRole('button', { name: '全部停止' }))
    expect(await within(header()).findByRole('alert')).toHaveTextContent(
      '全部停止失败：应用正在关闭',
    )
    expect(getTaskDetail).toHaveBeenCalledTimes(3)
  })

  it('取消排队以返回状态为准：cancelled 提示成功，已出队提示当前状态并保留提示', async () => {
    const getTaskDetail = vi
      .fn()
      .mockResolvedValueOnce(
        taskDetail({
          queuedOne,
          allowedActions: [runAllowed, stopDenied, stopAllDenied, cancelAllowed],
        }),
      )
      .mockResolvedValue(
        taskDetail({
          revision: 2,
          queuedOne: null,
          allowedActions: [runAllowed, stopDenied, stopAllDenied, cancelDenied],
        }),
      )
    const cancelQueuedRequest = vi.fn().mockResolvedValue(requestView({ status: 'cancelled' }))
    const port = pagesPort({ getTaskDetail, cancelQueuedRequest })
    const first = renderTask(port)

    expect(await screen.findByText('keys: q')).toBeInTheDocument()
    expect(screen.getByText('req-q')).toBeInTheDocument()
    expect(screen.getByText('定时计划')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '取消排队' }))
    await waitFor(() => expect(cancelQueuedRequest).toHaveBeenCalledWith('req-q'))
    expect(await screen.findByText('已取消排队请求 req-q。')).toBeInTheDocument()
    await waitFor(() => expect(getTaskDetail).toHaveBeenCalledTimes(2))
    expect(screen.queryByText('req-q')).toBeNull()
    first.unmount()

    const getTaskDetail2 = vi
      .fn()
      .mockResolvedValueOnce(
        taskDetail({
          queuedOne,
          allowedActions: [runAllowed, stopDenied, stopAllDenied, cancelAllowed],
        }),
      )
      .mockResolvedValue(
        taskDetail({
          revision: 2,
          queuedOne: null,
          allowedActions: [runAllowed, stopDenied, stopAllDenied, cancelDenied],
        }),
      )
    const port2 = pagesPort({
      getTaskDetail: getTaskDetail2,
      cancelQueuedRequest: vi.fn().mockResolvedValue(requestView({ status: 'started' })),
    })
    renderTask(port2)
    fireEvent.click(await screen.findByRole('button', { name: '取消排队' }))
    expect(
      await screen.findByText(
        '请求 req-q 已不在排队中，当前状态：已开始执行。已重新读取任务详情。',
      ),
    ).toBeInTheDocument()
    await waitFor(() => expect(getTaskDetail2).toHaveBeenCalledTimes(2))
    // 排队请求消失后仍保留结果提示
    expect(
      screen.getByText('请求 req-q 已不在排队中，当前状态：已开始执行。已重新读取任务详情。'),
    ).toBeInTheDocument()
  })

  it('最近执行结果可展开执行详情：尝试日志状态、产物与结构化事件；读取失败会提示', async () => {
    const getExecutionDetail = vi
      .fn()
      .mockResolvedValueOnce(
        executionDetail({
          attempts: [
            {
              attemptId: 'att-1',
              runId: 'run-1',
              attemptNo: 1,
              state: 'failed',
              exitCode: 2,
              failureReason: 'non_zero_exit',
              startedAt: SAMPLE_TIME,
              finishedAt: '2026-12-26T01:02:33.000Z',
              logAvailable: false,
              summary: '第一次失败',
              resultsTruncated: false,
            },
            {
              attemptId: 'att-2',
              runId: 'run-2',
              attemptNo: 2,
              state: 'succeeded',
              exitCode: 0,
              failureReason: null,
              startedAt: SAMPLE_TIME,
              finishedAt: '2026-12-26T01:02:43.000Z',
              logAvailable: true,
              summary: null,
              resultsTruncated: false,
            },
          ],
          artifacts: [
            {
              id: 'art-1',
              runId: 'run-2',
              kind: 'file',
              path: 'C:\\Exports\\report.csv',
              label: '导出报表',
              description: '本次导出结果',
              available: true,
              truncated: false,
              createdAt: SAMPLE_TIME,
            },
          ],
          structuredEvents: [
            {
              id: 1,
              seq: 1,
              eventType: 'progress',
              payload: { current: 1, total: 2 },
              createdAt: SAMPLE_TIME,
            },
          ],
        }),
      )
      .mockRejectedValueOnce(new Error('执行记录已过期'))
    const port = pagesPort({
      getTaskDetail: vi
        .fn()
        .mockResolvedValue(
          taskDetail({
            recentResult: executionResult({ executionId: 'exec-r' }),
          }),
        ),
      getExecutionDetail,
    })
    renderTask(port)

    const resultSection = await screen.findByRole('region', { name: '最近执行结果' })
    expect(within(resultSection).getByText('导出失败')).toBeInTheDocument()
    expect(within(resultSection).getByText('非零退出码')).toBeInTheDocument()
    expect(within(resultSection).getByText('exec-r')).toBeInTheDocument()

    fireEvent.click(within(resultSection).getByRole('button', { name: '查看执行详情' }))
    await waitFor(() => expect(getExecutionDetail).toHaveBeenCalledWith('exec-r'))
    expect(await screen.findByText('尝试记录')).toBeInTheDocument()
    expect(screen.getByText('该次尝试的日志已按保留策略清理')).toBeInTheDocument()
    expect(screen.getByText('日志文件仍保留')).toBeInTheDocument()
    expect(screen.getByText('导出报表')).toBeInTheDocument()
    expect(screen.getByText('C:\\Exports\\report.csv')).toBeInTheDocument()
    expect(screen.getByText('本次导出结果')).toBeInTheDocument()
    expect(screen.getByText('#1 · progress')).toBeInTheDocument()
    expect(screen.getByText(/"current": 1/)).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '收起执行详情' }))
    expect(screen.queryByText('尝试记录')).toBeNull()

    fireEvent.click(screen.getByRole('button', { name: '查看执行详情' }))
    expect(await screen.findByText('执行详情读取失败：执行记录已过期')).toBeInTheDocument()
  })

  it('详情读取失败显示页面级错误并可重试', async () => {
    const getTaskDetail = vi
      .fn()
      .mockRejectedValueOnce(new Error('后端暂不可用'))
      .mockResolvedValue(taskDetail())
    const port = pagesPort({ getTaskDetail })
    renderTask(port)

    expect(
      await screen.findByRole('heading', { level: 2, name: '任务详情读取失败' }),
    ).toBeInTheDocument()
    expect(screen.getByText('无法读取任务“t1”的详情：后端暂不可用')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByRole('button', { name: '运行' })).toBeEnabled()
    expect(getTaskDetail).toHaveBeenCalledTimes(2)
  })
})
