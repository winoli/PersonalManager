/**
 * 4.3 页面（概览 / 活动 / 任务详情 / 服务详情 / 登记）的数据端口。
 *
 * 方法名与参数一一对应 `src/api/client.ts` 中的真实 Tauri IPC 绑定，
 * 返回值直接复用后端 DTO 类型；不伪造任何成功响应或业务数据。
 * 入口通过 `createPagesClientPort()` 注入，测试用假实现验证调用与界面行为。
 */
import type {
  ActivityPage,
  ActivityQuery,
  ArchivedRegistrationDetail,
  BoundServiceAction,
  AiProviderInput,
  AiProviderView,
  CallerScriptPermission,
  CallerScriptPermissionInput,
  ConfigExportDocument,
  ConfigImportApplyRequest,
  ConfigImportPreview,
  ConfigImportResult,
  CreatedExternalCaller,
  DashboardSnapshot,
  ExecutionDetail,
  ExecutionHistoryPage,
  ExecutionHistoryQuery,
  ExecutionSnapshot,
  ExternalCallerInput,
  ExternalCallerView,
  GatewayAuditQuery,
  GatewayAuditRecord,
  GatewaySettings,
  GatewayStatus,
  GatewayUsageSummary,
  LogPage,
  LogPageQuery,
  LogTailQuery,
  ModelRouteInput,
  ModelRouteView,
  NotificationChannelInput,
  NotificationChannelView,
  NotificationDeliveryQuery,
  NotificationDeliveryRecord,
  NotificationRoute,
  NotificationRouteInput,
  NotificationTestResult,
  PluginActionRunView,
  PluginAuthorizedTarget,
  PluginContributionsForTarget,
  PluginAiChatRequest,
  PluginAiChatResponse,
  PluginAiModels,
  PluginAiStreamResult,
  PluginCapabilityArtifactPage,
  PluginCapabilityExecutionResultPage,
  PluginCapabilityRunOutcome,
  PluginCapabilityServiceStatus,
  PluginCapabilityTarget,
  PluginKvUsage,
  PluginNotificationPayload,
  PluginPackageDetail,
  PluginReloadOutcome,
  PluginReloadRequest,
  PluginResolvedMedia,
  PluginServiceDependencyView,
  PluginSlotKind,
  PluginThemeCatalog,
  PrecheckResult,
  PrincipalType,
  ProviderTestResult,
  QuietHours,
  RegisterPackageRequest,
  RegisterPackageResult,
  RequestHistoryItem,
  RequestHistoryPage,
  RequestHistoryQuery,
  RequestReceipt,
  RequestView,
  ScheduleSpec,
  ScriptAiPolicy,
  ServiceActionSnapshot,
  ServiceBindingView,
  ServiceDetail,
  ServicePolicyDto,
  ServicePolicySnapshot,
  ServiceSessionDetail,
  ServiceSessionHistoryPage,
  ServiceSessionHistoryQuery,
  StartPluginActionRequest,
  TaskDetail,
  TaskPolicyDto,
  TaskPolicySnapshot,
  TaskScheduleDeleteResult,
  TaskSchedulePreview,
  TaskScheduleSnapshot,
} from '@/api/client'

export interface PagesPort {
  getDashboard(): Promise<DashboardSnapshot>
  getActivityPage(query?: ActivityQuery): Promise<ActivityPage>
  /** /history/removed/:id 只读归档快照与该登记项的活动分页（游标为活动 id）。 */
  getArchivedRegistrationDetail(
    registrationId: string,
    activityCursor?: number | null,
    activityLimit?: number | null,
  ): Promise<ArchivedRegistrationDetail>
  getTaskDetail(registrationId: string): Promise<TaskDetail>
  getServiceDetail(registrationId: string): Promise<ServiceDetail>
  getExecutionDetail(executionId: string): Promise<ExecutionDetail>
  precheckRegistration(directory: string): Promise<PrecheckResult>
  registerPackage(request: RegisterPackageRequest): Promise<RegisterPackageResult>
  runTask(
    registrationId: string,
    inputs?: Record<string, unknown> | null,
    idempotencyKey?: string | null,
  ): Promise<RequestReceipt>
  stopExecution(executionId: string): Promise<ExecutionSnapshot>
  stopTaskExecutions(registrationId: string): Promise<ExecutionSnapshot[]>
  cancelQueuedRequest(requestId: string): Promise<RequestView>
  startService(registrationId: string): Promise<ServiceActionSnapshot>
  stopService(registrationId: string): Promise<ServiceActionSnapshot>
  restartService(registrationId: string): Promise<ServiceActionSnapshot>
  // 设置页 · 配置导入导出（内容通过受控 IPC 传递，不传文件路径）
  exportConfig(): Promise<ConfigExportDocument>
  previewConfigImport(content: string): Promise<ConfigImportPreview>
  applyConfigImport(request: ConfigImportApplyRequest): Promise<ConfigImportResult>
  // 设置页 · 通知渠道、路由规则、投递记录与免打扰（均经真实 IPC；凭据只写不回显）
  listNotificationChannels(): Promise<NotificationChannelView[]>
  createNotificationChannel(input: NotificationChannelInput): Promise<NotificationChannelView>
  updateNotificationChannel(
    channelId: string,
    input: NotificationChannelInput,
  ): Promise<NotificationChannelView>
  deleteNotificationChannel(channelId: string): Promise<void>
  testNotificationChannel(channelId: string): Promise<NotificationTestResult>
  listNotificationRoutes(): Promise<NotificationRoute[]>
  createNotificationRoute(input: NotificationRouteInput): Promise<NotificationRoute>
  updateNotificationRoute(routeId: string, input: NotificationRouteInput): Promise<NotificationRoute>
  deleteNotificationRoute(routeId: string): Promise<void>
  getNotificationDeliveries(
    query?: NotificationDeliveryQuery,
  ): Promise<NotificationDeliveryRecord[]>
  getQuietHours(): Promise<QuietHours>
  updateQuietHours(quietHours: QuietHours): Promise<QuietHours>
  // AI 网关（/gateway）：设置、Provider、模型路由、脚本策略、外部调用方/权限与审计
  getGatewaySettings(): Promise<GatewaySettings>
  updateGatewaySettings(settings: GatewaySettings): Promise<GatewaySettings>
  getGatewayStatus(): Promise<GatewayStatus>
  /** 今日（本地自然日）AI 网关用量汇总：请求数、Token 与各调用主体配额占用。 */
  getGatewayUsageSummary(): Promise<GatewayUsageSummary>
  listAiProviders(): Promise<AiProviderView[]>
  getAiProvider(providerId: string): Promise<AiProviderView>
  createAiProvider(input: AiProviderInput): Promise<AiProviderView>
  updateAiProvider(providerId: string, input: AiProviderInput): Promise<AiProviderView>
  deleteAiProvider(providerId: string): Promise<void>
  testAiProvider(providerId: string): Promise<ProviderTestResult>
  listAiModelRoutes(): Promise<ModelRouteView[]>
  getAiModelRoute(routeId: string): Promise<ModelRouteView>
  createAiModelRoute(input: ModelRouteInput): Promise<ModelRouteView>
  updateAiModelRoute(routeId: string, input: ModelRouteInput): Promise<ModelRouteView>
  deleteAiModelRoute(routeId: string): Promise<void>
  getScriptAiPolicy(registrationId: string): Promise<ScriptAiPolicy | null>
  saveScriptAiPolicy(policy: ScriptAiPolicy): Promise<ScriptAiPolicy>
  deleteScriptAiPolicy(registrationId: string): Promise<void>
  listExternalCallers(): Promise<ExternalCallerView[]>
  getExternalCaller(callerId: string): Promise<ExternalCallerView>
  createExternalCaller(input: ExternalCallerInput): Promise<CreatedExternalCaller>
  updateExternalCaller(callerId: string, input: ExternalCallerInput): Promise<ExternalCallerView>
  deleteExternalCaller(callerId: string): Promise<void>
  setExternalCallerEnabled(callerId: string, enabled: boolean): Promise<ExternalCallerView>
  rotateExternalCallerToken(callerId: string): Promise<CreatedExternalCaller>
  revokeExternalCallerToken(callerId: string): Promise<ExternalCallerView>
  listCallerScriptPermissions(
    principalType: PrincipalType,
    principalId: string,
  ): Promise<CallerScriptPermission[]>
  setCallerScriptPermission(
    input: CallerScriptPermissionInput,
  ): Promise<CallerScriptPermission>
  deleteCallerScriptPermission(
    principalType: PrincipalType,
    principalId: string,
    registrationId: string,
  ): Promise<void>
  getGatewayAudit(query?: GatewayAuditQuery): Promise<GatewayAuditRecord[]>
  // 任务计划与任务 / 服务策略（管理写入；不会启动或停止任何脚本、服务）
  previewTaskSchedule(spec: ScheduleSpec, count?: number | null): Promise<TaskSchedulePreview>
  getTaskSchedule(registrationId: string): Promise<TaskScheduleSnapshot | null>
  saveTaskSchedule(
    registrationId: string,
    spec: ScheduleSpec,
    enabled?: boolean | null,
    scheduledInputs?: Record<string, unknown> | null,
  ): Promise<TaskScheduleSnapshot>
  setTaskScheduleEnabled(registrationId: string, enabled: boolean): Promise<TaskScheduleSnapshot>
  deleteTaskSchedule(registrationId: string): Promise<TaskScheduleDeleteResult>
  updateTaskPolicy(registrationId: string, policy: TaskPolicyDto): Promise<TaskPolicySnapshot>
  updateServicePolicy(registrationId: string, policy: ServicePolicyDto): Promise<ServicePolicySnapshot>
  // 请求 / 执行 / 服务会话历史与受管日志（只读；游标分页）
  getTaskRequestHistory(
    registrationId: string,
    query?: RequestHistoryQuery,
  ): Promise<RequestHistoryPage>
  getRequestDetail(requestId: string): Promise<RequestHistoryItem>
  getExecutionHistory(
    registrationId: string,
    query?: ExecutionHistoryQuery,
  ): Promise<ExecutionHistoryPage>
  getServiceSessionHistory(
    registrationId: string,
    query?: ServiceSessionHistoryQuery,
  ): Promise<ServiceSessionHistoryPage>
  getServiceSessionDetail(sessionId: string): Promise<ServiceSessionDetail>
  getRunLogPage(runId: string, query?: LogPageQuery): Promise<LogPage>
  tailRunLog(runId: string, query?: LogTailQuery): Promise<LogPage>
  getServiceLogPage(sessionId: string, query?: LogPageQuery): Promise<LogPage>
  tailServiceLog(sessionId: string, query?: LogTailQuery): Promise<LogPage>

  // 8.2 插件混合 UI。可选方法让仅注入旧页面的外壳继续显示“尚未接入”。
  getPluginPackageDetail?(registrationId: string): Promise<PluginPackageDetail>
  setPluginSlotEnabled?(
    registrationId: string,
    slot: PluginSlotKind,
    slotId: string,
    enabled: boolean,
  ): Promise<PluginPackageDetail>
  setPluginWidgetOrder?(registrationId: string, order: readonly string[]): Promise<PluginPackageDetail>
  setPluginPermissions?(
    registrationId: string,
    permissions: readonly string[],
    confirmed?: boolean,
  ): Promise<PluginPackageDetail>
  setPluginAuthorizedTargets?(
    registrationId: string,
    targets: readonly PluginAuthorizedTarget[],
  ): Promise<PluginPackageDetail>
  setPluginMediaRoots?(registrationId: string, roots: readonly string[]): Promise<PluginPackageDetail>
  setPluginDevUiUrl?(registrationId: string, devUiUrl: string | null): Promise<PluginPackageDetail>
  setPluginActionConcurrency?(registrationId: string, limit: number | null): Promise<PluginPackageDetail>
  reloadPlugin?(request: PluginReloadRequest): Promise<PluginReloadOutcome>
  listPluginActionRuns?(registrationId: string, limit?: number | null): Promise<PluginActionRunView[]>
  startPluginAction?(request: StartPluginActionRequest): Promise<PluginActionRunView>
  cancelPluginAction?(runId: string): Promise<PluginActionRunView>
  // 8.x 插件媒体解析：pm.media.resolve / resolveArtifact 走真实受控命令。
  // 返回的 pm-media URL 具 30 分钟滑动 TTL，仅本次挂载有效，不得持久化。
  resolvePluginMedia?(registrationId: string, localPath: string): Promise<PluginResolvedMedia>
  resolvePluginMediaArtifact?(
    registrationId: string,
    executionId: string,
    artifactId: string,
  ): Promise<PluginResolvedMedia>
  // window.pm 宿主桥（PMSP §6.2 / doc/03 §27.3）：KV、通知与受控宿主打开。
  getPluginKv?(registrationId: string, key: string): Promise<unknown | null>
  setPluginKv?(registrationId: string, key: string, value: unknown): Promise<void>
  deletePluginKv?(registrationId: string, key: string): Promise<void>
  listPluginKvKeys?(registrationId: string): Promise<string[]>
  sendPluginNotification?(
    registrationId: string,
    payload: PluginNotificationPayload,
  ): Promise<void>
  openPluginExternalUrl?(registrationId: string, url: string): Promise<void>
  revealPluginPath?(registrationId: string, localPath: string): Promise<void>
  // window.pm ai.* 宿主桥：ScriptAiPolicy 模型白名单与配额由后端强制。
  pluginAiModels?(registrationId: string): Promise<PluginAiModels>
  pluginAiChat?(
    registrationId: string,
    request: PluginAiChatRequest,
  ): Promise<PluginAiChatResponse>
  pluginAiChatStream?(
    registrationId: string,
    request: PluginAiChatRequest,
  ): Promise<PluginAiStreamResult>
  abortPluginAiStream?(registrationId: string, streamId: string): Promise<void>
  // window.pm capabilities.* 宿主桥：以插件身份经统一能力门面 + ACL。
  listPluginCapabilityTargets?(registrationId: string): Promise<PluginCapabilityTarget[]>
  getPluginCapabilityTaskStatus?(
    registrationId: string,
    targetRegistrationId: string,
  ): Promise<PluginCapabilityTarget>
  runPluginCapabilityTask?(
    registrationId: string,
    targetRegistrationId: string,
    inputs?: Record<string, unknown> | null,
    idempotencyKey?: string | null,
  ): Promise<PluginCapabilityRunOutcome>
  getPluginCapabilityRequest?(
    registrationId: string,
    requestId: string,
  ): Promise<RequestView>
  cancelPluginCapabilityRequest?(
    registrationId: string,
    requestId: string,
  ): Promise<RequestView>
  getPluginCapabilityExecution?(
    registrationId: string,
    executionId: string,
  ): Promise<ExecutionSnapshot>
  getPluginCapabilityExecutionResult?(
    registrationId: string,
    executionId: string,
    cursor?: string | null,
  ): Promise<PluginCapabilityExecutionResultPage>
  getPluginCapabilityArtifacts?(
    registrationId: string,
    executionId: string,
    cursor?: string | null,
  ): Promise<PluginCapabilityArtifactPage>
  stopPluginCapabilityExecution?(
    registrationId: string,
    executionId: string,
  ): Promise<void>
  getPluginCapabilityServiceStatus?(
    registrationId: string,
    targetRegistrationId: string,
  ): Promise<PluginCapabilityServiceStatus>
  getPluginCapabilityServiceDependency?(
    registrationId: string,
    manifestId: string,
  ): Promise<PluginServiceDependencyView>
  startPluginCapabilityService?(
    registrationId: string,
    targetRegistrationId: string,
  ): Promise<void>
  restartPluginCapabilityService?(
    registrationId: string,
    targetRegistrationId: string,
  ): Promise<void>
  stopPluginCapabilityService?(
    registrationId: string,
    targetRegistrationId: string,
  ): Promise<void>
  getPluginKvUsage?(registrationId: string): Promise<PluginKvUsage>
  clearPluginKv?(registrationId: string): Promise<number>
  getPluginThemeCatalog?(): Promise<PluginThemeCatalog>
  getPluginContributions?(registrationId: string): Promise<PluginContributionsForTarget>
  listPluginServiceDependencies?(registrationId: string): Promise<ServiceBindingView[]>
  bindPluginService?(
    registrationId: string,
    serviceRegistrationId: string,
  ): Promise<ServiceBindingView>
  unbindPluginService?(registrationId: string, serviceRegistrationId: string): Promise<void>
  controlPluginService?(
    registrationId: string,
    serviceRegistrationId: string,
    action: BoundServiceAction,
    confirmed?: boolean,
  ): Promise<ServiceActionSnapshot>
}
