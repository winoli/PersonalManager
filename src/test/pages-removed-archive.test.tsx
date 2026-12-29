import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type { ShellPort } from '@/components/shell/contracts'
import type {
  ActivityItem,
  ExecutionHistoryPage,
  RequestHistoryPage,
  ServiceSessionHistoryPage,
} from '@/api/client'
import {
  activityItem,
  archivedRegistrationDetail,
  executionHistoryItem,
  executionHistoryPage,
  navSnapshot,
  pagesPort,
  renderApp,
  requestHistoryItem,
  requestHistoryPage,
  SAMPLE_TIME,
  serviceSessionHistoryItem,
  serviceSessionHistoryPage,
} from './helpers'
import { pluginActionRun } from './pluginFixtures'

function basePort(): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
  }
}

function otherActivity(id: number, registrationId: string): ActivityItem {
  return activityItem(id, {
    category: 'task',
    entityType: 'execution',
    entityId: 'exec-1',
    registrationId,
    kind: 'task_execution_finished',
    message: `执行结束 ${id}`,
    createdAt: SAMPLE_TIME,
    navigateTo: null,
    payload: null,
  })
}

function renderRemoved(port: ReturnType<typeof pagesPort>, id = 't1') {
  return renderApp(basePort(), `/history/removed/${id}`, { pagesPort: port })
}

const notFoundError = () =>
  Object.assign(new Error('registration `t1` not found or not archived'), { code: 'not_found' })

describe('/history/removed/:registrationId 只读归档页（doc/04 §4.9）', () => {
  it('挂载时单次调用 getArchivedRegistrationDetail，渲染完整归档快照（含版本与路径）', async () => {
    const detail = archivedRegistrationDetail({
      revision: 5,
      registrationId: 't1',
      name: '订单同步',
      kind: 'task',
      manifestId: 'demo.orders',
      version: '1.0.0',
      path: 'C:\\Scripts\\orders',
      removedAt: SAMPLE_TIME,
      createdAt: '2026-12-01T00:00:00.000Z',
      updatedAt: '2026-12-20T00:00:00.000Z',
      icon: '📦',
      description: '定时同步订单数据',
      activities: [otherActivity(11, 't1')],
      nextCursor: null,
    })
    const getArchivedRegistrationDetail = vi.fn().mockResolvedValue(detail)
    const port = pagesPort({ getArchivedRegistrationDetail })
    renderRemoved(port)

    const snapshot = await screen.findByRole('region', { name: '归档快照' })
    expect(getArchivedRegistrationDetail).toHaveBeenCalledTimes(1)
    expect(getArchivedRegistrationDetail).toHaveBeenCalledWith('t1')
    expect(port.getActivityPage).not.toHaveBeenCalled()

    expect(within(snapshot).getByText('订单同步')).toBeInTheDocument()
    expect(within(snapshot).getByText('任务')).toBeInTheDocument()
    expect(within(snapshot).getByText('demo.orders')).toBeInTheDocument()
    expect(within(snapshot).getByText('1.0.0')).toBeInTheDocument()
    expect(within(snapshot).getByText('C:\\Scripts\\orders')).toBeInTheDocument()
    expect(within(snapshot).getByText('2026-12-26 09:02:03')).toBeInTheDocument()
    expect(within(snapshot).getByText('📦')).toBeInTheDocument()
    expect(within(snapshot).getByText('定时同步订单数据')).toBeInTheDocument()

    // 「后端尚未提供」类提示文案全部移除
    expect(screen.queryByText(/归档快照读取命令/)).toBeNull()
    expect(screen.queryByText(/归档事件/)).toBeNull()
  })

  it('活动列表渲染返回的 activities，加载更多按 nextCursor 分页，null 时无按钮', async () => {
    const first = archivedRegistrationDetail({
      activities: [otherActivity(30, 't1')],
      nextCursor: 20,
    })
    const second = archivedRegistrationDetail({
      revision: 4,
      activities: [otherActivity(10, 't1')],
      nextCursor: null,
    })
    const getArchivedRegistrationDetail = vi
      .fn()
      .mockResolvedValueOnce(first)
      .mockResolvedValueOnce(second)
    const port = pagesPort({ getArchivedRegistrationDetail })
    renderRemoved(port)

    const activity = await screen.findByRole('region', { name: '归档原因与活动' })
    expect(await within(activity).findByText('执行结束 30')).toBeInTheDocument()
    expect(getArchivedRegistrationDetail).toHaveBeenCalledTimes(1)
    expect(within(activity).getByRole('button', { name: '加载更多' })).toBeEnabled()

    fireEvent.click(within(activity).getByRole('button', { name: '加载更多' }))
    await waitFor(() =>
      expect(getArchivedRegistrationDetail).toHaveBeenLastCalledWith('t1', 20),
    )
    expect(await within(activity).findByText('执行结束 10')).toBeInTheDocument()
    expect(within(activity).getByText('执行结束 30')).toBeInTheDocument()
    expect(within(activity).queryByRole('button', { name: '加载更多' })).toBeNull()
  })

  it('加载更多失败显示真实错误，可再次加载；已有活动保留', async () => {
    const first = archivedRegistrationDetail({
      activities: [otherActivity(30, 't1')],
      nextCursor: 20,
    })
    const second = archivedRegistrationDetail({
      activities: [otherActivity(10, 't1')],
      nextCursor: null,
    })
    const getArchivedRegistrationDetail = vi
      .fn()
      .mockResolvedValueOnce(first)
      .mockRejectedValueOnce(new Error('数据库忙'))
      .mockResolvedValueOnce(second)
    const port = pagesPort({ getArchivedRegistrationDetail })
    renderRemoved(port)

    const activity = await screen.findByRole('region', { name: '归档原因与活动' })
    expect(await within(activity).findByText('执行结束 30')).toBeInTheDocument()

    fireEvent.click(within(activity).getByRole('button', { name: '加载更多' }))
    expect(
      await within(activity).findByText('加载更多活动失败：数据库忙'),
    ).toBeInTheDocument()
    expect(within(activity).getByText('执行结束 30')).toBeInTheDocument()

    fireEvent.click(within(activity).getByRole('button', { name: '加载更多' }))
    await waitFor(() =>
      expect(getArchivedRegistrationDetail).toHaveBeenLastCalledWith('t1', 20),
    )
    expect(await within(activity).findByText('执行结束 10')).toBeInTheDocument()
    expect(within(activity).queryByText(/加载更多活动失败/)).toBeNull()
  })

  it('任务归档：复用现有历史 IPC 展示请求 / 执行摘要与日志状态，不显示运行入口', async () => {
    const getArchivedRegistrationDetail = vi
      .fn()
      .mockResolvedValue(archivedRegistrationDetail({ kind: 'task' }))
    const getTaskRequestHistory = vi.fn().mockResolvedValue(
      requestHistoryPage([
        requestHistoryItem({
          requestId: 'req-1',
          registrationId: 't1',
          status: 'started',
          createdAt: SAMPLE_TIME,
        }),
      ]) satisfies RequestHistoryPage,
    )
    const getExecutionHistory = vi.fn().mockResolvedValue(
      executionHistoryPage([
        executionHistoryItem({
          executionId: 'exec-1',
          registrationId: 't1',
          state: 'succeeded',
          runId: 'run-1',
          exitCode: 0,
        }),
      ]) satisfies ExecutionHistoryPage,
    )
    const port = pagesPort({ getArchivedRegistrationDetail, getTaskRequestHistory, getExecutionHistory })
    renderRemoved(port)

    const requests = await screen.findByRole('region', { name: '请求历史' })
    expect(getTaskRequestHistory).toHaveBeenCalledWith('t1', { limit: 10 })
    expect(await within(requests).findByText('req-1')).toBeInTheDocument()
    const executions = screen.getByRole('region', { name: '执行历史' })
    expect(getExecutionHistory).toHaveBeenCalledWith('t1', { limit: 10 })
    expect(await within(executions).findByText('exec-1')).toBeInTheDocument()
    expect(await within(executions).findByText('日志可查看')).toBeInTheDocument()

    fireEvent.click(within(executions).getByRole('button', { name: '查看日志' }))
    await waitFor(() => expect(port.getRunLogPage).toHaveBeenCalled())

    expect(screen.queryByRole('button', { name: '运行' })).toBeNull()
    expect(screen.queryByRole('button', { name: '停止' })).toBeNull()
    expect(screen.queryByRole('button', { name: '启动' })).toBeNull()
  })

  it('服务归档：读取服务会话历史；日志已清理时不提供日志按钮', async () => {
    const getArchivedRegistrationDetail = vi
      .fn()
      .mockResolvedValue(
        archivedRegistrationDetail({
          registrationId: 's1',
          name: '资料库',
          kind: 'service',
          manifestId: 'demo.web',
          path: 'C:\\Services\\web',
        }),
      )
    const getServiceSessionHistory = vi.fn().mockResolvedValue(
      serviceSessionHistoryPage([
        serviceSessionHistoryItem({ sessionId: 'sess-1', registrationId: 's1', logAvailable: false }),
      ]) satisfies ServiceSessionHistoryPage,
    )
    const port = pagesPort({ getArchivedRegistrationDetail, getServiceSessionHistory })
    renderRemoved(port, 's1')

    const sessions = await screen.findByRole('region', { name: '历史会话' })
    expect(getServiceSessionHistory).toHaveBeenCalledWith('s1', { limit: 10 })
    expect(await within(sessions).findByText('sess-1')).toBeInTheDocument()
    expect(await within(sessions).findByText('日志已清理')).toBeInTheDocument()
    expect(within(sessions).queryByRole('button', { name: '查看日志' })).toBeNull()
  })

  it('插件归档：读取插件动作运行记录', async () => {
    const getArchivedRegistrationDetail = vi.fn().mockResolvedValue(
      archivedRegistrationDetail({
        registrationId: 'reg1',
        name: '演示插件',
        kind: 'plugin',
        manifestId: 'demo.plugin',
        path: 'C:\\Plugins\\demo',
      }),
    )
    const listPluginActionRuns = vi.fn().mockResolvedValue([
      pluginActionRun({ id: 'run-1', actionId: 'load', state: 'succeeded' }),
    ])
    const port = pagesPort({ getArchivedRegistrationDetail, listPluginActionRuns })
    renderRemoved(port, 'reg1')

    const runs = await screen.findByRole('region', { name: '插件动作运行' })
    expect(listPluginActionRuns).toHaveBeenCalledWith('reg1', 20)
    expect(await within(runs).findByText('run-1')).toBeInTheDocument()
  })

  it('重新登记入口按真实归档路径预填目录', async () => {
    const getArchivedRegistrationDetail = vi.fn().mockResolvedValue(
      archivedRegistrationDetail({ path: 'C:\\Scripts\\orders' }),
    )
    const port = pagesPort({ getArchivedRegistrationDetail })
    renderRemoved(port)

    fireEvent.click(await screen.findByRole('button', { name: '去重新登记' }))
    await waitFor(() => {
      expect(window.location.pathname).toBe('/scripts/register')
      expect(window.location.search).toContain('kind=task')
      expect(window.location.search).toContain('directory=C%3A%5CScripts%5Corders')
    })
    const directory = (await screen.findByLabelText('扩展包目录')) as HTMLInputElement
    expect(directory).toHaveValue('C:\\Scripts\\orders')
  })

  it('not_found（登记项不存在或未移除）显示诚实错误态', async () => {
    const getArchivedRegistrationDetail = vi.fn().mockRejectedValue(notFoundError())
    const port = pagesPort({ getArchivedRegistrationDetail })
    renderRemoved(port)

    expect(await screen.findByText('没有找到归档记录')).toBeInTheDocument()
    expect(
      screen.getByText('登记项 t1 不存在，或尚未被移除归档；请确认登记项 ID 是否正确。'),
    ).toBeInTheDocument()
    expect(screen.queryByRole('region', { name: '归档快照' })).toBeNull()
  })

  it('加载失败显示页面级错误并可重试，重试仍是单次查询', async () => {
    const detail = archivedRegistrationDetail({ activities: [otherActivity(11, 't1')] })
    const getArchivedRegistrationDetail = vi
      .fn()
      .mockRejectedValueOnce(new Error('db unavailable'))
      .mockResolvedValue(detail)
    const port = pagesPort({ getArchivedRegistrationDetail })
    renderRemoved(port)

    expect(await screen.findByText(/归档记录读取失败/)).toBeInTheDocument()
    expect(await screen.findByText(/db unavailable/)).toBeInTheDocument()
    expect(screen.queryByRole('region', { name: '归档快照' })).toBeNull()

    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByRole('region', { name: '归档快照' })).toBeInTheDocument()
    expect(getArchivedRegistrationDetail).toHaveBeenCalledTimes(2)
    for (const call of getArchivedRegistrationDetail.mock.calls) {
      expect(call[0]).toBe('t1')
    }
  })
})
