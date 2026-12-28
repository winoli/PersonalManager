import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type { ShellPort } from '@/components/shell/contracts'
import type { ActivityItem, ExecutionHistoryPage, RequestHistoryPage, ServiceSessionHistoryPage } from '@/api/client'
import {
  activityItem,
  activityPage,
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

function archivedActivity(registrationId: string, kind: string, overrides: Partial<ActivityItem> = {}): ActivityItem {
  return activityItem(10, {
    category: kind as ActivityItem['category'],
    entityType: kind,
    entityId: registrationId,
    registrationId,
    kind: 'registration_archived',
    message: `Archived ${kind} registration \`demo.reg\``,
    createdAt: SAMPLE_TIME,
    navigateTo: `/history/removed/${registrationId}`,
    payload: { manifestId: 'demo.reg', kind, name: '订单同步', clearKv: false },
    ...overrides,
  })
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

describe('/history/removed/:registrationId 只读归档页（doc/04 §4.9）', () => {
  it('用 registration_archived Activity 展示归档快照，并诚实标注后端未提供的字段', async () => {
    const getActivityPage = vi.fn().mockResolvedValue(
      activityPage([otherActivity(11, 't1'), archivedActivity('t1', 'task')], { revision: 7 }),
    )
    const port = pagesPort({ getActivityPage })
    renderRemoved(port)

    const snapshot = await screen.findByRole('region', { name: '归档快照' })
    expect(getActivityPage).toHaveBeenCalledWith({ includeRemoved: true, limit: 100 })
    expect(within(snapshot).getByText('订单同步')).toBeInTheDocument()
    expect(within(snapshot).getByText('demo.reg')).toBeInTheDocument()
    expect(within(snapshot).getByText('任务')).toBeInTheDocument()
    expect(within(snapshot).getByText('2026-12-26 09:02:03')).toBeInTheDocument()
    expect(within(snapshot).getByText('否')).toBeInTheDocument()
    expect(within(snapshot).getByText(/归档快照读取命令/)).toBeInTheDocument()
  })

  it('任务归档：复用现有历史 IPC 展示请求 / 执行摘要与日志状态，不显示运行入口', async () => {
    const getActivityPage = vi.fn().mockResolvedValue(activityPage([archivedActivity('t1', 'task')]))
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
    const port = pagesPort({ getActivityPage, getTaskRequestHistory, getExecutionHistory })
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
    const getActivityPage = vi.fn().mockResolvedValue(activityPage([archivedActivity('s1', 'service')]))
    const getServiceSessionHistory = vi.fn().mockResolvedValue(
      serviceSessionHistoryPage([
        serviceSessionHistoryItem({ sessionId: 'sess-1', registrationId: 's1', logAvailable: false }),
      ]) satisfies ServiceSessionHistoryPage,
    )
    const port = pagesPort({ getActivityPage, getServiceSessionHistory })
    renderRemoved(port, 's1')

    const sessions = await screen.findByRole('region', { name: '历史会话' })
    expect(getServiceSessionHistory).toHaveBeenCalledWith('s1', { limit: 10 })
    expect(await within(sessions).findByText('sess-1')).toBeInTheDocument()
    expect(await within(sessions).findByText('日志已清理')).toBeInTheDocument()
    expect(within(sessions).queryByRole('button', { name: '查看日志' })).toBeNull()
  })

  it('插件归档：读取插件动作运行记录', async () => {
    const getActivityPage = vi.fn().mockResolvedValue(activityPage([archivedActivity('reg1', 'plugin')]))
    const listPluginActionRuns = vi.fn().mockResolvedValue([
      pluginActionRun({ id: 'run-1', actionId: 'load', state: 'succeeded' }),
    ])
    const port = pagesPort({ getActivityPage, listPluginActionRuns })
    renderRemoved(port, 'reg1')

    const runs = await screen.findByRole('region', { name: '插件动作运行' })
    expect(listPluginActionRuns).toHaveBeenCalledWith('reg1', 20)
    expect(await within(runs).findByText('run-1')).toBeInTheDocument()
  })

  it('展示归档原因与活动，并提供重新登记入口（预填类型，目录诚实说明）', async () => {
    const getActivityPage = vi.fn().mockResolvedValue(
      activityPage([otherActivity(11, 't1'), archivedActivity('t1', 'task')]),
    )
    const port = pagesPort({ getActivityPage })
    renderRemoved(port)

    const activity = await screen.findByRole('region', { name: '归档原因与活动' })
    expect(await within(activity).findByText(/Archived task registration/)).toBeInTheDocument()
    expect(await within(activity).findByText('执行结束 11')).toBeInTheDocument()
    expect(
      screen.getByText(/后端暂未提供归档目录读取/),
    ).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '去重新登记' }))
    await waitFor(() => {
      expect(window.location.pathname).toBe('/scripts/register')
      expect(window.location.search).toContain('kind=task')
    })
    const directory = (await screen.findByLabelText('扩展包目录')) as HTMLInputElement
    expect(directory).toHaveValue('')
  })

  it('找不到归档 Activity 时显示诚实空态与重试', async () => {
    const getActivityPage = vi.fn().mockResolvedValue(activityPage([]))
    const port = pagesPort({ getActivityPage })
    renderRemoved(port)

    expect(
      await screen.findByText(/全局活动中没有登记项 t1 的归档或历史记录/),
    ).toBeInTheDocument()
    expect(screen.queryByRole('region', { name: '归档快照' })).toBeNull()

    getActivityPage.mockResolvedValue(
      activityPage([archivedActivity('t1', 'task')]),
    )
    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByRole('region', { name: '归档快照' })).toBeInTheDocument()
  })

  it('活动读取失败时显示页面级错误', async () => {
    const getActivityPage = vi.fn().mockRejectedValue(new Error('db unavailable'))
    const port = pagesPort({ getActivityPage })
    renderRemoved(port)

    expect(await screen.findByText(/归档记录读取失败/)).toBeInTheDocument()
    expect(await screen.findByText(/db unavailable/)).toBeInTheDocument()
  })
})
