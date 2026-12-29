import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { Mock } from 'vitest'
import { invoke } from '@tauri-apps/api/core'

import {
  IpcErrorException,
  abortPluginAiStream,
  applyConfigImport,
  archiveRegistration,
  bindPluginService,
  cancelPluginAction,
  cancelPluginCapabilityRequest,
  cancelQueuedRequest,
  clearPluginKv,
  controlPluginService,
  createAiModelRoute,
  createAiProvider,
  createExternalCaller,
  createNotificationChannel,
  createNotificationRoute,
  deleteAiModelRoute,
  deleteAiProvider,
  deleteCallerScriptPermission,
  deleteExternalCaller,
  deleteNotificationChannel,
  deleteNotificationRoute,
  deletePluginKv,
  deleteScriptAiPolicy,
  deleteTaskSchedule,
  exportConfig,
  getActivityPage,
  getAiModelRoute,
  getArchivedRegistrationDetail,
  getAiProvider,
  getAppearanceSettings,
  getDashboard,
  getExecutionDetail,
  getExecutionHistory,
  getExternalCaller,
  getGatewayAudit,
  getGatewaySettings,
  getGatewayStatus,
  getGatewayUsageSummary,
  getNotificationDeliveries,
  getNotificationPage,
  getPluginCapabilityArtifacts,
  getPluginCapabilityExecution,
  getPluginCapabilityExecutionResult,
  getPluginCapabilityRequest,
  getPluginCapabilityServiceDependency,
  getPluginCapabilityServiceStatus,
  getPluginCapabilityTaskStatus,
  getPluginContributions,
  getPluginKv,
  getPluginKvUsage,
  getPluginPackageDetail,
  getPluginThemeCatalog,
  getQuietHours,
  getRequestDetail,
  getRunLogPage,
  getScriptAiPolicy,
  getServiceDetail,
  getServiceLogPage,
  getServiceSessionDetail,
  getServiceSessionHistory,
  getShellNavigation,
  getTaskDetail,
  getTaskRequestHistory,
  getTaskSchedule,
  listAiModelRoutes,
  listAiProviders,
  listCallerScriptPermissions,
  listExternalCallers,
  listNotificationChannels,
  listNotificationRoutes,
  listPluginActionRuns,
  listPluginCapabilityTargets,
  listPluginKvKeys,
  listPluginServiceDependencies,
  markNotificationIdsRead,
  markNotificationsRead,
  openPluginExternalUrl,
  parseIpcError,
  pluginAiChat,
  pluginAiChatStream,
  pluginAiModels,
  precheckRegistration,
  previewConfigImport,
  previewTaskSchedule,
  registerPackage,
  reloadPlugin,
  restartPluginCapabilityService,
  restartService,
  revealPluginPath,
  revokeExternalCallerToken,
  rotateExternalCallerToken,
  runPluginCapabilityTask,
  runTask,
  saveScriptAiPolicy,
  saveTaskSchedule,
  searchShell,
  sendPluginNotification,
  setCallerScriptPermission,
  setExternalCallerEnabled,
  setPluginActionConcurrency,
  setPluginAuthorizedTargets,
  setPluginDevUiUrl,
  setPluginKv,
  setPluginMediaRoots,
  setPluginPermissions,
  setPluginSlotEnabled,
  setPluginWidgetOrder,
  setTaskScheduleEnabled,
  startGateway,
  startPluginAction,
  startPluginCapabilityService,
  startService,
  stopExecution,
  stopGateway,
  stopPluginCapabilityExecution,
  stopPluginCapabilityService,
  stopService,
  stopTaskExecutions,
  tailRunLog,
  tailServiceLog,
  testAiProvider,
  testNotificationChannel,
  updateAiModelRoute,
  updateAiProvider,
  updateAppearanceSettings,
  updateExternalCaller,
  updateGatewaySettings,
  updateNotificationChannel,
  updateNotificationRoute,
  updateQuietHours,
  updateServicePolicy,
  updateTaskPolicy,
  unbindPluginService,
} from './client'
import type { PluginReloadRequest, StartPluginActionRequest } from './client'

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))

const invokeMock = invoke as unknown as Mock

describe('typed Tauri client', () => {
  beforeEach(() => {
    invokeMock.mockReset()
  })

  it('binds read commands and forwards their payloads unchanged', async () => {
    invokeMock.mockResolvedValue({ revision: 7, items: [] })

    const nav = await getShellNavigation()
    expect(nav).toEqual({ revision: 7, items: [] })
    expect(invokeMock).toHaveBeenLastCalledWith('get_shell_navigation', undefined)

    await getDashboard()
    expect(invokeMock).toHaveBeenLastCalledWith('get_dashboard', undefined)

    await getActivityPage()
    expect(invokeMock).toHaveBeenLastCalledWith('get_activity_page', { query: {} })

    await getActivityPage({ category: 'task', severity: 'error', beforeId: 10, limit: 20, includeRemoved: true })
    expect(invokeMock).toHaveBeenLastCalledWith('get_activity_page', {
      query: { category: 'task', severity: 'error', beforeId: 10, limit: 20, includeRemoved: true },
    })

    await getArchivedRegistrationDetail('reg-archived')
    expect(invokeMock).toHaveBeenLastCalledWith('get_archived_registration_detail', {
      registrationId: 'reg-archived',
      activityCursor: null,
      activityLimit: null,
    })
    await getArchivedRegistrationDetail('reg-archived', 42, 20)
    expect(invokeMock).toHaveBeenLastCalledWith('get_archived_registration_detail', {
      registrationId: 'reg-archived',
      activityCursor: 42,
      activityLimit: 20,
    })

    await getTaskDetail('reg-task')
    expect(invokeMock).toHaveBeenLastCalledWith('get_task_detail', { registrationId: 'reg-task' })

    await getServiceDetail('reg-service')
    expect(invokeMock).toHaveBeenLastCalledWith('get_service_detail', { registrationId: 'reg-service' })

    await getExecutionDetail('exec-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_execution_detail', { executionId: 'exec-1' })

    await getAppearanceSettings()
    expect(invokeMock).toHaveBeenLastCalledWith('get_appearance_settings', undefined)
  })

  it('binds appearance, notification, registration and task/service commands', async () => {
    invokeMock.mockResolvedValue(undefined)

    await updateAppearanceSettings({ theme: 'cyberpunk-2077', density: 'compact' })
    expect(invokeMock).toHaveBeenLastCalledWith('update_appearance_settings', {
      request: { theme: 'cyberpunk-2077', density: 'compact' },
    })

    await markNotificationsRead(42)
    expect(invokeMock).toHaveBeenLastCalledWith('mark_notifications_read', { throughActivityId: 42 })
    await markNotificationsRead()
    expect(invokeMock).toHaveBeenLastCalledWith('mark_notifications_read', { throughActivityId: null })

    await precheckRegistration('G:\\Scripts\\demo')
    expect(invokeMock).toHaveBeenLastCalledWith('precheck_registration', { directory: 'G:\\Scripts\\demo' })

    const registerRequest = {
      directory: 'G:\\Scripts\\demo',
      displayName: 'Demo',
      trustConfirmed: true,
      taskPolicy: { overlapPolicy: 'queue_one' as const, maxRetries: 2 },
    }
    await registerPackage(registerRequest)
    expect(invokeMock).toHaveBeenLastCalledWith('register_package', { request: registerRequest })

    await runTask('reg-task', { target: 'alpha' }, 'key-1')
    expect(invokeMock).toHaveBeenLastCalledWith('run_task', {
      registrationId: 'reg-task',
      inputs: { target: 'alpha' },
      idempotencyKey: 'key-1',
    })
    await runTask('reg-task')
    expect(invokeMock).toHaveBeenLastCalledWith('run_task', {
      registrationId: 'reg-task',
      inputs: null,
      idempotencyKey: null,
    })

    await stopExecution('exec-1')
    expect(invokeMock).toHaveBeenLastCalledWith('stop_execution', { executionId: 'exec-1' })

    await stopTaskExecutions('reg-task')
    expect(invokeMock).toHaveBeenLastCalledWith('stop_task_executions', { registrationId: 'reg-task' })

    await cancelQueuedRequest('req-1')
    expect(invokeMock).toHaveBeenLastCalledWith('cancel_queued_request', { requestId: 'req-1' })

    await startService('reg-service')
    expect(invokeMock).toHaveBeenLastCalledWith('start_service', { registrationId: 'reg-service' })

    await stopService('reg-service')
    expect(invokeMock).toHaveBeenLastCalledWith('stop_service', { registrationId: 'reg-service' })

    await restartService('reg-service')
    expect(invokeMock).toHaveBeenLastCalledWith('restart_service', { registrationId: 'reg-service' })

    expect(invokeMock).toHaveBeenCalledTimes(13)
  })

  it('binds shell search and notification commands with typed payloads', async () => {
    invokeMock.mockResolvedValue(undefined)

    await searchShell('backup')
    expect(invokeMock).toHaveBeenLastCalledWith('search_shell', { query: 'backup', limit: null })
    await searchShell('backup', 10)
    expect(invokeMock).toHaveBeenLastCalledWith('search_shell', { query: 'backup', limit: 10 })

    await getNotificationPage()
    expect(invokeMock).toHaveBeenLastCalledWith('get_notifications', { query: {} })
    await getNotificationPage({ beforeId: 12, limit: 5 })
    expect(invokeMock).toHaveBeenLastCalledWith('get_notifications', {
      query: { beforeId: 12, limit: 5 },
    })

    await markNotificationIdsRead([3, 5])
    expect(invokeMock).toHaveBeenLastCalledWith('mark_notification_ids_read', { ids: [3, 5] })

    expect(invokeMock).toHaveBeenCalledTimes(5)
  })

  it('binds config export, preview and apply commands', async () => {
    invokeMock.mockResolvedValue(undefined)

    await exportConfig()
    expect(invokeMock).toHaveBeenLastCalledWith('export_config', undefined)

    await previewConfigImport('{"formatVersion":3}')
    expect(invokeMock).toHaveBeenLastCalledWith('preview_config_import', {
      content: '{"formatVersion":3}',
    })

    const request = {
      content: '{"formatVersion":3}',
      previewToken: 'token-1',
      applySettings: true,
      decisions: [
        {
          index: 0,
          action: 'add' as const,
          directory: null,
          trustConfirmed: true,
          autoStartConfirmed: false,
        },
      ],
    }
    await applyConfigImport(request)
    expect(invokeMock).toHaveBeenLastCalledWith('apply_config_import', { request })

    expect(invokeMock).toHaveBeenCalledTimes(3)
  })

  it('binds notification channel, route, delivery and quiet-hours commands', async () => {
    invokeMock.mockResolvedValue(undefined)

    await listNotificationChannels()
    expect(invokeMock).toHaveBeenLastCalledWith('list_notification_channels', undefined)

    const channelInput = {
      name: 'Ops webhook',
      type: 'webhook' as const,
      params: { url: 'https://hooks.example.test/ops' },
      credentials: { token: 'secret-token' },
      timeoutSeconds: 10,
      rateLimitPerMinute: 20,
      followQuietHours: true,
    }
    await createNotificationChannel(channelInput)
    expect(invokeMock).toHaveBeenLastCalledWith('create_notification_channel', {
      input: channelInput,
    })
    await updateNotificationChannel('ch-1', channelInput)
    expect(invokeMock).toHaveBeenLastCalledWith('update_notification_channel', {
      channelId: 'ch-1',
      input: channelInput,
    })
    await deleteNotificationChannel('ch-1')
    expect(invokeMock).toHaveBeenLastCalledWith('delete_notification_channel', {
      channelId: 'ch-1',
    })
    await testNotificationChannel('ch-1')
    expect(invokeMock).toHaveBeenLastCalledWith('test_notification_channel', {
      channelId: 'ch-1',
    })

    await listNotificationRoutes()
    expect(invokeMock).toHaveBeenLastCalledWith('list_notification_routes', undefined)
    const routeInput = {
      name: 'Warnings to Ops',
      enabled: true,
      sortOrder: 10,
      sourceScope: 'tasks' as const,
      sourceRegistrationIds: [],
      minLevel: 'warning' as const,
      targetChannelIds: ['ch-1'],
    }
    await createNotificationRoute(routeInput)
    expect(invokeMock).toHaveBeenLastCalledWith('create_notification_route', {
      input: routeInput,
    })
    await updateNotificationRoute('route-1', routeInput)
    expect(invokeMock).toHaveBeenLastCalledWith('update_notification_route', {
      routeId: 'route-1',
      input: routeInput,
    })
    await deleteNotificationRoute('route-1')
    expect(invokeMock).toHaveBeenLastCalledWith('delete_notification_route', {
      routeId: 'route-1',
    })

    await getNotificationDeliveries()
    expect(invokeMock).toHaveBeenLastCalledWith('get_notification_deliveries', { query: {} })
    await getNotificationDeliveries({ channelId: 'ch-1', status: 'failed', limit: 20 })
    expect(invokeMock).toHaveBeenLastCalledWith('get_notification_deliveries', {
      query: { channelId: 'ch-1', status: 'failed', limit: 20 },
    })

    await getQuietHours()
    expect(invokeMock).toHaveBeenLastCalledWith('get_quiet_hours', undefined)
    await updateQuietHours({ enabled: true, start: '22:00', end: '07:00', allowError: true })
    expect(invokeMock).toHaveBeenLastCalledWith('update_quiet_hours', {
      quietHours: { enabled: true, start: '22:00', end: '07:00', allowError: true },
    })
  })

  it('binds AI gateway provider, route, policy, caller, permission and audit commands', async () => {
    invokeMock.mockResolvedValue(undefined)

    await getGatewaySettings()
    expect(invokeMock).toHaveBeenLastCalledWith('get_gateway_settings', undefined)
    const settings = { enabled: true, autoStart: true, port: 18080, listenHost: '127.0.0.1' }
    await updateGatewaySettings(settings)
    expect(invokeMock).toHaveBeenLastCalledWith('update_gateway_settings', { settings })
    await getGatewayStatus()
    expect(invokeMock).toHaveBeenLastCalledWith('get_gateway_status', undefined)
    invokeMock.mockResolvedValueOnce({
      date: '2026-01-01',
      totalRequests: 3,
      errorRequests: 1,
      totalInputTokens: 15,
      totalOutputTokens: 20,
      principals: [
        {
          principalId: 'reg-1',
          principalName: 'Daily Backup',
          requests: 2,
          inputTokens: 10,
          outputTokens: 15,
          dailyRequestLimit: 100,
          dailyTokenLimit: null,
        },
      ],
    })
    const usage = await getGatewayUsageSummary()
    expect(invokeMock).toHaveBeenLastCalledWith('get_gateway_usage_summary', undefined)
    expect(usage.principals[0].dailyTokenLimit).toBeNull()
    await startGateway()
    expect(invokeMock).toHaveBeenLastCalledWith('start_gateway', undefined)
    await stopGateway()
    expect(invokeMock).toHaveBeenLastCalledWith('stop_gateway', undefined)

    await listAiProviders()
    expect(invokeMock).toHaveBeenLastCalledWith('list_ai_providers', undefined)
    await getAiProvider('prov-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_ai_provider', { providerId: 'prov-1' })
    const providerInput = {
      name: 'Primary',
      baseUrl: 'https://api.example.test/v1',
      apiKey: 'sk-secret',
      timeoutSeconds: 60,
      enabled: true,
      models: ['gpt-4o-mini'],
    }
    await createAiProvider(providerInput)
    expect(invokeMock).toHaveBeenLastCalledWith('create_ai_provider', { input: providerInput })
    await updateAiProvider('prov-1', providerInput)
    expect(invokeMock).toHaveBeenLastCalledWith('update_ai_provider', {
      providerId: 'prov-1',
      input: providerInput,
    })
    await deleteAiProvider('prov-1')
    expect(invokeMock).toHaveBeenLastCalledWith('delete_ai_provider', { providerId: 'prov-1' })
    await testAiProvider('prov-1')
    expect(invokeMock).toHaveBeenLastCalledWith('test_ai_provider', { providerId: 'prov-1' })

    await listAiModelRoutes()
    expect(invokeMock).toHaveBeenLastCalledWith('list_ai_model_routes', undefined)
    await getAiModelRoute('route-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_ai_model_route', { routeId: 'route-1' })
    const routeInput = {
      alias: 'fast',
      enabled: true,
      targets: [{ providerId: 'prov-1', model: 'gpt-4o-mini' }],
    }
    await createAiModelRoute(routeInput)
    expect(invokeMock).toHaveBeenLastCalledWith('create_ai_model_route', { input: routeInput })
    await updateAiModelRoute('route-1', routeInput)
    expect(invokeMock).toHaveBeenLastCalledWith('update_ai_model_route', {
      routeId: 'route-1',
      input: routeInput,
    })
    await deleteAiModelRoute('route-1')
    expect(invokeMock).toHaveBeenLastCalledWith('delete_ai_model_route', { routeId: 'route-1' })

    await getScriptAiPolicy('reg-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_script_ai_policy', {
      registrationId: 'reg-1',
    })
    const policy = {
      registrationId: 'reg-1',
      enabled: true,
      defaultModel: 'fast',
      allowedModels: ['fast'],
      maxConcurrentStreams: 4,
      rpmLimit: 60,
      dailyRequestLimit: 100,
      dailyTokenLimit: 50000,
      maxTokensPerRequest: 2048,
    }
    await saveScriptAiPolicy(policy)
    expect(invokeMock).toHaveBeenLastCalledWith('save_script_ai_policy', { policy })
    await deleteScriptAiPolicy('reg-1')
    expect(invokeMock).toHaveBeenLastCalledWith('delete_script_ai_policy', {
      registrationId: 'reg-1',
    })

    await listExternalCallers()
    expect(invokeMock).toHaveBeenLastCalledWith('list_external_callers', undefined)
    await getExternalCaller('caller-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_external_caller', { callerId: 'caller-1' })
    const callerInput = {
      name: 'QQ Bot',
      enabled: true,
      controlRpmLimit: 60,
      allowedModels: ['fast'],
      defaultModel: 'fast',
      maxConcurrentStreams: 4,
      rpmLimit: 60,
      dailyRequestLimit: 100,
      dailyTokenLimit: 50000,
      maxTokensPerRequest: 2048,
    }
    await createExternalCaller(callerInput)
    expect(invokeMock).toHaveBeenLastCalledWith('create_external_caller', { input: callerInput })
    await updateExternalCaller('caller-1', callerInput)
    expect(invokeMock).toHaveBeenLastCalledWith('update_external_caller', {
      callerId: 'caller-1',
      input: callerInput,
    })
    await deleteExternalCaller('caller-1')
    expect(invokeMock).toHaveBeenLastCalledWith('delete_external_caller', { callerId: 'caller-1' })
    await setExternalCallerEnabled('caller-1', false)
    expect(invokeMock).toHaveBeenLastCalledWith('set_external_caller_enabled', {
      callerId: 'caller-1',
      enabled: false,
    })
    await rotateExternalCallerToken('caller-1')
    expect(invokeMock).toHaveBeenLastCalledWith('rotate_external_caller_token', {
      callerId: 'caller-1',
    })
    await revokeExternalCallerToken('caller-1')
    expect(invokeMock).toHaveBeenLastCalledWith('revoke_external_caller_token', {
      callerId: 'caller-1',
    })

    await listCallerScriptPermissions('external_caller', 'caller-1')
    expect(invokeMock).toHaveBeenLastCalledWith('list_caller_script_permissions', {
      principalType: 'external_caller',
      principalId: 'caller-1',
    })
    const permission = {
      principalType: 'external_caller' as const,
      principalId: 'caller-1',
      registrationId: 'reg-1',
      read: true,
      trigger: true,
      stop: false,
    }
    await setCallerScriptPermission(permission)
    expect(invokeMock).toHaveBeenLastCalledWith('set_caller_script_permission', {
      input: permission,
    })
    await deleteCallerScriptPermission('external_caller', 'caller-1', 'reg-1')
    expect(invokeMock).toHaveBeenLastCalledWith('delete_caller_script_permission', {
      principalType: 'external_caller',
      principalId: 'caller-1',
      registrationId: 'reg-1',
    })

    await getGatewayAudit()
    expect(invokeMock).toHaveBeenLastCalledWith('get_gateway_audit', { query: {} })
    await getGatewayAudit({ entryType: 'ai_proxy', onlyErrors: true, limit: 20 })
    expect(invokeMock).toHaveBeenLastCalledWith('get_gateway_audit', {
      query: { entryType: 'ai_proxy', onlyErrors: true, limit: 20 },
    })
  })

  it('binds task schedule and task/service policy commands', async () => {
    invokeMock.mockResolvedValue(undefined)
    const spec = { type: 'daily' as const, localTime: '06:30:00', timeZone: 'UTC' }

    await previewTaskSchedule(spec)
    expect(invokeMock).toHaveBeenLastCalledWith('preview_task_schedule', {
      spec,
      count: null,
    })
    await previewTaskSchedule(spec, 5)
    expect(invokeMock).toHaveBeenLastCalledWith('preview_task_schedule', { spec, count: 5 })

    await getTaskSchedule('reg-task')
    expect(invokeMock).toHaveBeenLastCalledWith('get_task_schedule', {
      registrationId: 'reg-task',
    })
    await saveTaskSchedule('reg-task', spec, true)
    expect(invokeMock).toHaveBeenLastCalledWith('save_task_schedule', {
      registrationId: 'reg-task',
      spec,
      enabled: true,
      scheduledInputs: null,
    })
    await saveTaskSchedule('reg-task', spec, false, { query: 'backup' })
    expect(invokeMock).toHaveBeenLastCalledWith('save_task_schedule', {
      registrationId: 'reg-task',
      spec,
      enabled: false,
      scheduledInputs: { query: 'backup' },
    })
    await saveTaskSchedule('reg-task', spec)
    expect(invokeMock).toHaveBeenLastCalledWith('save_task_schedule', {
      registrationId: 'reg-task',
      spec,
      enabled: null,
      scheduledInputs: null,
    })
    await setTaskScheduleEnabled('reg-task', false)
    expect(invokeMock).toHaveBeenLastCalledWith('set_task_schedule_enabled', {
      registrationId: 'reg-task',
      enabled: false,
    })
    await deleteTaskSchedule('reg-task')
    expect(invokeMock).toHaveBeenLastCalledWith('delete_task_schedule', {
      registrationId: 'reg-task',
    })

    const taskPolicy = {
      timeoutSeconds: null,
      maxRetries: 2,
      retryIntervalSeconds: 5,
      stopGraceSeconds: 10,
      overlapPolicy: 'skip' as const,
      maxParallelExecutions: 4,
    }
    await updateTaskPolicy('reg-task', taskPolicy)
    expect(invokeMock).toHaveBeenLastCalledWith('update_task_policy', {
      registrationId: 'reg-task',
      policy: taskPolicy,
    })
    const servicePolicy = {
      autoStart: true,
      readyTimeoutSeconds: 60,
      maxRestarts: 2,
      restartBackoffSeconds: [5],
      autoRestartEnabled: true,
      stableResetSeconds: 300,
      stopGraceSeconds: 10,
    }
    await updateServicePolicy('reg-service', servicePolicy)
    expect(invokeMock).toHaveBeenLastCalledWith('update_service_policy', {
      registrationId: 'reg-service',
      policy: servicePolicy,
    })

    expect(invokeMock).toHaveBeenCalledTimes(10)
  })

  it('binds history and managed log commands with typed payloads', async () => {
    invokeMock.mockResolvedValue(undefined)

    await getTaskRequestHistory('reg-task')
    expect(invokeMock).toHaveBeenLastCalledWith('get_task_request_history', {
      registrationId: 'reg-task',
      query: {},
    })
    await getTaskRequestHistory('reg-task', { status: 'started', beforeId: 7, limit: 20 })
    expect(invokeMock).toHaveBeenLastCalledWith('get_task_request_history', {
      registrationId: 'reg-task',
      query: { status: 'started', beforeId: 7, limit: 20 },
    })

    await getRequestDetail('req-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_request_detail', { requestId: 'req-1' })

    await getExecutionHistory('reg-task', { state: 'failed', limit: 10 })
    expect(invokeMock).toHaveBeenLastCalledWith('get_execution_history', {
      registrationId: 'reg-task',
      query: { state: 'failed', limit: 10 },
    })

    await getServiceSessionHistory('reg-service', { state: 'ready', beforeId: 3 })
    expect(invokeMock).toHaveBeenLastCalledWith('get_service_session_history', {
      registrationId: 'reg-service',
      query: { state: 'ready', beforeId: 3 },
    })

    await getServiceSessionDetail('session-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_service_session_detail', {
      sessionId: 'session-1',
    })

    await getRunLogPage('run-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_run_log_page', {
      runId: 'run-1',
      query: {},
    })
    await getRunLogPage('run-1', { stream: 'stderr', beforeOffset: 1024, limit: 200 })
    expect(invokeMock).toHaveBeenLastCalledWith('get_run_log_page', {
      runId: 'run-1',
      query: { stream: 'stderr', beforeOffset: 1024, limit: 200 },
    })

    await tailRunLog('run-1', { stream: 'stdout', afterOffset: 512, limit: 50 })
    expect(invokeMock).toHaveBeenLastCalledWith('tail_run_log', {
      runId: 'run-1',
      query: { stream: 'stdout', afterOffset: 512, limit: 50 },
    })
    await tailRunLog('run-1')
    expect(invokeMock).toHaveBeenLastCalledWith('tail_run_log', { runId: 'run-1', query: {} })

    await getServiceLogPage('session-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_service_log_page', {
      sessionId: 'session-1',
      query: {},
    })
    await getServiceLogPage('session-1', { limit: 100 })
    expect(invokeMock).toHaveBeenLastCalledWith('get_service_log_page', {
      sessionId: 'session-1',
      query: { limit: 100 },
    })

    await tailServiceLog('session-1')
    expect(invokeMock).toHaveBeenLastCalledWith('tail_service_log', {
      sessionId: 'session-1',
      query: {},
    })

    expect(invokeMock).toHaveBeenCalledTimes(13)
  })

  it('normalizes structured, stringified, and transport errors to IpcErrorException', async () => {
    invokeMock.mockRejectedValueOnce({
      code: 'conflict',
      message: 'request is active',
      detail: 'active_runs',
      retryable: true,
      entityId: 'reg-1',
      runId: 'run-9',
    })
    const structured = await getTaskDetail('reg-1').catch((error: unknown) => error)
    expect(structured).toBeInstanceOf(IpcErrorException)
    const typed = structured as IpcErrorException
    expect(typed.name).toBe('IpcError')
    expect(typed.message).toBe('request is active')
    expect(typed.code).toBe('conflict')
    expect(typed.detail).toBe('active_runs')
    expect(typed.retryable).toBe(true)
    expect(typed.entityId).toBe('reg-1')
    expect(typed.runId).toBe('run-9')
    expect(typed.toJSON()).toEqual({
      code: 'conflict',
      message: 'request is active',
      detail: 'active_runs',
      retryable: true,
      entityId: 'reg-1',
      runId: 'run-9',
    })

    invokeMock.mockRejectedValueOnce(
      JSON.stringify({ code: 'validation', message: 'bad request', detail: 'trust_required', retryable: false }),
    )
    const stringified = await cancelQueuedRequest('req-1').catch((error: unknown) => error)
    expect(stringified).toBeInstanceOf(IpcErrorException)
    expect((stringified as IpcErrorException).toJSON()).toEqual({
      code: 'validation',
      message: 'bad request',
      detail: 'trust_required',
      retryable: false,
    })

    invokeMock.mockRejectedValueOnce(new Error('ipc transport closed'))
    const transport = await getDashboard().catch((error: unknown) => error)
    expect(transport).toBeInstanceOf(IpcErrorException)
    expect((transport as IpcErrorException).toJSON()).toEqual({
      code: 'internal',
      message: 'ipc transport closed',
      retryable: false,
    })
  })

  it('binds plugin hosting commands with camelCase payloads and typed results', async () => {
    invokeMock.mockResolvedValue({ registrationId: 'plugin-1' })

    await getPluginPackageDetail('plugin-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_plugin_package_detail', {
      registrationId: 'plugin-1',
    })

    await setPluginSlotEnabled('plugin-1', 'sidebarPages', 'main', false)
    expect(invokeMock).toHaveBeenLastCalledWith('set_plugin_slot_enabled', {
      registrationId: 'plugin-1',
      slot: 'sidebarPages',
      slotId: 'main',
      enabled: false,
    })

    await setPluginWidgetOrder('plugin-1', ['recent', 'stats'])
    expect(invokeMock).toHaveBeenLastCalledWith('set_plugin_widget_order', {
      registrationId: 'plugin-1',
      order: ['recent', 'stats'],
    })

    await setPluginPermissions('plugin-1', ['actions', 'notify'], true)
    expect(invokeMock).toHaveBeenLastCalledWith('set_plugin_permissions', {
      registrationId: 'plugin-1',
      permissions: ['actions', 'notify'],
      confirmed: true,
    })

    await setPluginAuthorizedTargets('plugin-1', [
      { slotId: 'tab', manifestIds: ['task-a'], kinds: [] },
    ])
    expect(invokeMock).toHaveBeenLastCalledWith('set_plugin_authorized_targets', {
      registrationId: 'plugin-1',
      targets: [{ slotId: 'tab', manifestIds: ['task-a'], kinds: [] }],
    })

    await setPluginMediaRoots('plugin-1', ['D:\\Media'])
    expect(invokeMock).toHaveBeenLastCalledWith('set_plugin_media_roots', {
      registrationId: 'plugin-1',
      roots: ['D:\\Media'],
    })

    await setPluginDevUiUrl('plugin-1', 'http://127.0.0.1:5173')
    expect(invokeMock).toHaveBeenLastCalledWith('set_plugin_dev_ui_url', {
      registrationId: 'plugin-1',
      devUiUrl: 'http://127.0.0.1:5173',
    })

    await setPluginActionConcurrency('plugin-1', 2)
    expect(invokeMock).toHaveBeenLastCalledWith('set_plugin_action_concurrency', {
      registrationId: 'plugin-1',
      limit: 2,
    })

    const reloadRequest: PluginReloadRequest = {
      registrationId: 'plugin-1',
      trustConfirmed: true,
      approveAuthorizationChanges: true,
      clearKvOnDowngrade: false,
    }
    await reloadPlugin(reloadRequest)
    expect(invokeMock).toHaveBeenLastCalledWith('reload_plugin', { request: reloadRequest })

    await listPluginActionRuns('plugin-1', 20)
    expect(invokeMock).toHaveBeenLastCalledWith('list_plugin_action_runs', {
      registrationId: 'plugin-1',
      limit: 20,
    })

    const actionRequest: StartPluginActionRequest = {
      registrationId: 'plugin-1',
      actionId: 'act',
      slot: 'sidebarPage:main',
      payload: { query: 'x' },
    }
    await startPluginAction(actionRequest)
    expect(invokeMock).toHaveBeenLastCalledWith('start_plugin_action', {
      request: actionRequest,
    })

    await cancelPluginAction('run-1')
    expect(invokeMock).toHaveBeenLastCalledWith('cancel_plugin_action', { runId: 'run-1' })

    await getPluginKv('plugin-1', 'lastQuery')
    expect(invokeMock).toHaveBeenLastCalledWith('get_plugin_kv', {
      registrationId: 'plugin-1',
      key: 'lastQuery',
    })

    await setPluginKv('plugin-1', 'lastQuery', { q: '灯塔' })
    expect(invokeMock).toHaveBeenLastCalledWith('set_plugin_kv', {
      registrationId: 'plugin-1',
      key: 'lastQuery',
      value: { q: '灯塔' },
    })

    await deletePluginKv('plugin-1', 'lastQuery')
    expect(invokeMock).toHaveBeenLastCalledWith('delete_plugin_kv', {
      registrationId: 'plugin-1',
      key: 'lastQuery',
    })

    await listPluginKvKeys('plugin-1')
    expect(invokeMock).toHaveBeenLastCalledWith('list_plugin_kv_keys', {
      registrationId: 'plugin-1',
    })

    const notification = { level: 'warning' as const, title: '备份完成', message: '1250 个文件' }
    await sendPluginNotification('plugin-1', notification)
    expect(invokeMock).toHaveBeenLastCalledWith('send_plugin_notification', {
      registrationId: 'plugin-1',
      payload: notification,
    })

    await openPluginExternalUrl('plugin-1', 'https://example.com/docs')
    expect(invokeMock).toHaveBeenLastCalledWith('open_plugin_external_url', {
      registrationId: 'plugin-1',
      url: 'https://example.com/docs',
    })

    await revealPluginPath('plugin-1', 'D:\\Outputs\\a.png')
    expect(invokeMock).toHaveBeenLastCalledWith('reveal_plugin_path', {
      registrationId: 'plugin-1',
      localPath: 'D:\\Outputs\\a.png',
    })

    const aiRequest = {
      model: 'fast',
      messages: [{ role: 'user' as const, content: '你好' }],
      temperature: 0.2,
      max_tokens: 64,
    }
    await pluginAiModels('plugin-1')
    expect(invokeMock).toHaveBeenLastCalledWith('plugin_ai_models', {
      registrationId: 'plugin-1',
    })

    await pluginAiChat('plugin-1', aiRequest)
    expect(invokeMock).toHaveBeenLastCalledWith('plugin_ai_chat', {
      registrationId: 'plugin-1',
      request: aiRequest,
    })

    await pluginAiChatStream('plugin-1', aiRequest)
    expect(invokeMock).toHaveBeenLastCalledWith('plugin_ai_chat_stream', {
      registrationId: 'plugin-1',
      request: aiRequest,
    })

    await abortPluginAiStream('plugin-1', 'pm-ai-1')
    expect(invokeMock).toHaveBeenLastCalledWith('abort_plugin_ai_stream', {
      registrationId: 'plugin-1',
      streamId: 'pm-ai-1',
    })

    await listPluginCapabilityTargets('plugin-1')
    expect(invokeMock).toHaveBeenLastCalledWith('list_plugin_capability_targets', {
      registrationId: 'plugin-1',
    })
    await getPluginCapabilityTaskStatus('plugin-1', 'task-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_plugin_capability_task_status', {
      registrationId: 'plugin-1',
      targetRegistrationId: 'task-1',
    })
    await runPluginCapabilityTask('plugin-1', 'task-1', { message: 'hi' }, 'key-1')
    expect(invokeMock).toHaveBeenLastCalledWith('run_plugin_capability_task', {
      registrationId: 'plugin-1',
      targetRegistrationId: 'task-1',
      inputs: { message: 'hi' },
      idempotencyKey: 'key-1',
    })
    await runPluginCapabilityTask('plugin-1', 'task-1')
    expect(invokeMock).toHaveBeenLastCalledWith('run_plugin_capability_task', {
      registrationId: 'plugin-1',
      targetRegistrationId: 'task-1',
      inputs: null,
      idempotencyKey: null,
    })
    await getPluginCapabilityRequest('plugin-1', 'req-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_plugin_capability_request', {
      registrationId: 'plugin-1',
      requestId: 'req-1',
    })
    await cancelPluginCapabilityRequest('plugin-1', 'req-1')
    expect(invokeMock).toHaveBeenLastCalledWith('cancel_plugin_capability_request', {
      registrationId: 'plugin-1',
      requestId: 'req-1',
    })
    await getPluginCapabilityExecution('plugin-1', 'exec-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_plugin_capability_execution', {
      registrationId: 'plugin-1',
      executionId: 'exec-1',
    })
    await getPluginCapabilityExecutionResult('plugin-1', 'exec-1', 'cursor-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_plugin_capability_execution_result', {
      registrationId: 'plugin-1',
      executionId: 'exec-1',
      cursor: 'cursor-1',
    })
    await getPluginCapabilityArtifacts('plugin-1', 'exec-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_plugin_capability_artifacts', {
      registrationId: 'plugin-1',
      executionId: 'exec-1',
      cursor: null,
    })
    await stopPluginCapabilityExecution('plugin-1', 'exec-1')
    expect(invokeMock).toHaveBeenLastCalledWith('stop_plugin_capability_execution', {
      registrationId: 'plugin-1',
      executionId: 'exec-1',
    })
    await getPluginCapabilityServiceStatus('plugin-1', 'service-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_plugin_capability_service_status', {
      registrationId: 'plugin-1',
      targetRegistrationId: 'service-1',
    })
    await getPluginCapabilityServiceDependency('plugin-1', 'home.example.svc')
    expect(invokeMock).toHaveBeenLastCalledWith('get_plugin_capability_service_dependency', {
      registrationId: 'plugin-1',
      manifestId: 'home.example.svc',
    })
    await startPluginCapabilityService('plugin-1', 'service-1')
    expect(invokeMock).toHaveBeenLastCalledWith('start_plugin_capability_service', {
      registrationId: 'plugin-1',
      targetRegistrationId: 'service-1',
    })
    await restartPluginCapabilityService('plugin-1', 'service-1')
    expect(invokeMock).toHaveBeenLastCalledWith('restart_plugin_capability_service', {
      registrationId: 'plugin-1',
      targetRegistrationId: 'service-1',
    })
    await stopPluginCapabilityService('plugin-1', 'service-1')
    expect(invokeMock).toHaveBeenLastCalledWith('stop_plugin_capability_service', {
      registrationId: 'plugin-1',
      targetRegistrationId: 'service-1',
    })

    await getPluginKvUsage('plugin-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_plugin_kv_usage', {
      registrationId: 'plugin-1',
    })

    await clearPluginKv('plugin-1')
    expect(invokeMock).toHaveBeenLastCalledWith('clear_plugin_kv', {
      registrationId: 'plugin-1',
    })

    await getPluginThemeCatalog()
    expect(invokeMock).toHaveBeenLastCalledWith('get_plugin_theme_catalog', undefined)

    await getPluginContributions('task-1')
    expect(invokeMock).toHaveBeenLastCalledWith('get_plugin_contributions', {
      registrationId: 'task-1',
    })

    await listPluginServiceDependencies('plugin-1')
    expect(invokeMock).toHaveBeenLastCalledWith('list_plugin_service_dependencies', {
      registrationId: 'plugin-1',
    })

    await bindPluginService('plugin-1', 'service-1')
    expect(invokeMock).toHaveBeenLastCalledWith('bind_plugin_service', {
      registrationId: 'plugin-1',
      serviceRegistrationId: 'service-1',
    })

    await unbindPluginService('plugin-1', 'service-1')
    expect(invokeMock).toHaveBeenLastCalledWith('unbind_plugin_service', {
      registrationId: 'plugin-1',
      serviceRegistrationId: 'service-1',
    })

    await controlPluginService('plugin-1', 'service-1', 'restart', true)
    expect(invokeMock).toHaveBeenLastCalledWith('control_plugin_service', {
      registrationId: 'plugin-1',
      serviceRegistrationId: 'service-1',
      action: 'restart',
      confirmed: true,
    })

    await archiveRegistration('plugin-1', true)
    expect(invokeMock).toHaveBeenLastCalledWith('archive_registration', {
      registrationId: 'plugin-1',
      clearKv: true,
    })
  })

  it('preserves structured plugin error data through IpcErrorException', async () => {
    invokeMock.mockRejectedValueOnce({
      code: 'conflict',
      message: 'reload expands authorization',
      detail: 'authorization_confirmation_required',
      retryable: false,
      data: { addedPermissions: ['notify'], removedPermissions: [] },
    })
    const error = await reloadPlugin({ registrationId: 'plugin-1' }).catch(
      (caught: unknown) => caught,
    )
    expect(error).toBeInstanceOf(IpcErrorException)
    const typed = error as IpcErrorException
    expect(typed.code).toBe('conflict')
    expect(typed.detail).toBe('authorization_confirmation_required')
    expect(typed.data).toEqual({ addedPermissions: ['notify'], removedPermissions: [] })
    expect(typed.toJSON().data).toEqual({
      addedPermissions: ['notify'],
      removedPermissions: [],
    })
  })

  it('parses unknown rejection shapes conservatively', () => {
    expect(parseIpcError('plain failure')).toEqual({
      code: 'internal',
      message: 'plain failure',
      retryable: false,
    })
    expect(parseIpcError('{"code":"not_found","message":"gone"}')).toEqual({
      code: 'not_found',
      message: 'gone',
      retryable: false,
    })
    expect(parseIpcError({ code: 'made_up', message: 'unexpected', retryable: true })).toEqual({
      code: 'internal',
      message: 'unexpected',
      retryable: true,
    })
    expect(parseIpcError(null)).toEqual({
      code: 'internal',
      message: 'null',
      retryable: false,
    })
  })
})
