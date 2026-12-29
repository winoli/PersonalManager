import { beforeEach, describe, expect, it, vi } from 'vitest'

const listenMock = vi.hoisted(() => vi.fn())

const clientMocks = vi.hoisted(() => ({
  abortPluginAiStream: vi.fn(),
  applyConfigImport: vi.fn(),
  cancelPluginCapabilityRequest: vi.fn(),
  cancelQueuedRequest: vi.fn(),
  createAiModelRoute: vi.fn(),
  createAiProvider: vi.fn(),
  createExternalCaller: vi.fn(),
  createNotificationChannel: vi.fn(),
  createNotificationRoute: vi.fn(),
  deleteAiModelRoute: vi.fn(),
  deleteAiProvider: vi.fn(),
  deleteCallerScriptPermission: vi.fn(),
  deleteExternalCaller: vi.fn(),
  deleteNotificationChannel: vi.fn(),
  deleteNotificationRoute: vi.fn(),
  deletePluginKv: vi.fn(),
  deleteScriptAiPolicy: vi.fn(),
  deleteTaskSchedule: vi.fn(),
  exportConfig: vi.fn(),
  getActivityPage: vi.fn(),
  getAiModelRoute: vi.fn(),
  getAiProvider: vi.fn(),
  getDashboard: vi.fn(),
  getArchivedRegistrationDetail: vi.fn(),
  getExecutionDetail: vi.fn(),
  getExecutionHistory: vi.fn(),
  getExternalCaller: vi.fn(),
  getGatewayAudit: vi.fn(),
  getGatewaySettings: vi.fn(),
  getGatewayStatus: vi.fn(),
  getGatewayUsageSummary: vi.fn(),
  getNotificationDeliveries: vi.fn(),
  getPluginCapabilityArtifacts: vi.fn(),
  getPluginCapabilityExecution: vi.fn(),
  getPluginCapabilityExecutionResult: vi.fn(),
  getPluginCapabilityRequest: vi.fn(),
  getPluginCapabilityServiceDependency: vi.fn(),
  getPluginCapabilityServiceStatus: vi.fn(),
  getPluginCapabilityTaskStatus: vi.fn(),
  getPluginKv: vi.fn(),
  getQuietHours: vi.fn(),
  getRequestDetail: vi.fn(),
  getRunLogPage: vi.fn(),
  getScriptAiPolicy: vi.fn(),
  getServiceDetail: vi.fn(),
  getServiceLogPage: vi.fn(),
  getServiceSessionDetail: vi.fn(),
  getServiceSessionHistory: vi.fn(),
  getTaskDetail: vi.fn(),
  getTaskRequestHistory: vi.fn(),
  getTaskSchedule: vi.fn(),
  listAiModelRoutes: vi.fn(),
  listAiProviders: vi.fn(),
  listCallerScriptPermissions: vi.fn(),
  listExternalCallers: vi.fn(),
  listNotificationChannels: vi.fn(),
  listNotificationRoutes: vi.fn(),
  listPluginCapabilityTargets: vi.fn(),
  listPluginKvKeys: vi.fn(),
  openPluginExternalUrl: vi.fn(),
  pluginAiChat: vi.fn(),
  pluginAiChatStream: vi.fn(),
  pluginAiModels: vi.fn(),
  precheckRegistration: vi.fn(),
  previewConfigImport: vi.fn(),
  previewTaskSchedule: vi.fn(),
  registerPackage: vi.fn(),
  restartPluginCapabilityService: vi.fn(),
  restartService: vi.fn(),
  revokeExternalCallerToken: vi.fn(),
  rotateExternalCallerToken: vi.fn(),
  runTask: vi.fn(),
  saveScriptAiPolicy: vi.fn(),
  saveTaskSchedule: vi.fn(),
  setCallerScriptPermission: vi.fn(),
  setExternalCallerEnabled: vi.fn(),
  resolvePluginMedia: vi.fn(),
  resolvePluginMediaArtifact: vi.fn(),
  revealPluginPath: vi.fn(),
  runPluginCapabilityTask: vi.fn(),
  sendPluginNotification: vi.fn(),
  setPluginKv: vi.fn(),
  setTaskScheduleEnabled: vi.fn(),
  startPluginCapabilityService: vi.fn(),
  startService: vi.fn(),
  stopExecution: vi.fn(),
  stopPluginCapabilityExecution: vi.fn(),
  stopPluginCapabilityService: vi.fn(),
  stopService: vi.fn(),
  stopTaskExecutions: vi.fn(),
  tailRunLog: vi.fn(),
  tailServiceLog: vi.fn(),
  testAiProvider: vi.fn(),
  testNotificationChannel: vi.fn(),
  updateAiModelRoute: vi.fn(),
  updateAiProvider: vi.fn(),
  updateExternalCaller: vi.fn(),
  updateGatewaySettings: vi.fn(),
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

    const archivedDetail = {
      revision: 3,
      registrationId: 't1',
      name: '订单同步',
      kind: 'task' as const,
      manifestId: 'demo.orders',
      version: '1.0.0',
      path: 'C:\\Scripts\\orders',
      removedAt: '2026-12-26T01:02:03.000Z',
      icon: null,
      description: null,
      createdAt: '2026-12-01T00:00:00.000Z',
      updatedAt: '2026-12-20T00:00:00.000Z',
      activities: [],
      nextCursor: null,
    }
    clientMocks.getArchivedRegistrationDetail.mockResolvedValue(archivedDetail)
    await expect(port.getArchivedRegistrationDetail('t1')).resolves.toBe(archivedDetail)
    expect(clientMocks.getArchivedRegistrationDetail).toHaveBeenLastCalledWith('t1', null, null)
    await port.getArchivedRegistrationDetail('t1', 20, 50)
    expect(clientMocks.getArchivedRegistrationDetail).toHaveBeenLastCalledWith('t1', 20, 50)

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

  it('AI 网关方法调用对应 client 函数并透传参数', async () => {
    const port = createPagesClientPort()
    const settings = { enabled: true, autoStart: true, port: 18080, listenHost: '127.0.0.1' }
    const status = {
      settings,
      listenAddress: '127.0.0.1:18080',
      activeRunTokens: 2,
      circuitBroken: false,
      circuitPrincipals: [],
    }
    const providerView = {
      id: 'prov-1',
      name: 'Main',
      baseUrl: 'https://api.example.test/v1',
      timeoutSeconds: 60,
      enabled: true,
      models: ['gpt-4o-mini'],
      hasApiKey: true,
      credentialsRedacted: true,
      createdAt: '2026-12-26T01:02:03.000Z',
      updatedAt: '2026-12-26T01:02:03.000Z',
    }
    const providerInput = {
      name: 'Main',
      baseUrl: 'https://api.example.test/v1',
      apiKey: 'sk-secret',
      timeoutSeconds: 60,
      enabled: true,
      models: ['gpt-4o-mini'],
    }
    const providerTest = { ok: true, statusCode: 200, latencyMs: 12, errorSummary: null }
    const routeView = {
      id: 'route-1',
      alias: 'fast',
      enabled: true,
      targets: [{ providerId: 'prov-1', model: 'gpt-4o-mini' }],
      createdAt: '2026-12-26T01:02:03.000Z',
      updatedAt: '2026-12-26T01:02:03.000Z',
    }
    const routeInput = {
      alias: 'fast',
      enabled: true,
      targets: [{ providerId: 'prov-1', model: 'gpt-4o-mini' }],
    }
    const policy = {
      registrationId: 't1',
      enabled: true,
      defaultModel: 'fast',
      allowedModels: ['fast'],
      maxConcurrentStreams: 4,
      rpmLimit: 60,
      dailyRequestLimit: 100,
      dailyTokenLimit: 50000,
      maxTokensPerRequest: 2048,
    }
    const callerView = {
      id: 'caller-1',
      name: 'QQ Bot',
      enabled: true,
      controlRpmLimit: 60,
      tokenPrefix: 'pmx_abcdefgh',
      hasToken: true,
      defaultModel: 'fast',
      allowedModels: ['fast'],
      maxConcurrentStreams: 4,
      rpmLimit: 60,
      dailyRequestLimit: 100,
      dailyTokenLimit: 50000,
      maxTokensPerRequest: 2048,
      lastActiveAt: null,
      credentialsRedacted: true,
      createdAt: '2026-12-26T01:02:03.000Z',
      updatedAt: '2026-12-26T01:02:03.000Z',
    }
    const callerInput = {
      name: 'QQ Bot',
      enabled: true,
      controlRpmLimit: 60,
      defaultModel: 'fast',
      allowedModels: ['fast'],
      maxConcurrentStreams: 4,
      rpmLimit: 60,
      dailyRequestLimit: 100,
      dailyTokenLimit: 50000,
      maxTokensPerRequest: 2048,
    }
    const createdCaller = { caller: callerView, token: 'pmx_plaintext_once' }
    const permission = {
      principalType: 'external_caller' as const,
      principalId: 'caller-1',
      registrationId: 't1',
      read: true,
      trigger: true,
      stop: false,
      updatedAt: '2026-12-26T01:02:03.000Z',
    }
    const permissionInput = {
      principalType: 'external_caller' as const,
      principalId: 'caller-1',
      registrationId: 't1',
      read: true,
      trigger: true,
      stop: false,
    }
    const audit = {
      id: 1,
      createdAt: '2026-12-26T01:02:03.000Z',
      principalType: 'external_caller' as const,
      principalId: 'caller-1',
      entryType: 'ai_proxy' as const,
      action: 'chat.completions',
      targetModel: 'fast',
      targetRegistrationId: null,
      upstreamProvider: 'Main',
      upstreamModel: 'gpt-4o-mini',
      durationMs: 42,
      inputTokens: 120,
      outputTokens: 45,
      statusCode: 200,
      errorCode: null,
    }
    clientMocks.getGatewaySettings.mockResolvedValue(settings)
    clientMocks.updateGatewaySettings.mockResolvedValue(settings)
    clientMocks.getGatewayStatus.mockResolvedValue(status)
    clientMocks.listAiProviders.mockResolvedValue([providerView])
    clientMocks.getAiProvider.mockResolvedValue(providerView)
    clientMocks.createAiProvider.mockResolvedValue(providerView)
    clientMocks.updateAiProvider.mockResolvedValue(providerView)
    clientMocks.deleteAiProvider.mockResolvedValue(undefined)
    clientMocks.testAiProvider.mockResolvedValue(providerTest)
    clientMocks.listAiModelRoutes.mockResolvedValue([routeView])
    clientMocks.getAiModelRoute.mockResolvedValue(routeView)
    clientMocks.createAiModelRoute.mockResolvedValue(routeView)
    clientMocks.updateAiModelRoute.mockResolvedValue(routeView)
    clientMocks.deleteAiModelRoute.mockResolvedValue(undefined)
    clientMocks.getScriptAiPolicy.mockResolvedValue(policy)
    clientMocks.saveScriptAiPolicy.mockResolvedValue(policy)
    clientMocks.deleteScriptAiPolicy.mockResolvedValue(undefined)
    clientMocks.listExternalCallers.mockResolvedValue([callerView])
    clientMocks.getExternalCaller.mockResolvedValue(callerView)
    clientMocks.createExternalCaller.mockResolvedValue(createdCaller)
    clientMocks.updateExternalCaller.mockResolvedValue(callerView)
    clientMocks.deleteExternalCaller.mockResolvedValue(undefined)
    clientMocks.setExternalCallerEnabled.mockResolvedValue(callerView)
    clientMocks.rotateExternalCallerToken.mockResolvedValue(createdCaller)
    clientMocks.revokeExternalCallerToken.mockResolvedValue(callerView)
    clientMocks.listCallerScriptPermissions.mockResolvedValue([permission])
    clientMocks.setCallerScriptPermission.mockResolvedValue(permission)
    clientMocks.deleteCallerScriptPermission.mockResolvedValue(undefined)
    clientMocks.getGatewayAudit.mockResolvedValue([audit])

    await expect(port.getGatewaySettings()).resolves.toEqual(settings)
    expect(clientMocks.getGatewaySettings).toHaveBeenCalledWith()
    await expect(port.updateGatewaySettings(settings)).resolves.toEqual(settings)
    expect(clientMocks.updateGatewaySettings).toHaveBeenCalledWith(settings)
    await expect(port.getGatewayStatus()).resolves.toEqual(status)
    expect(clientMocks.getGatewayStatus).toHaveBeenCalledWith()

    await expect(port.listAiProviders()).resolves.toEqual([providerView])
    expect(clientMocks.listAiProviders).toHaveBeenCalledWith()
    await expect(port.getAiProvider('prov-1')).resolves.toEqual(providerView)
    expect(clientMocks.getAiProvider).toHaveBeenCalledWith('prov-1')
    await expect(port.createAiProvider(providerInput)).resolves.toEqual(providerView)
    expect(clientMocks.createAiProvider).toHaveBeenCalledWith(providerInput)
    await expect(port.updateAiProvider('prov-1', providerInput)).resolves.toEqual(providerView)
    expect(clientMocks.updateAiProvider).toHaveBeenCalledWith('prov-1', providerInput)
    await expect(port.deleteAiProvider('prov-1')).resolves.toBeUndefined()
    expect(clientMocks.deleteAiProvider).toHaveBeenCalledWith('prov-1')
    await expect(port.testAiProvider('prov-1')).resolves.toEqual(providerTest)
    expect(clientMocks.testAiProvider).toHaveBeenCalledWith('prov-1')

    await expect(port.listAiModelRoutes()).resolves.toEqual([routeView])
    expect(clientMocks.listAiModelRoutes).toHaveBeenCalledWith()
    await expect(port.getAiModelRoute('route-1')).resolves.toEqual(routeView)
    expect(clientMocks.getAiModelRoute).toHaveBeenCalledWith('route-1')
    await expect(port.createAiModelRoute(routeInput)).resolves.toEqual(routeView)
    expect(clientMocks.createAiModelRoute).toHaveBeenCalledWith(routeInput)
    await expect(port.updateAiModelRoute('route-1', routeInput)).resolves.toEqual(routeView)
    expect(clientMocks.updateAiModelRoute).toHaveBeenCalledWith('route-1', routeInput)
    await expect(port.deleteAiModelRoute('route-1')).resolves.toBeUndefined()
    expect(clientMocks.deleteAiModelRoute).toHaveBeenCalledWith('route-1')

    await expect(port.getScriptAiPolicy('t1')).resolves.toEqual(policy)
    expect(clientMocks.getScriptAiPolicy).toHaveBeenCalledWith('t1')
    await expect(port.saveScriptAiPolicy(policy)).resolves.toEqual(policy)
    expect(clientMocks.saveScriptAiPolicy).toHaveBeenCalledWith(policy)
    await expect(port.deleteScriptAiPolicy('t1')).resolves.toBeUndefined()
    expect(clientMocks.deleteScriptAiPolicy).toHaveBeenCalledWith('t1')

    await expect(port.listExternalCallers()).resolves.toEqual([callerView])
    expect(clientMocks.listExternalCallers).toHaveBeenCalledWith()
    await expect(port.getExternalCaller('caller-1')).resolves.toEqual(callerView)
    expect(clientMocks.getExternalCaller).toHaveBeenCalledWith('caller-1')
    await expect(port.createExternalCaller(callerInput)).resolves.toEqual(createdCaller)
    expect(clientMocks.createExternalCaller).toHaveBeenCalledWith(callerInput)
    await expect(port.updateExternalCaller('caller-1', callerInput)).resolves.toEqual(callerView)
    expect(clientMocks.updateExternalCaller).toHaveBeenCalledWith('caller-1', callerInput)
    await expect(port.deleteExternalCaller('caller-1')).resolves.toBeUndefined()
    expect(clientMocks.deleteExternalCaller).toHaveBeenCalledWith('caller-1')
    await expect(port.setExternalCallerEnabled('caller-1', false)).resolves.toEqual(callerView)
    expect(clientMocks.setExternalCallerEnabled).toHaveBeenCalledWith('caller-1', false)
    await expect(port.rotateExternalCallerToken('caller-1')).resolves.toEqual(createdCaller)
    expect(clientMocks.rotateExternalCallerToken).toHaveBeenCalledWith('caller-1')
    await expect(port.revokeExternalCallerToken('caller-1')).resolves.toEqual(callerView)
    expect(clientMocks.revokeExternalCallerToken).toHaveBeenCalledWith('caller-1')

    await expect(port.listCallerScriptPermissions('external_caller', 'caller-1')).resolves.toEqual([
      permission,
    ])
    expect(clientMocks.listCallerScriptPermissions).toHaveBeenCalledWith(
      'external_caller',
      'caller-1',
    )
    await expect(port.setCallerScriptPermission(permissionInput)).resolves.toEqual(permission)
    expect(clientMocks.setCallerScriptPermission).toHaveBeenCalledWith(permissionInput)
    await expect(
      port.deleteCallerScriptPermission('external_caller', 'caller-1', 't1'),
    ).resolves.toBeUndefined()
    expect(clientMocks.deleteCallerScriptPermission).toHaveBeenCalledWith(
      'external_caller',
      'caller-1',
      't1',
    )

    await expect(port.getGatewayAudit()).resolves.toEqual([audit])
    expect(clientMocks.getGatewayAudit).toHaveBeenLastCalledWith({})
    const auditQuery = { principalId: 'caller-1', entryType: 'ai_proxy' as const, limit: 20 }
    await expect(port.getGatewayAudit(auditQuery)).resolves.toEqual([audit])
    expect(clientMocks.getGatewayAudit).toHaveBeenLastCalledWith(auditQuery)

    const usageSummary = {
      date: '2026-12-29',
      totalRequests: 3,
      errorRequests: 1,
      totalInputTokens: 10,
      totalOutputTokens: 20,
      principals: [],
    }
    clientMocks.getGatewayUsageSummary.mockResolvedValue(usageSummary)
    await expect(port.getGatewayUsageSummary()).resolves.toEqual(usageSummary)
    expect(clientMocks.getGatewayUsageSummary).toHaveBeenCalledWith()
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

  it('插件媒体解析方法调用对应 client 函数并透传 registrationId / 路径 / 产物 ID', async () => {
    const port = createPagesClientPort()
    const media = { url: 'http://pm-media.localhost/token/a.png', mimeType: 'image/png', sizeBytes: 8 }
    clientMocks.resolvePluginMedia.mockResolvedValue(media)
    clientMocks.resolvePluginMediaArtifact.mockResolvedValue(media)

    await expect(port.resolvePluginMedia!('reg-1', 'D:\\Outputs\\a.png')).resolves.toBe(media)
    expect(clientMocks.resolvePluginMedia).toHaveBeenCalledWith('reg-1', 'D:\\Outputs\\a.png')

    await expect(port.resolvePluginMediaArtifact!('reg-1', 'exec-1', 'artifact-1')).resolves.toBe(media)
    expect(clientMocks.resolvePluginMediaArtifact).toHaveBeenCalledWith('reg-1', 'exec-1', 'artifact-1')
  })

  it('window.pm 的 storage / notify / host 方法调用对应 client 函数并原样透传', async () => {
    const port = createPagesClientPort()
    clientMocks.getPluginKv.mockResolvedValue({ q: '灯塔' })
    clientMocks.setPluginKv.mockResolvedValue(undefined)
    clientMocks.deletePluginKv.mockResolvedValue(undefined)
    clientMocks.listPluginKvKeys.mockResolvedValue(['lastQuery', 'count'])
    clientMocks.sendPluginNotification.mockResolvedValue(undefined)
    clientMocks.openPluginExternalUrl.mockResolvedValue(undefined)
    clientMocks.revealPluginPath.mockResolvedValue(undefined)

    await expect(port.getPluginKv!('reg-1', 'lastQuery')).resolves.toEqual({ q: '灯塔' })
    expect(clientMocks.getPluginKv).toHaveBeenCalledWith('reg-1', 'lastQuery')

    await expect(port.setPluginKv!('reg-1', 'lastQuery', { q: '灯塔' })).resolves.toBeUndefined()
    expect(clientMocks.setPluginKv).toHaveBeenCalledWith('reg-1', 'lastQuery', { q: '灯塔' })

    await expect(port.deletePluginKv!('reg-1', 'lastQuery')).resolves.toBeUndefined()
    expect(clientMocks.deletePluginKv).toHaveBeenCalledWith('reg-1', 'lastQuery')

    await expect(port.listPluginKvKeys!('reg-1')).resolves.toEqual(['lastQuery', 'count'])
    expect(clientMocks.listPluginKvKeys).toHaveBeenCalledWith('reg-1')

    const payload = { level: 'warning' as const, title: '备份完成', message: '1250 个文件' }
    await expect(port.sendPluginNotification!('reg-1', payload)).resolves.toBeUndefined()
    expect(clientMocks.sendPluginNotification).toHaveBeenCalledWith('reg-1', payload)

    await expect(port.openPluginExternalUrl!('reg-1', 'https://example.com')).resolves.toBeUndefined()
    expect(clientMocks.openPluginExternalUrl).toHaveBeenCalledWith('reg-1', 'https://example.com')

    await expect(port.revealPluginPath!('reg-1', 'D:\\Outputs\\a.png')).resolves.toBeUndefined()
    expect(clientMocks.revealPluginPath).toHaveBeenCalledWith('reg-1', 'D:\\Outputs\\a.png')
  })

  it('window.pm 的 ai.* 方法调用对应 client 函数并原样透传', async () => {
    const port = createPagesClientPort()
    const models = { defaultModel: 'fast', models: [{ alias: 'fast' }] }
    const chat = { id: 'c1', model: 'fast', content: '你好', finishReason: 'stop' }
    const stream = { chunks: [{ delta: '你' }], response: chat }
    clientMocks.pluginAiModels.mockResolvedValue(models)
    clientMocks.pluginAiChat.mockResolvedValue(chat)
    clientMocks.pluginAiChatStream.mockResolvedValue(stream)
    clientMocks.abortPluginAiStream.mockResolvedValue(undefined)
    const request = { model: 'fast', messages: [{ role: 'user' as const, content: '你好' }] }

    await expect(port.pluginAiModels!('reg-1')).resolves.toEqual(models)
    expect(clientMocks.pluginAiModels).toHaveBeenCalledWith('reg-1')
    await expect(port.pluginAiChat!('reg-1', request)).resolves.toEqual(chat)
    expect(clientMocks.pluginAiChat).toHaveBeenCalledWith('reg-1', request)
    await expect(port.pluginAiChatStream!('reg-1', request)).resolves.toEqual(stream)
    expect(clientMocks.pluginAiChatStream).toHaveBeenCalledWith('reg-1', request)
    await expect(port.abortPluginAiStream!('reg-1', 'pm-ai-1')).resolves.toBeUndefined()
    expect(clientMocks.abortPluginAiStream).toHaveBeenCalledWith('reg-1', 'pm-ai-1')
  })

  it('window.pm 的 capabilities.* 方法调用对应 client 函数并原样透传', async () => {
    const port = createPagesClientPort()
    const target = {
      registrationId: 'task-1',
      manifestId: 'home.test.task',
      name: 'Task',
      kind: 'task',
      status: 'available',
      grants: { read: true, trigger: true, stop: false },
    }
    const receipt = { requestId: 'req-1', outcome: 'started', executionId: 'exec-1' }
    const request = { requestId: 'req-1', registrationId: 'task-1', status: 'started', createdAt: 't', updatedAt: 't' }
    const execution = { executionId: 'exec-1', revision: 1, status: 'running' }
    const resultPage = { executionId: 'exec-1', runId: 'run-1', items: [], nextCursor: null, truncated: false }
    const service = { registrationId: 'svc-1', state: 'ready' }
    const dependency = { manifestId: 'home.test.svc', state: 'unbound', registrationId: null, version: null, sessionId: null, url: null }
    clientMocks.listPluginCapabilityTargets.mockResolvedValue([target])
    clientMocks.getPluginCapabilityTaskStatus.mockResolvedValue(target)
    clientMocks.runPluginCapabilityTask.mockResolvedValue(receipt)
    clientMocks.getPluginCapabilityRequest.mockResolvedValue(request)
    clientMocks.cancelPluginCapabilityRequest.mockResolvedValue(request)
    clientMocks.getPluginCapabilityExecution.mockResolvedValue(execution)
    clientMocks.getPluginCapabilityExecutionResult.mockResolvedValue(resultPage)
    clientMocks.getPluginCapabilityArtifacts.mockResolvedValue(resultPage)
    clientMocks.stopPluginCapabilityExecution.mockResolvedValue(undefined)
    clientMocks.getPluginCapabilityServiceStatus.mockResolvedValue(service)
    clientMocks.getPluginCapabilityServiceDependency.mockResolvedValue(dependency)
    clientMocks.startPluginCapabilityService.mockResolvedValue(undefined)
    clientMocks.restartPluginCapabilityService.mockResolvedValue(undefined)
    clientMocks.stopPluginCapabilityService.mockResolvedValue(undefined)

    await expect(port.listPluginCapabilityTargets!('reg-1')).resolves.toEqual([target])
    expect(clientMocks.listPluginCapabilityTargets).toHaveBeenCalledWith('reg-1')
    await expect(port.getPluginCapabilityTaskStatus!('reg-1', 'task-1')).resolves.toEqual(target)
    expect(clientMocks.getPluginCapabilityTaskStatus).toHaveBeenCalledWith('reg-1', 'task-1')
    await expect(port.runPluginCapabilityTask!('reg-1', 'task-1', { a: 1 }, 'key-1')).resolves.toEqual(receipt)
    expect(clientMocks.runPluginCapabilityTask).toHaveBeenCalledWith('reg-1', 'task-1', { a: 1 }, 'key-1')
    await expect(port.getPluginCapabilityRequest!('reg-1', 'req-1')).resolves.toEqual(request)
    expect(clientMocks.getPluginCapabilityRequest).toHaveBeenCalledWith('reg-1', 'req-1')
    await expect(port.cancelPluginCapabilityRequest!('reg-1', 'req-1')).resolves.toEqual(request)
    expect(clientMocks.cancelPluginCapabilityRequest).toHaveBeenCalledWith('reg-1', 'req-1')
    await expect(port.getPluginCapabilityExecution!('reg-1', 'exec-1')).resolves.toEqual(execution)
    expect(clientMocks.getPluginCapabilityExecution).toHaveBeenCalledWith('reg-1', 'exec-1')
    await expect(port.getPluginCapabilityExecutionResult!('reg-1', 'exec-1', 'cur')).resolves.toEqual(resultPage)
    expect(clientMocks.getPluginCapabilityExecutionResult).toHaveBeenCalledWith('reg-1', 'exec-1', 'cur')
    await expect(port.getPluginCapabilityArtifacts!('reg-1', 'exec-1')).resolves.toEqual(resultPage)
    expect(clientMocks.getPluginCapabilityArtifacts).toHaveBeenCalledWith('reg-1', 'exec-1', undefined)
    await expect(port.stopPluginCapabilityExecution!('reg-1', 'exec-1')).resolves.toBeUndefined()
    expect(clientMocks.stopPluginCapabilityExecution).toHaveBeenCalledWith('reg-1', 'exec-1')
    await expect(port.getPluginCapabilityServiceStatus!('reg-1', 'svc-1')).resolves.toEqual(service)
    expect(clientMocks.getPluginCapabilityServiceStatus).toHaveBeenCalledWith('reg-1', 'svc-1')
    await expect(port.getPluginCapabilityServiceDependency!('reg-1', 'home.test.svc')).resolves.toEqual(dependency)
    expect(clientMocks.getPluginCapabilityServiceDependency).toHaveBeenCalledWith('reg-1', 'home.test.svc')
    await expect(port.startPluginCapabilityService!('reg-1', 'svc-1')).resolves.toBeUndefined()
    expect(clientMocks.startPluginCapabilityService).toHaveBeenCalledWith('reg-1', 'svc-1')
    await expect(port.restartPluginCapabilityService!('reg-1', 'svc-1')).resolves.toBeUndefined()
    expect(clientMocks.restartPluginCapabilityService).toHaveBeenCalledWith('reg-1', 'svc-1')
    await expect(port.stopPluginCapabilityService!('reg-1', 'svc-1')).resolves.toBeUndefined()
    expect(clientMocks.stopPluginCapabilityService).toHaveBeenCalledWith('reg-1', 'svc-1')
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
