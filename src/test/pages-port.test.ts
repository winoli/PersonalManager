import { beforeEach, describe, expect, it, vi } from 'vitest'

const listenMock = vi.hoisted(() => vi.fn())

const clientMocks = vi.hoisted(() => ({
  applyConfigImport: vi.fn(),
  cancelQueuedRequest: vi.fn(),
  createNotificationChannel: vi.fn(),
  createNotificationRoute: vi.fn(),
  deleteNotificationChannel: vi.fn(),
  deleteNotificationRoute: vi.fn(),
  deleteTaskSchedule: vi.fn(),
  exportConfig: vi.fn(),
  getActivityPage: vi.fn(),
  getDashboard: vi.fn(),
  getExecutionDetail: vi.fn(),
  getExecutionHistory: vi.fn(),
  getNotificationDeliveries: vi.fn(),
  getQuietHours: vi.fn(),
  getRequestDetail: vi.fn(),
  getRunLogPage: vi.fn(),
  getServiceDetail: vi.fn(),
  getServiceLogPage: vi.fn(),
  getServiceSessionDetail: vi.fn(),
  getServiceSessionHistory: vi.fn(),
  getTaskDetail: vi.fn(),
  getTaskRequestHistory: vi.fn(),
  getTaskSchedule: vi.fn(),
  listNotificationChannels: vi.fn(),
  listNotificationRoutes: vi.fn(),
  precheckRegistration: vi.fn(),
  previewConfigImport: vi.fn(),
  previewTaskSchedule: vi.fn(),
  registerPackage: vi.fn(),
  restartService: vi.fn(),
  runTask: vi.fn(),
  saveTaskSchedule: vi.fn(),
  setTaskScheduleEnabled: vi.fn(),
  startService: vi.fn(),
  stopExecution: vi.fn(),
  stopService: vi.fn(),
  stopTaskExecutions: vi.fn(),
  tailRunLog: vi.fn(),
  tailServiceLog: vi.fn(),
  testNotificationChannel: vi.fn(),
  updateNotificationChannel: vi.fn(),
  updateNotificationRoute: vi.fn(),
  updateQuietHours: vi.fn(),
  updateServicePolicy: vi.fn(),
  updateTaskPolicy: vi.fn(),
}))

vi.mock('@tauri-apps/api/event', () => ({ listen: listenMock }))
vi.mock('@/api/client', () => clientMocks)

import { createPagesClientPort } from '@/components/pages/clientPort'
import { subscribeNavigateEvents } from '@/components/shell/navigationEvents'

beforeEach(() => {
  vi.clearAllMocks()
})

async function flushMicrotasks(): Promise<void> {
  await Promise.resolve()
  await Promise.resolve()
  await Promise.resolve()
}

describe('createPagesClientPort（真实 IPC 适配）', () => {
  it('每个方法调用对应的 client 函数并原样返回结果', async () => {
    const port = createPagesClientPort()
    const values = new Map<keyof typeof clientMocks, unknown>()
    for (const key of Object.keys(clientMocks) as (keyof typeof clientMocks)[]) {
      const value = { from: key }
      values.set(key, value)
      clientMocks[key].mockResolvedValue(value)
    }

    await expect(port.getDashboard()).resolves.toBe(values.get('getDashboard'))
    expect(clientMocks.getDashboard).toHaveBeenCalledWith()

    await expect(port.getActivityPage()).resolves.toBe(values.get('getActivityPage'))
    expect(clientMocks.getActivityPage).toHaveBeenLastCalledWith({})
    const query = { category: 'task' as const, limit: 50, includeRemoved: true }
    await port.getActivityPage(query)
    expect(clientMocks.getActivityPage).toHaveBeenLastCalledWith(query)

    await expect(port.getTaskDetail('t1')).resolves.toBe(values.get('getTaskDetail'))
    expect(clientMocks.getTaskDetail).toHaveBeenCalledWith('t1')

    await expect(port.getServiceDetail('s1')).resolves.toBe(values.get('getServiceDetail'))
    expect(clientMocks.getServiceDetail).toHaveBeenCalledWith('s1')

    await expect(port.getExecutionDetail('exec-1')).resolves.toBe(values.get('getExecutionDetail'))
    expect(clientMocks.getExecutionDetail).toHaveBeenCalledWith('exec-1')

    await expect(port.precheckRegistration('C:\\Scripts\\a')).resolves.toBe(
      values.get('precheckRegistration'),
    )
    expect(clientMocks.precheckRegistration).toHaveBeenCalledWith('C:\\Scripts\\a')

    const registerRequest = { directory: 'C:\\Scripts\\a', trustConfirmed: true }
    await expect(port.registerPackage(registerRequest)).resolves.toBe(
      values.get('registerPackage'),
    )
    expect(clientMocks.registerPackage).toHaveBeenCalledWith(registerRequest)

    await expect(port.stopExecution('exec-1')).resolves.toBe(values.get('stopExecution'))
    expect(clientMocks.stopExecution).toHaveBeenCalledWith('exec-1')

    await expect(port.stopTaskExecutions('t1')).resolves.toBe(
      values.get('stopTaskExecutions'),
    )
    expect(clientMocks.stopTaskExecutions).toHaveBeenCalledWith('t1')

    await expect(port.cancelQueuedRequest('req-1')).resolves.toBe(
      values.get('cancelQueuedRequest'),
    )
    expect(clientMocks.cancelQueuedRequest).toHaveBeenCalledWith('req-1')

    await expect(port.startService('s1')).resolves.toBe(values.get('startService'))
    expect(clientMocks.startService).toHaveBeenCalledWith('s1')

    await expect(port.stopService('s1')).resolves.toBe(values.get('stopService'))
    expect(clientMocks.stopService).toHaveBeenCalledWith('s1')

    await expect(port.restartService('s1')).resolves.toBe(values.get('restartService'))
    expect(clientMocks.restartService).toHaveBeenCalledWith('s1')

    await expect(port.getTaskRequestHistory('t1')).resolves.toBe(
      values.get('getTaskRequestHistory'),
    )
    expect(clientMocks.getTaskRequestHistory).toHaveBeenLastCalledWith('t1', {})
    const requestQuery = { status: 'started' as const, beforeId: 12, limit: 20 }
    await port.getTaskRequestHistory('t1', requestQuery)
    expect(clientMocks.getTaskRequestHistory).toHaveBeenLastCalledWith('t1', requestQuery)

    await expect(port.getRequestDetail('req-1')).resolves.toBe(values.get('getRequestDetail'))
    expect(clientMocks.getRequestDetail).toHaveBeenCalledWith('req-1')

    await expect(port.getExecutionHistory('t1')).resolves.toBe(values.get('getExecutionHistory'))
    expect(clientMocks.getExecutionHistory).toHaveBeenLastCalledWith('t1', {})
    const executionQuery = { state: 'failed' as const, beforeId: 9, limit: 20 }
    await port.getExecutionHistory('t1', executionQuery)
    expect(clientMocks.getExecutionHistory).toHaveBeenLastCalledWith('t1', executionQuery)

    await expect(port.getServiceSessionHistory('s1')).resolves.toBe(
      values.get('getServiceSessionHistory'),
    )
    expect(clientMocks.getServiceSessionHistory).toHaveBeenLastCalledWith('s1', {})
    const sessionQuery = { state: 'ready' as const, beforeId: 5, limit: 20 }
    await port.getServiceSessionHistory('s1', sessionQuery)
    expect(clientMocks.getServiceSessionHistory).toHaveBeenLastCalledWith('s1', sessionQuery)

    await expect(port.getServiceSessionDetail('sess-1')).resolves.toBe(
      values.get('getServiceSessionDetail'),
    )
    expect(clientMocks.getServiceSessionDetail).toHaveBeenCalledWith('sess-1')

    await expect(port.getRunLogPage('run-1')).resolves.toBe(values.get('getRunLogPage'))
    expect(clientMocks.getRunLogPage).toHaveBeenLastCalledWith('run-1', {})
    const beforeQuery = { stream: 'stderr' as const, beforeOffset: 2048, limit: 100 }
    await port.getRunLogPage('run-1', beforeQuery)
    expect(clientMocks.getRunLogPage).toHaveBeenLastCalledWith('run-1', beforeQuery)

    await expect(port.tailRunLog('run-1')).resolves.toBe(values.get('tailRunLog'))
    expect(clientMocks.tailRunLog).toHaveBeenLastCalledWith('run-1', {})
    const afterQuery = { stream: 'stdout' as const, afterOffset: 1024, limit: 100 }
    await port.tailRunLog('run-1', afterQuery)
    expect(clientMocks.tailRunLog).toHaveBeenLastCalledWith('run-1', afterQuery)

    await expect(port.getServiceLogPage('sess-1')).resolves.toBe(values.get('getServiceLogPage'))
    expect(clientMocks.getServiceLogPage).toHaveBeenLastCalledWith('sess-1', {})
    await port.getServiceLogPage('sess-1', beforeQuery)
    expect(clientMocks.getServiceLogPage).toHaveBeenLastCalledWith('sess-1', beforeQuery)

    await expect(port.tailServiceLog('sess-1')).resolves.toBe(values.get('tailServiceLog'))
    expect(clientMocks.tailServiceLog).toHaveBeenLastCalledWith('sess-1', {})
    await port.tailServiceLog('sess-1', afterQuery)
    expect(clientMocks.tailServiceLog).toHaveBeenLastCalledWith('sess-1', afterQuery)
  })

  it('runTask 透传 inputs 与幂等键，缺省时补 null', async () => {
    const port = createPagesClientPort()
    clientMocks.runTask.mockResolvedValue({ requestId: 'req-1', outcome: 'started' })

    await expect(port.runTask('t1')).resolves.toEqual({ requestId: 'req-1', outcome: 'started' })
    expect(clientMocks.runTask).toHaveBeenLastCalledWith('t1', null, null)

    await port.runTask('t1', { a: 1 }, 'key-1')
    expect(clientMocks.runTask).toHaveBeenLastCalledWith('t1', { a: 1 }, 'key-1')

    await port.runTask('t1', null, 'key-2')
    expect(clientMocks.runTask).toHaveBeenLastCalledWith('t1', null, 'key-2')
  })

  it('配置导入导出方法调用对应的 client 函数', async () => {
    const port = createPagesClientPort()
    const exported = { formatVersion: 3, exportedAt: '2026-12-26T01:02:03.000Z', settings: {}, registrations: [] }
    const preview = { formatVersion: 3, previewToken: 'token-1', settingsDiff: [], themeFallbacks: [], registrations: [], unsupportedModules: [], canApply: true }
    const applied = { revision: 2, appliedSettings: true, registrations: [], suppressedAutoStart: [] }
    clientMocks.exportConfig.mockResolvedValue(exported)
    clientMocks.previewConfigImport.mockResolvedValue(preview)
    clientMocks.applyConfigImport.mockResolvedValue(applied)

    await expect(port.exportConfig()).resolves.toBe(exported)
    expect(clientMocks.exportConfig).toHaveBeenCalledWith()

    const content = '{"formatVersion":3}'
    await expect(port.previewConfigImport(content)).resolves.toBe(preview)
    expect(clientMocks.previewConfigImport).toHaveBeenCalledWith(content)

    const request = { content, previewToken: 'token-1', applySettings: true, decisions: [] }
    await expect(port.applyConfigImport(request)).resolves.toBe(applied)
    expect(clientMocks.applyConfigImport).toHaveBeenCalledWith(request)

    const failure = Object.assign(new Error('preview stale'), {
      code: 'conflict',
      detail: 'preview_stale',
      retryable: true,
    })
    clientMocks.applyConfigImport.mockRejectedValueOnce(failure)
    await expect(port.applyConfigImport(request)).rejects.toBe(failure)
    expect(clientMocks.applyConfigImport).toHaveBeenCalledTimes(2)
  })

  it('任务计划与策略方法调用对应的 client 函数（缺省参数补 null）', async () => {
    const port = createPagesClientPort()
    const spec = { type: 'daily', localTime: '09:00:00', timeZone: 'UTC' } as const
    const preview = { spec, occurrences: ['2026-12-30T09:00:00.000Z'] }
    const snapshot = {
      revision: 2,
      scheduleId: 'sch-1',
      registrationId: 't1',
      spec,
      enabled: true,
      lastScheduledAt: null,
      lastOccurrenceUtc: null,
      nextOccurrenceUtc: '2026-12-30T09:00:00.000Z',
    }
    const deleted = { revision: 3, registrationId: 't1', deleted: true }
    const policy = {
      timeoutSeconds: null,
      maxRetries: 0,
      retryIntervalSeconds: 30,
      stopGraceSeconds: 10,
      overlapPolicy: 'skip' as const,
      maxParallelExecutions: 4,
    }
    const taskPolicy = { revision: 2, registrationId: 't1', policy }
    const servicePolicy = {
      autoStart: false,
      readyTimeoutSeconds: 60,
      maxRestarts: 3,
      restartBackoffSeconds: [5, 15, 30],
      autoRestartEnabled: false,
      stableResetSeconds: 300,
      stopGraceSeconds: 10,
    }
    const serviceSnapshot = { revision: 2, registrationId: 's1', policy: servicePolicy }
    clientMocks.previewTaskSchedule.mockResolvedValue(preview)
    clientMocks.getTaskSchedule.mockResolvedValue(snapshot)
    clientMocks.saveTaskSchedule.mockResolvedValue(snapshot)
    clientMocks.setTaskScheduleEnabled.mockResolvedValue(snapshot)
    clientMocks.deleteTaskSchedule.mockResolvedValue(deleted)
    clientMocks.updateTaskPolicy.mockResolvedValue(taskPolicy)
    clientMocks.updateServicePolicy.mockResolvedValue(serviceSnapshot)

    await expect(port.previewTaskSchedule(spec)).resolves.toBe(preview)
    expect(clientMocks.previewTaskSchedule).toHaveBeenLastCalledWith(spec, null)
    await port.previewTaskSchedule(spec, 5)
    expect(clientMocks.previewTaskSchedule).toHaveBeenLastCalledWith(spec, 5)

    await expect(port.getTaskSchedule('t1')).resolves.toBe(snapshot)
    expect(clientMocks.getTaskSchedule).toHaveBeenCalledWith('t1')

    await expect(port.saveTaskSchedule('t1', spec)).resolves.toBe(snapshot)
    expect(clientMocks.saveTaskSchedule).toHaveBeenLastCalledWith('t1', spec, null)
    await port.saveTaskSchedule('t1', spec, false)
    expect(clientMocks.saveTaskSchedule).toHaveBeenLastCalledWith('t1', spec, false)
    // 计划参数预设：显式传入空预设（停用保存、不更新预设）或非敏感预设对象。
    await expect(port.saveTaskSchedule('t1', spec, false, null)).resolves.toBe(snapshot)
    expect(clientMocks.saveTaskSchedule).toHaveBeenLastCalledWith('t1', spec, false, null)
    const preset = { query: 'backup', count: 2 }
    await expect(port.saveTaskSchedule('t1', spec, true, preset)).resolves.toBe(snapshot)
    expect(clientMocks.saveTaskSchedule).toHaveBeenLastCalledWith('t1', spec, true, preset)

    await expect(port.setTaskScheduleEnabled('t1', false)).resolves.toBe(snapshot)
    expect(clientMocks.setTaskScheduleEnabled).toHaveBeenCalledWith('t1', false)

    await expect(port.deleteTaskSchedule('t1')).resolves.toBe(deleted)
    expect(clientMocks.deleteTaskSchedule).toHaveBeenCalledWith('t1')

    await expect(port.updateTaskPolicy('t1', policy)).resolves.toBe(taskPolicy)
    expect(clientMocks.updateTaskPolicy).toHaveBeenCalledWith('t1', policy)

    await expect(port.updateServicePolicy('s1', servicePolicy)).resolves.toBe(serviceSnapshot)
    expect(clientMocks.updateServicePolicy).toHaveBeenCalledWith('s1', servicePolicy)

    const failure = Object.assign(new Error('registration `demo.orders` is not trusted'), {
      code: 'forbidden',
      detail: 'trust_required',
      retryable: false,
    })
    clientMocks.saveTaskSchedule.mockRejectedValueOnce(failure)
    await expect(port.saveTaskSchedule('t1', spec, true)).rejects.toBe(failure)
  })

  it('通知渠道、路由、投递与免打扰方法调用对应 client 函数并透传参数', async () => {
    const port = createPagesClientPort()
    const channelInput = {
      name: '运维 Webhook',
      type: 'webhook' as const,
      params: { url: 'https://hooks.example.test/ops' },
      credentials: { token: 'secret-token' },
      timeoutSeconds: 10,
      rateLimitPerMinute: 20,
      followQuietHours: true,
    }
    const channelView = {
      id: 'ch-1',
      name: '运维 Webhook',
      type: 'webhook' as const,
      enabled: true,
      params: { url: 'https://hooks.example.test/ops' },
      timeoutSeconds: 10,
      rateLimitPerMinute: 20,
      followQuietHours: true,
      builtIn: false,
      hasCredentials: true,
      credentialsRedacted: true as const,
      createdAt: '2026-12-26T01:02:03.000Z',
      updatedAt: '2026-12-26T01:02:03.000Z',
    }
    const routeInput = {
      name: '告警转发',
      enabled: true,
      sortOrder: 10,
      sourceScope: 'tasks' as const,
      sourceRegistrationIds: [],
      minLevel: 'warning' as const,
      targetChannelIds: ['ch-1'],
    }
    const routeView = {
      id: 'route-1',
      ...routeInput,
      builtIn: false,
      createdAt: '2026-12-26T01:02:03.000Z',
      updatedAt: '2026-12-26T01:02:03.000Z',
    }
    const deliveries = [
      {
        id: 1,
        channelId: 'ch-1',
        channelType: 'webhook' as const,
        sourceKey: 'task:t1',
        level: 'error' as const,
        title: '任务失败',
        status: 'failed' as const,
        attempts: 2,
        httpStatus: 503,
        errorSummary: 'HTTP 503',
        startedAt: '2026-12-26T01:02:03.000Z',
        finishedAt: '2026-12-26T01:02:04.000Z',
        durationMs: 1000,
      },
    ]
    const testResult = {
      ok: false,
      status: 'failed' as const,
      attempts: 2,
      httpStatus: 503,
      errorSummary: 'HTTP 503',
      deliveryId: 1,
      channelId: 'ch-1',
    }
    const quiet = { enabled: true, start: '22:00', end: '07:00', allowError: true }
    clientMocks.listNotificationChannels.mockResolvedValue([channelView])
    clientMocks.createNotificationChannel.mockResolvedValue(channelView)
    clientMocks.updateNotificationChannel.mockResolvedValue(channelView)
    clientMocks.deleteNotificationChannel.mockResolvedValue(undefined)
    clientMocks.testNotificationChannel.mockResolvedValue(testResult)
    clientMocks.listNotificationRoutes.mockResolvedValue([routeView])
    clientMocks.createNotificationRoute.mockResolvedValue(routeView)
    clientMocks.updateNotificationRoute.mockResolvedValue(routeView)
    clientMocks.deleteNotificationRoute.mockResolvedValue(undefined)
    clientMocks.getNotificationDeliveries.mockResolvedValue(deliveries)
    clientMocks.getQuietHours.mockResolvedValue(quiet)
    clientMocks.updateQuietHours.mockResolvedValue(quiet)

    await expect(port.listNotificationChannels()).resolves.toEqual([channelView])
    expect(clientMocks.listNotificationChannels).toHaveBeenCalledWith()
    await expect(port.createNotificationChannel(channelInput)).resolves.toEqual(channelView)
    expect(clientMocks.createNotificationChannel).toHaveBeenCalledWith(channelInput)
    await expect(port.updateNotificationChannel('ch-1', channelInput)).resolves.toEqual(channelView)
    expect(clientMocks.updateNotificationChannel).toHaveBeenCalledWith('ch-1', channelInput)
    await expect(port.deleteNotificationChannel('ch-1')).resolves.toBeUndefined()
    expect(clientMocks.deleteNotificationChannel).toHaveBeenCalledWith('ch-1')
    await expect(port.testNotificationChannel('ch-1')).resolves.toEqual(testResult)
    expect(clientMocks.testNotificationChannel).toHaveBeenCalledWith('ch-1')

    await expect(port.listNotificationRoutes()).resolves.toEqual([routeView])
    expect(clientMocks.listNotificationRoutes).toHaveBeenCalledWith()
    await expect(port.createNotificationRoute(routeInput)).resolves.toEqual(routeView)
    expect(clientMocks.createNotificationRoute).toHaveBeenCalledWith(routeInput)
    await expect(port.updateNotificationRoute('route-1', routeInput)).resolves.toEqual(routeView)
    expect(clientMocks.updateNotificationRoute).toHaveBeenCalledWith('route-1', routeInput)
    await expect(port.deleteNotificationRoute('route-1')).resolves.toBeUndefined()
    expect(clientMocks.deleteNotificationRoute).toHaveBeenCalledWith('route-1')

    await expect(port.getNotificationDeliveries()).resolves.toEqual(deliveries)
    expect(clientMocks.getNotificationDeliveries).toHaveBeenLastCalledWith({})
    const query = { channelId: 'ch-1', status: 'failed' as const, limit: 20 }
    await expect(port.getNotificationDeliveries(query)).resolves.toEqual(deliveries)
    expect(clientMocks.getNotificationDeliveries).toHaveBeenLastCalledWith(query)

    await expect(port.getQuietHours()).resolves.toEqual(quiet)
    expect(clientMocks.getQuietHours).toHaveBeenCalledWith()
    await expect(port.updateQuietHours(quiet)).resolves.toEqual(quiet)
    expect(clientMocks.updateQuietHours).toHaveBeenCalledWith(quiet)
  })

  it('错误原样抛出（不重试、不包装）', async () => {
    const port = createPagesClientPort()
    const failure = Object.assign(new Error('服务不可用'), { code: 'unavailable', retryable: true })
    clientMocks.getServiceDetail.mockRejectedValueOnce(failure)
    clientMocks.runTask.mockRejectedValueOnce(failure)

    await expect(port.getServiceDetail('s1')).rejects.toBe(failure)
    await expect(port.runTask('t1')).rejects.toBe(failure)
    clientMocks.getRunLogPage.mockRejectedValueOnce(failure)
    await expect(port.getRunLogPage('run-1')).rejects.toBe(failure)
    expect(clientMocks.getServiceDetail).toHaveBeenCalledTimes(1)
    expect(clientMocks.runTask).toHaveBeenCalledTimes(1)
    expect(clientMocks.getRunLogPage).toHaveBeenCalledTimes(1)
  })
})

describe('subscribeNavigateEvents（pm-navigate 路由订阅）', () => {
  type EventHandler = (event: { payload: unknown }) => void

  function captureListen() {
    let captured: EventHandler | null = null
    const unlisten = vi.fn()
    listenMock.mockImplementation((_event: string, handler: EventHandler) => {
      captured = handler
      return Promise.resolve(unlisten)
    })
    return { current: () => captured, unlisten }
  }

  it('订阅 pm-navigate，只接受非空字符串载荷，退订后忽略后续事件', async () => {
    const listen = captureListen()
    const onNavigate = vi.fn()
    const stop = subscribeNavigateEvents(onNavigate)
    await flushMicrotasks()

    expect(listenMock).toHaveBeenCalledWith('pm-navigate', expect.any(Function))
    const handler = listen.current()
    expect(handler).not.toBeNull()
    if (!handler) return

    handler({ payload: '/tasks/t1' })
    expect(onNavigate).toHaveBeenCalledWith('/tasks/t1')

    handler({ payload: '' })
    handler({ payload: null })
    handler({ payload: 42 })
    handler({ payload: { path: '/activity' } })
    expect(onNavigate).toHaveBeenCalledTimes(1)

    stop()
    expect(listen.unlisten).toHaveBeenCalledTimes(1)
    handler({ payload: '/activity' })
    expect(onNavigate).toHaveBeenCalledTimes(1)
  })

  it('退订发生在监听注册完成前：注册完成后立即退订', async () => {
    const deferred: { resolve?: (stop: () => void) => void } = {}
    listenMock.mockImplementation(
      () =>
        new Promise<() => void>((resolve) => {
          deferred.resolve = resolve
        }),
    )
    const stop = subscribeNavigateEvents(vi.fn())
    stop()

    const lateUnlisten = vi.fn()
    deferred.resolve?.(lateUnlisten)
    await flushMicrotasks()
    expect(lateUnlisten).toHaveBeenCalledTimes(1)
  })

  it('没有 Tauri 事件桥时静默忽略且退订不抛错', async () => {
    listenMock.mockRejectedValue(new Error('window.__TAURI_INTERNALS__ is not defined'))
    const stop = subscribeNavigateEvents(vi.fn())
    expect(() => stop()).not.toThrow()
    await flushMicrotasks()
    expect(listenMock).toHaveBeenCalledTimes(1)
  })

  it('重复调用退订函数只退订一次', async () => {
    const { unlisten } = captureListen()
    const stop = subscribeNavigateEvents(vi.fn())
    await flushMicrotasks()
    stop()
    stop()
    expect(unlisten).toHaveBeenCalledTimes(1)
  })
})
