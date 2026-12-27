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
  ConfigExportDocument,
  ConfigImportApplyRequest,
  ConfigImportPreview,
  ConfigImportResult,
  DashboardSnapshot,
  ExecutionDetail,
  ExecutionHistoryPage,
  ExecutionHistoryQuery,
  ExecutionSnapshot,
  LogPage,
  LogPageQuery,
  LogTailQuery,
  NotificationChannelInput,
  NotificationChannelView,
  NotificationDeliveryQuery,
  NotificationDeliveryRecord,
  NotificationRoute,
  NotificationRouteInput,
  NotificationTestResult,
  PrecheckResult,
  QuietHours,
  RegisterPackageRequest,
  RegisterPackageResult,
  RequestHistoryItem,
  RequestHistoryPage,
  RequestHistoryQuery,
  RequestReceipt,
  RequestView,
  ScheduleSpec,
  ServiceActionSnapshot,
  ServiceDetail,
  ServicePolicyDto,
  ServicePolicySnapshot,
  ServiceSessionDetail,
  ServiceSessionHistoryPage,
  ServiceSessionHistoryQuery,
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
}
