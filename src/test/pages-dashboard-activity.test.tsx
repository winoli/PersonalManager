import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

const openUrlMock = vi.hoisted(() => vi.fn())

// opener 插件必须 mock：jsdom 没有 Tauri 桥，openUrl 会走 invoke 失败。
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: openUrlMock }))

import type { ShellPort } from '@/components/shell/contracts'
import {
  SAMPLE_TIME,
  activityItem,
  activityPage,
  dashboardService,
  dashboardSnapshot,
  executionCard,
  executionSnapshot,
  navItem,
  navSnapshot,
  pagesPort,
  renderApp,
} from './helpers'

function basePort(overrides: Partial<ShellPort> = {}): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(
      navSnapshot({ items: [navItem('task', 't1', '订单同步')] }),
    ),
    ...overrides,
  }
}

beforeEach(() => {
  openUrlMock.mockReset()
  openUrlMock.mockResolvedValue(undefined)
})

function summaryList(): HTMLElement {
  const label = screen.getByText('活动任务')
  const list = label.closest('dl')
  if (!list) throw new Error('未找到摘要列表')
  return list
}

describe('4.2 概览页', () => {
  it('全空时显示真实空态与单一登记入口，点击进入登记页', async () => {
    const port = pagesPort()
    renderApp(basePort(), '/dashboard', { pagesPort: port })

    expect(
      await screen.findByRole('heading', { level: 2, name: '还没有登记任何任务、服务或活动' }),
    ).toBeInTheDocument()
    expect(port.getDashboard).toHaveBeenCalledTimes(1)
    const buttons = within(screen.getByRole('main')).getAllByRole('button')
    expect(buttons.map((button) => button.textContent)).toEqual(['登记扩展包'])
    fireEvent.click(buttons[0])
    expect(window.location.pathname).toBe('/scripts/register')
    expect(await screen.findByLabelText('扩展包目录')).toBeInTheDocument()
  })

  it('展示摘要、当前执行（可停止并重读）、服务分组、计划、小组件占位与最近活动', async () => {
    const future = new Date(Date.now() + 65_000).toISOString()
    const recent = Array.from({ length: 11 }, (_, index) => {
      const id = 11 - index
      return activityItem(id, {
        message: `活动 ${id}`,
        severity: id === 11 ? 'warning' : 'info',
        navigateTo: id === 11 ? '/tasks/t1' : null,
      })
    })
    const firstSnapshot = dashboardSnapshot({
      summary: {
        activeTaskCount: 2,
        activeExecutionCount: 1,
        readyServiceCount: 2,
        attentionCount: 1,
        nextScheduledAt: SAMPLE_TIME,
      },
      activeExecutions: [
        executionCard({
          executionId: 'exec-1',
          registrationId: 't1',
          progress: { current: 3, total: 4, message: '处理中' },
          stage: { phase: 'run', message: '导出中' },
        }),
      ],
      services: [
        dashboardService({
          registrationId: 's2',
          name: '图片站',
          state: 'crashed',
          summaryKind: 'attention',
          readyUrl: null,
        }),
        dashboardService({
          registrationId: 's1',
          name: '资料库',
          state: 'ready',
          readyUrl: 'http://127.0.0.1:8080/',
        }),
        dashboardService({
          registrationId: 's3',
          name: '待重启服务',
          state: 'waiting_restart',
          summaryKind: 'waiting',
          readyUrl: null,
          nextRestartAt: future,
        }),
      ],
      nextScheduled: [
        {
          scheduleId: 'sch-1',
          registrationId: 't1',
          taskName: '订单同步',
          spec: { type: 'daily', localTime: '09:00:00', timeZone: 'Asia/Shanghai' },
          enabled: true,
          nextOccurrenceUtc: SAMPLE_TIME,
        },
      ],
      recentActivity: recent,
      dashboardWidgets: [{ id: 'w1' }, { id: 'w2' }],
    })
    const secondSnapshot: ReturnType<typeof dashboardSnapshot> = {
      ...firstSnapshot,
      revision: 2,
      summary: { ...firstSnapshot.summary, activeExecutionCount: 0 },
      activeExecutions: [],
    }
    const getDashboard = vi
      .fn()
      .mockResolvedValueOnce(firstSnapshot)
      .mockResolvedValue(secondSnapshot)
    const stopExecution = vi.fn().mockResolvedValue(executionSnapshot())
    const port = pagesPort({ getDashboard, stopExecution })
    renderApp(basePort(), '/dashboard', { pagesPort: port })

    await screen.findByRole('heading', { level: 1, name: '概览' })
    const summary = await waitFor(() => summaryList())
    const metric = (label: string): HTMLElement => {
      const element = within(summary).getByText(label).closest('.pm-summary')
      if (!(element instanceof HTMLElement)) throw new Error(`未找到指标 ${label}`)
      return element
    }
    expect(within(metric('活动任务')).getByText('2')).toBeInTheDocument()
    expect(within(metric('活动执行')).getByText('1')).toBeInTheDocument()
    expect(within(metric('已就绪服务')).getByText('2')).toBeInTheDocument()
    expect(within(metric('需要关注')).getByText('1')).toBeInTheDocument()
    expect(metric('需要关注')).toHaveAttribute('data-attention', 'true')
    expect(metric('活动任务')).not.toHaveAttribute('data-attention', 'true')
    expect(within(metric('下一计划')).getByTitle(SAMPLE_TIME)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '添加脚本或插件' })).toBeEnabled()

    // 当前运行
    const current = screen.getByRole('region', { name: '当前运行' })
    expect(within(current).getByRole('heading', { level: 3, name: '订单同步' })).toBeInTheDocument()
    const progress = within(current).getByRole('progressbar', { name: '进度' })
    expect(progress).toHaveAttribute('aria-valuenow', '3')
    expect(progress).toHaveAttribute('aria-valuemax', '4')
    expect(within(current).getByText('3 / 4')).toBeInTheDocument()
    expect(within(current).getByText('run · 导出中')).toBeInTheDocument()
    expect(within(current).getByText('处理中')).toBeInTheDocument()

    // 服务分组（顺序 ready → waitingRestart → problem）
    const services = screen.getByRole('region', { name: '服务状态' })
    const groupHeadings = within(services).getAllByRole('heading', { level: 3 })
    expect(groupHeadings.map((heading) => heading.textContent)).toEqual([
      '已就绪 1',
      '等待重启 1',
      '异常 1',
    ])
    expect(within(services).getByText(/将于 \d{2}:\d{2} 后重启/)).toBeInTheDocument()
    const readyLink = within(services).getByRole('link', { name: '打开地址：资料库' })
    expect(readyLink).not.toHaveAttribute('href')
    fireEvent.click(readyLink)
    await waitFor(() => expect(openUrlMock).toHaveBeenCalledWith('http://127.0.0.1:8080/'))
    expect(within(services).getAllByRole('button', { name: '复制访问地址' })).toHaveLength(1)

    // 小组件：导航快照没有已启用的插件页时，宿主不渲染占位区
    expect(screen.queryByRole('region', { name: '插件小组件' })).not.toBeInTheDocument()

    // 下一批计划
    const schedule = screen.getByRole('region', { name: '下一批计划' })
    expect(within(schedule).getByText('每天 09:00:00（Asia/Shanghai）')).toBeInTheDocument()
    expect(within(schedule).getByText(/下次触发/)).toBeInTheDocument()

    // 最近活动：最多 10 条，第 11 条不显示
    const recentRegion = screen.getByRole('region', { name: '最近活动' })
    expect(within(recentRegion).getAllByRole('listitem')).toHaveLength(10)
    expect(within(recentRegion).getByText('活动 11')).toBeInTheDocument()
    expect(within(recentRegion).queryByText('活动 1')).toBeNull()
    expect(within(recentRegion).getByText('警告')).toBeInTheDocument()

    // 停止当前执行：调用真实端口并重新读取概览
    fireEvent.click(within(current).getByRole('button', { name: '停止' }))
    await waitFor(() => expect(stopExecution).toHaveBeenCalledWith('exec-1'))
    await waitFor(() => expect(getDashboard).toHaveBeenCalledTimes(2))
    expect(
      await within(screen.getByRole('region', { name: '当前运行' })).findByText(
        '当前没有正在运行或等待重试的执行。',
      ),
    ).toBeInTheDocument()

    fireEvent.click(
      within(screen.getByRole('region', { name: '最近活动' })).getByRole('button', {
        name: '前往与“活动 11”相关的页面',
      }),
    )
    expect(window.location.pathname).toBe('/tasks/t1')
    await waitFor(() => expect(port.getTaskDetail).toHaveBeenCalledWith('t1'))
  })

  it('服务为空时提供登记网页服务入口；添加按钮与查看全部活动跳转正确', async () => {
    const port = pagesPort({
      getDashboard: vi.fn().mockResolvedValue(
        dashboardSnapshot({
          summary: {
            activeTaskCount: 1,
            activeExecutionCount: 0,
            readyServiceCount: 0,
            attentionCount: 0,
            nextScheduledAt: null,
          },
        }),
      ),
    })
    const { unmount } = renderApp(basePort(), '/dashboard', { pagesPort: port })

    const services = await screen.findByRole('region', { name: '服务状态' })
    expect(within(services).getByText('还没有登记网页服务。')).toBeInTheDocument()
    fireEvent.click(within(services).getByRole('button', { name: '登记网页服务' }))
    expect(window.location.pathname).toBe('/scripts/register')
    expect(window.location.search).toBe('?kind=service')
    expect(await screen.findByText(/正在为“服务”分组添加登记项/)).toBeInTheDocument()
    unmount()

    renderApp(basePort(), '/dashboard', { pagesPort: port })
    fireEvent.click(await screen.findByRole('button', { name: '添加脚本或插件' }))
    expect(window.location.pathname).toBe('/scripts/register')
    unmount()

    renderApp(basePort(), '/dashboard', { pagesPort: port })
    const recent = await screen.findByRole('region', { name: '最近活动' })
    fireEvent.click(within(recent).getByRole('button', { name: '查看全部活动' }))
    expect(window.location.pathname).toBe('/activity')
    expect(await screen.findByRole('heading', { level: 1, name: '全局活动' })).toBeInTheDocument()
  })

  it('停止当前执行失败时就地提示原因', async () => {
    const getDashboard = vi.fn().mockResolvedValue(
      dashboardSnapshot({
        summary: {
          activeTaskCount: 1,
          activeExecutionCount: 1,
          readyServiceCount: 0,
          attentionCount: 0,
          nextScheduledAt: null,
        },
        activeExecutions: [executionCard({ executionId: 'exec-1', registrationId: 't1' })],
      }),
    )
    const stopExecution = vi
      .fn()
      .mockRejectedValue(Object.assign(new Error('执行已结束'), { code: 'conflict', retryable: false }))
    const port = pagesPort({ getDashboard, stopExecution })
    renderApp(basePort(), '/dashboard', { pagesPort: port })

    const current = await screen.findByRole('region', { name: '当前运行' })
    fireEvent.click(within(current).getByRole('button', { name: '停止' }))
    expect(await within(current).findByRole('alert')).toHaveTextContent('停止失败：执行已结束')
    expect(getDashboard).toHaveBeenCalledTimes(1)
  })

  it('概览读取失败显示页面级错误并可重试', async () => {
    const getDashboard = vi
      .fn()
      .mockRejectedValueOnce(new Error('数据库忙'))
      .mockResolvedValue(dashboardSnapshot())
    const port = pagesPort({ getDashboard })
    renderApp(basePort(), '/dashboard', { pagesPort: port })

    expect(
      await screen.findByRole('heading', { level: 2, name: '概览读取失败' }),
    ).toBeInTheDocument()
    expect(screen.getByText('无法读取概览数据：数据库忙')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(
      await screen.findByRole('heading', { level: 2, name: '还没有登记任何任务、服务或活动' }),
    ).toBeInTheDocument()
    expect(getDashboard).toHaveBeenCalledTimes(2)
  })
})

describe('4.5 全局活动页', () => {
  it('默认查询参数、展示级别/类别/来源并可跳转到目标页面', async () => {
    const page = activityPage(
      [
        activityItem(2, {
          category: 'service',
          severity: 'error',
          entityType: 'service',
          entityId: 's1',
          message: '服务启动失败',
          navigateTo: '/services/s1',
        }),
        activityItem(1, { message: '任务已启动' }),
      ],
      { revision: 3 },
    )
    const getActivityPage = vi.fn().mockResolvedValue(page)
    const port = pagesPort({ getActivityPage })
    renderApp(basePort(), '/activity', { pagesPort: port })

    expect(await screen.findByText('共 2 条活动')).toBeInTheDocument()
    expect(getActivityPage).toHaveBeenCalledWith({ limit: 50, includeRemoved: false })
    expect(screen.getByText('服务启动失败')).toBeInTheDocument()
    expect(screen.getByText('来源：service · s1')).toBeInTheDocument()
    const list = within(screen.getByRole('main')).getByRole('list')
    expect(within(list).getByText('错误')).toBeInTheDocument()
    expect(within(list).getByText('任务已启动')).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '前往与“服务启动失败”相关的页面' }))
    expect(window.location.pathname).toBe('/services/s1')
    await waitFor(() => expect(port.getServiceDetail).toHaveBeenCalledWith('s1'))
  })

  it('筛选生成查询参数；筛选无结果时保留筛选并可清除后重新查询', async () => {
    const getActivityPage = vi
      .fn()
      .mockResolvedValueOnce(activityPage([activityItem(1, { message: '任务已启动' })]))
      .mockResolvedValue(activityPage([]))
    const port = pagesPort({ getActivityPage })
    renderApp(basePort(), '/activity', { pagesPort: port })
    await screen.findByText('任务已启动')

    fireEvent.change(screen.getByLabelText('类别'), { target: { value: 'service' } })
    await waitFor(() =>
      expect(getActivityPage).toHaveBeenLastCalledWith({
        limit: 50,
        includeRemoved: false,
        category: 'service',
      }),
    )

    fireEvent.change(screen.getByLabelText('严重级别'), { target: { value: 'error' } })
    await waitFor(() =>
      expect(getActivityPage).toHaveBeenLastCalledWith({
        limit: 50,
        includeRemoved: false,
        category: 'service',
        severity: 'error',
      }),
    )

    const before = Date.now()
    fireEvent.change(screen.getByLabelText('时间范围'), { target: { value: 'hour' } })
    await waitFor(() => expect(getActivityPage).toHaveBeenCalledTimes(4))
    const hourQuery = getActivityPage.mock.calls[3][0] as { from?: string }
    expect(hourQuery.from).toBeDefined()
    const from = Date.parse(hourQuery.from ?? '')
    expect(from).toBeGreaterThanOrEqual(before - 60 * 60 * 1000 - 1000)
    expect(from).toBeLessThanOrEqual(Date.now() - 60 * 60 * 1000 + 1000)

    fireEvent.click(screen.getByRole('checkbox', { name: '包含已移除记录' }))
    await waitFor(() =>
      expect(getActivityPage).toHaveBeenLastCalledWith(
        expect.objectContaining({ includeRemoved: true, category: 'service', severity: 'error' }),
      ),
    )

    // 空结果 + 存在筛选 → 筛选无结果空态
    expect(
      await screen.findByRole('heading', { level: 2, name: '当前筛选条件下没有活动' }),
    ).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '重置筛选' })).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '清除筛选' }))
    await waitFor(() =>
      expect(getActivityPage).toHaveBeenLastCalledWith({ limit: 50, includeRemoved: false }),
    )
    expect((screen.getByLabelText('类别') as HTMLSelectElement).value).toBe('all')
    expect((screen.getByLabelText('严重级别') as HTMLSelectElement).value).toBe('all')
    expect((screen.getByLabelText('时间范围') as HTMLSelectElement).value).toBe('all')
    expect(screen.getByRole('checkbox', { name: '包含已移除记录' })).not.toBeChecked()
  })

  it('没有任何事件且无筛选时显示空态，不显示清除筛选', async () => {
    const port = pagesPort({ getActivityPage: vi.fn().mockResolvedValue(activityPage([])) })
    renderApp(basePort(), '/activity', { pagesPort: port })

    expect(
      await screen.findByRole('heading', { level: 2, name: '当前没有事件' }),
    ).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '清除筛选' })).toBeNull()
    expect(screen.queryByRole('button', { name: '重置筛选' })).toBeNull()
  })

  it('加载更多使用 beforeId 游标、去重合并并支持错误重试', async () => {
    const getActivityPage = vi
      .fn()
      .mockResolvedValueOnce(
        activityPage([activityItem(3, { message: '活动 3' }), activityItem(2, { message: '活动 2' })], {
          nextCursor: 2,
        }),
      )
      .mockRejectedValueOnce(new Error('分页读取失败'))
      .mockResolvedValueOnce(
        activityPage(
          [
            activityItem(2, { message: '活动 2' }),
            activityItem(1, { message: '活动 1' }),
          ],
          { nextCursor: null },
        ),
      )
    const port = pagesPort({ getActivityPage })
    renderApp(basePort(), '/activity', { pagesPort: port })

    expect(await screen.findByText('共 2 条活动')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '加载更多' }))
    await waitFor(() => expect(getActivityPage).toHaveBeenCalledTimes(2))
    expect(getActivityPage).toHaveBeenLastCalledWith({
      limit: 50,
      includeRemoved: false,
      beforeId: 2,
    })
    expect(await screen.findByText('加载更多失败：分页读取失败')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '加载更多' })).toBeEnabled()

    fireEvent.click(screen.getByRole('button', { name: '加载更多' }))
    expect(await screen.findByText('共 3 条活动')).toBeInTheDocument()
    expect(screen.getAllByText('活动 2')).toHaveLength(1)
    expect(screen.getByText('活动 1')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '加载更多' })).toBeNull()
  })

  it('读取失败显示页面级错误并可重试', async () => {
    const getActivityPage = vi
      .fn()
      .mockRejectedValueOnce(new Error('索引重建中'))
      .mockResolvedValue(activityPage([activityItem(1, { message: '重新读到活动' })]))
    const port = pagesPort({ getActivityPage })
    renderApp(basePort(), '/activity', { pagesPort: port })

    expect(
      await screen.findByRole('heading', { level: 2, name: '活动读取失败' }),
    ).toBeInTheDocument()
    expect(screen.getByText('无法读取活动记录：索引重建中')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByText('重新读到活动')).toBeInTheDocument()
    expect(getActivityPage).toHaveBeenCalledTimes(2)
  })
})
