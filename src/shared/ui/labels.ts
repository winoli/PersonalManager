/**
 * 页面共享的状态/原因/计划文案映射。
 * 所有枚举到中文的映射集中在此，未知后端值原样展示（不猜测含义）。
 */
import type {
  ActivityCategory,
  ActivitySeverity,
  AllowedAction,
  AttemptState,
  ExecutionState,
  FailureReason,
  RequestOutcome,
  RequestReason,
  RequestStatus,
  ScheduleSpec,
  ServiceState,
  SummaryKind,
} from '@/api/client'
import { formatDateTime, t, type MessageKey } from '@/i18n'

export type BadgeTone = 'info' | 'running' | 'success' | 'warning' | 'error' | 'waiting' | 'neutral'

function translate<K extends string>(table: Record<K, MessageKey>, value: string): string {
  const key = (table as Record<string, MessageKey>)[value]
  return key ? t(key) : value
}

const KIND_KEYS: Record<string, MessageKey> = {
  task: 'kind.task',
  service: 'kind.service',
  plugin: 'kind.plugin',
}

/** 登记项类型（task / service / plugin）；未知值原样展示。 */
export function kindLabel(kind: string): string {
  return translate(KIND_KEYS, kind)
}

// ---------------------------------------------------------------------------
// 摘要 / 执行 / 服务状态
// ---------------------------------------------------------------------------

export function summaryLabel(kind: SummaryKind | string): string {
  return translate<SummaryKind>(
    {
      unavailable: 'status.unavailable',
      stopping: 'status.stopping',
      running: 'status.running',
      waiting: 'status.waiting',
      attention: 'status.attention',
      idle: 'status.idle',
    },
    kind,
  )
}

export function summaryTone(kind: SummaryKind | string): BadgeTone {
  switch (kind) {
    case 'running':
      return 'running'
    case 'waiting':
      return 'waiting'
    case 'stopping':
      return 'info'
    case 'attention':
      return 'warning'
    case 'unavailable':
      return 'neutral'
    default:
      return 'neutral'
  }
}

const EXECUTION_KEYS: Record<ExecutionState, MessageKey> = {
  starting: 'exec.starting',
  running: 'exec.running',
  waiting_retry: 'exec.waiting_retry',
  stopping: 'exec.stopping',
  succeeded: 'exec.succeeded',
  failed: 'exec.failed',
  timed_out: 'exec.timed_out',
  cancelled: 'exec.cancelled',
  interrupted: 'exec.interrupted',
}

export function executionLabel(state: ExecutionState | string): string {
  return translate(EXECUTION_KEYS, state)
}

export function executionTone(state: ExecutionState | string): BadgeTone {
  switch (state) {
    case 'starting':
    case 'running':
      return 'running'
    case 'waiting_retry':
    case 'stopping':
      return 'waiting'
    case 'succeeded':
      return 'success'
    case 'failed':
    case 'timed_out':
      return 'error'
    case 'cancelled':
    case 'interrupted':
      return 'warning'
    default:
      return 'neutral'
  }
}

const SERVICE_STATE_KEYS: Record<ServiceState, MessageKey> = {
  stopped: 'serviceState.stopped',
  starting: 'serviceState.starting',
  ready: 'serviceState.ready',
  running_not_ready: 'serviceState.running_not_ready',
  start_failed: 'serviceState.start_failed',
  crashed: 'serviceState.crashed',
  waiting_restart: 'serviceState.waiting_restart',
  stopping: 'serviceState.stopping',
  restart_failed: 'serviceState.restart_failed',
}

export function serviceStateLabel(state: ServiceState | string): string {
  return translate(SERVICE_STATE_KEYS, state)
}

export function serviceStateTone(state: ServiceState | string): BadgeTone {
  switch (state) {
    case 'ready':
      return 'success'
    case 'starting':
      return 'running'
    case 'running_not_ready':
      return 'info'
    case 'waiting_restart':
    case 'stopping':
      return 'waiting'
    case 'start_failed':
    case 'crashed':
    case 'restart_failed':
      return 'error'
    default:
      return 'neutral'
  }
}

/** 概览页服务分组（doc/04 §4.2）。 */
export type DashboardServiceGroup = 'ready' | 'starting' | 'notReady' | 'waitingRestart' | 'problem'

export const DASHBOARD_SERVICE_GROUP_ORDER: readonly DashboardServiceGroup[] = [
  'ready',
  'starting',
  'notReady',
  'waitingRestart',
  'problem',
]

export function dashboardServiceGroup(state: ServiceState | string): DashboardServiceGroup {
  switch (state) {
    case 'ready':
      return 'ready'
    case 'starting':
      return 'starting'
    case 'waiting_restart':
      return 'waitingRestart'
    case 'start_failed':
    case 'crashed':
    case 'restart_failed':
      return 'problem'
    default:
      return 'notReady'
  }
}

export function dashboardServiceGroupLabel(group: DashboardServiceGroup): string {
  switch (group) {
    case 'ready':
      return t('dashboard.serviceGroup.ready')
    case 'starting':
      return t('dashboard.serviceGroup.starting')
    case 'notReady':
      return t('dashboard.serviceGroup.notReady')
    case 'waitingRestart':
      return t('dashboard.serviceGroup.waitingRestart')
    case 'problem':
      return t('dashboard.serviceGroup.problem')
  }
}

// ---------------------------------------------------------------------------
// 失败原因 / 请求回执 / 触发来源
// ---------------------------------------------------------------------------

const FAILURE_KEYS: Record<FailureReason, MessageKey> = {
  non_zero_exit: 'failure.non_zero_exit',
  spawn_failed: 'failure.spawn_failed',
  timed_out: 'failure.timed_out',
  user_cancelled: 'failure.user_cancelled',
  client_interrupted: 'failure.client_interrupted',
}

export function failureLabel(reason: FailureReason | string): string {
  return translate(FAILURE_KEYS, reason)
}

const OUTCOME_KEYS: Record<RequestOutcome, MessageKey> = {
  started: 'outcome.started',
  queued: 'outcome.queued',
  skipped: 'outcome.skipped',
}

export function outcomeLabel(outcome: RequestOutcome | string): string {
  return translate(OUTCOME_KEYS, outcome)
}

export function outcomeTone(outcome: RequestOutcome | string): BadgeTone {
  switch (outcome) {
    case 'started':
      return 'success'
    case 'queued':
      return 'waiting'
    default:
      return 'neutral'
  }
}

const REQUEST_STATUS_KEYS: Record<RequestStatus, MessageKey> = {
  queued: 'requestStatus.queued',
  started: 'requestStatus.started',
  replaced: 'requestStatus.replaced',
  cancelled: 'requestStatus.cancelled',
  skipped: 'requestStatus.skipped',
}

export function requestStatusLabel(status: RequestStatus | string): string {
  return translate(REQUEST_STATUS_KEYS, status)
}

export function requestStatusTone(status: RequestStatus | string): BadgeTone {
  switch (status) {
    case 'started':
      return 'success'
    case 'queued':
      return 'waiting'
    default:
      return 'neutral'
  }
}

const REQUEST_REASON_KEYS: Record<RequestReason, MessageKey> = {
  overlap: 'requestReason.overlap',
  parallel_limit: 'requestReason.parallel_limit',
  user: 'requestReason.user',
  shutdown: 'requestReason.shutdown',
  recovery: 'requestReason.recovery',
  authorization_changed: 'requestReason.authorization_changed',
  package_changed: 'requestReason.package_changed',
  validation_failed: 'requestReason.validation_failed',
}

/** 请求结束原因：空值显示破折号，未知值原样展示。 */
export function requestReasonLabel(reason: RequestReason | string | null | undefined): string {
  if (!reason) return t('common.dash')
  return translate(REQUEST_REASON_KEYS, reason)
}

const ATTEMPT_KEYS: Record<string, MessageKey> = { created: 'attempt.created' }

/** 尝试状态：`created` 单独译为“已创建”，其余与执行状态共用文案。 */
export function attemptLabel(state: AttemptState | string): string {
  const key = ATTEMPT_KEYS[state]
  return key ? t(key) : translate<ExecutionState>(EXECUTION_KEYS, state)
}

export function attemptTone(state: AttemptState | string): BadgeTone {
  return executionTone(state)
}

const TRIGGER_KEYS: Record<string, MessageKey> = {
  manual: 'trigger.manual',
  schedule: 'trigger.schedule',
  api: 'trigger.api',
  mcp: 'trigger.mcp',
  plugin: 'trigger.plugin',
  'auto-start': 'trigger.auto-start',
  restart: 'trigger.restart',
  recovery: 'trigger.recovery',
}

/** 触发来源：已知值译为中文，未知值原样展示。 */
export function triggerLabel(trigger: string | null | undefined): string {
  if (!trigger) return t('common.dash')
  return translate(TRIGGER_KEYS, trigger)
}

// ---------------------------------------------------------------------------
// 活动类别 / 级别
// ---------------------------------------------------------------------------

export const ACTIVITY_CATEGORIES: readonly ActivityCategory[] = [
  'task',
  'service',
  'plugin',
  'gateway',
  'notify',
  'protocol',
  'system',
]

export function activityCategoryLabel(category: ActivityCategory | string): string {
  return translate<ActivityCategory>(
    {
      task: 'activity.category.task',
      service: 'activity.category.service',
      plugin: 'activity.category.plugin',
      gateway: 'activity.category.gateway',
      notify: 'activity.category.notify',
      protocol: 'activity.category.protocol',
      system: 'activity.category.system',
    },
    category,
  )
}

export const ACTIVITY_SEVERITIES: readonly ActivitySeverity[] = ['info', 'warning', 'error']

export function activitySeverityLabel(severity: ActivitySeverity | string): string {
  return translate<ActivitySeverity>(
    {
      info: 'activity.severity.info',
      warning: 'activity.severity.warning',
      error: 'activity.severity.error',
    },
    severity,
  )
}

export function activitySeverityTone(severity: ActivitySeverity | string): BadgeTone {
  switch (severity) {
    case 'warning':
      return 'warning'
    case 'error':
      return 'error'
    default:
      return 'info'
  }
}

// ---------------------------------------------------------------------------
// allowedActions
// ---------------------------------------------------------------------------

const REASON_KEYS: Record<string, MessageKey> = {
  'script is unavailable or not trusted': 'action.reason.scriptUnavailable',
  'no active execution': 'action.reason.noActiveExecution',
  'fewer than two active executions': 'action.reason.fewerThanTwoExecutions',
  'no queued request': 'action.reason.noQueuedRequest',
  'application is shutting down': 'action.reason.shuttingDown',
  'service is unavailable or not trusted': 'action.reason.serviceUnavailable',
  'service is not running': 'action.reason.serviceNotRunning',
  'service is already running': 'action.reason.serviceAlreadyRunning',
  'service is waiting to restart; stop or restart it': 'action.reason.serviceWaitingRestart',
  'service is stopping; wait for it to settle': 'action.reason.serviceStopping',
}

/** 将后端 allowedActions 的 reason 译为可读文案；未知原因原样展示。 */
export function actionReasonText(reason: string | undefined): string {
  if (!reason) return t('action.reason.default')
  const key = REASON_KEYS[reason]
  return key ? t(key) : reason
}

export interface ActionAvailability {
  allowed: boolean
  /** 不可用时的可读原因；可用时为空串。 */
  reason: string
}

/**
 * 读取 allowedActions 中某一动作的可用性。缺失的动作按不可用处理，
 * 不假设后端未声明的操作可执行。
 */
export function actionAvailability(
  actions: readonly AllowedAction[] | null | undefined,
  action: string,
): ActionAvailability {
  const entry = actions?.find((candidate) => candidate.action === action)
  if (!entry) return { allowed: false, reason: t('action.reason.default') }
  if (entry.allowed) return { allowed: true, reason: '' }
  return { allowed: false, reason: actionReasonText(entry.reason) }
}

// ---------------------------------------------------------------------------
// 计划描述
// ---------------------------------------------------------------------------

const WEEKDAY_KEYS: Record<string, MessageKey> = {
  mon: 'schedule.weekday.mon',
  tue: 'schedule.weekday.tue',
  wed: 'schedule.weekday.wed',
  thu: 'schedule.weekday.thu',
  fri: 'schedule.weekday.fri',
  sat: 'schedule.weekday.sat',
  sun: 'schedule.weekday.sun',
}

export function weekdayLabel(weekday: string): string {
  return translate(WEEKDAY_KEYS, weekday.toLowerCase())
}

export function describeSchedule(spec: ScheduleSpec | null | undefined): string {
  if (!spec) return t('task.scheduleNone')
  switch (spec.type) {
    case 'daily':
      return t('schedule.daily', { time: spec.localTime, timeZone: spec.timeZone })
    case 'weekly':
      return t('schedule.weekly', {
        weekday: weekdayLabel(spec.weekday),
        time: spec.localTime,
        timeZone: spec.timeZone,
      })
    case 'interval':
      return t('schedule.interval', {
        seconds: spec.periodSecs,
        anchor: formatDateTime(spec.anchorAt),
      })
    case 'cron':
      return t('schedule.cron', { expression: spec.expression, timeZone: spec.timeZone })
    default:
      return t('task.scheduleNone')
  }
}
