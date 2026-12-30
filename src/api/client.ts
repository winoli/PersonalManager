/**
 * Typed Tauri IPC bridge for Personal Manager (doc/02 §8.3, §13.1, §17).
 *
 * Every function maps 1:1 to a `#[tauri::command]` in
 * `src-tauri/src/interfaces/tauri/commands.rs` and every DTO mirrors the Rust
 * serialization (`camelCase` fields, `snake_case` enums). Nothing here fakes
 * data or talks to SQLite directly: in the browser test environment
 * `@tauri-apps/api/core` is mocked; in the packaged desktop app it invokes the
 * real command surface.
 */
import { invoke } from '@tauri-apps/api/core'
import type { InvokeArgs } from '@tauri-apps/api/core'
import type * as G from './generated'
import { commands } from './generated'

// ---------------------------------------------------------------------------
// Shared enums / value objects
// ---------------------------------------------------------------------------

export type SummaryKind = G.SummaryKind
export type ExecutionState = G.ExecutionState
export type AttemptState = G.AttemptState
export type FailureReason = G.FailureReason
export type ServiceState = G.ServiceState
export type OverlapPolicy = G.OverlapPolicy
export type RegistrationKind = 'task' | 'service' | 'plugin'

export type RequestOutcome = G.RequestOutcome
export type RequestStatus = G.RequestStatus
export type RequestReason = G.RequestReason
export type ActivityCategory = G.ActivityCategory
export type ActivitySeverity = G.ActivitySeverity
export type GatewayNavStatus = G.GatewayNavStatus
export type BuiltInThemeId = 'notion-linear' | 'cyberpunk-2077'
export type ThemePreference = 'system' | BuiltInThemeId
export type Density = 'comfortable' | 'compact'

export type RecoveryChainState = 'active' | 'waiting_restart' | 'restart_failed' | 'cancelled'

export type ReadyLink = G.ReadyLinkDto

export interface AllowedAction {
  action: string
  allowed: boolean
  reason?: string
}

export interface StageInfo {
  phase?: string
  message?: string
}

export interface ProgressInfo {
  current: number
  total: number | null
  message?: string
}

export type ScheduleSpec =
  | { type: 'daily'; localTime: string; timeZone: string }
  | { type: 'weekly'; localTime: string; weekday: string; timeZone: string }
  | { type: 'interval'; anchorAt: string; periodSecs: number }
  | { type: 'cron'; expression: string; timeZone: string }

// ---------------------------------------------------------------------------
// Error envelope
// ---------------------------------------------------------------------------

export type IpcErrorCode =
  | 'validation'
  | 'not_found'
  | 'conflict'
  | 'forbidden'
  | 'unavailable'
  | 'idempotency_unavailable'
  | 'quota_exceeded'
  | 'storage'
  | 'internal'

export interface IpcError {
  code: IpcErrorCode
  message: string
  detail?: string
  retryable: boolean
  entityId?: string
  runId?: string
  data?: unknown
}

const IPC_ERROR_CODES: readonly IpcErrorCode[] = [
  'validation',
  'not_found',
  'conflict',
  'forbidden',
  'unavailable',
  'idempotency_unavailable',
  'quota_exceeded',
  'storage',
  'internal',
]

export function isIpcErrorCode(value: unknown): value is IpcErrorCode {
  return typeof value === 'string' && (IPC_ERROR_CODES as readonly string[]).includes(value)
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function normalizeIpcErrorPayload(payload: Record<string, unknown>): IpcError {
  const code = isIpcErrorCode(payload.code) ? payload.code : 'internal'
  const message =
    typeof payload.message === 'string' && payload.message.length > 0
      ? payload.message
      : 'unknown IPC error'
  const error: IpcError = {
    code,
    message,
    retryable: payload.retryable === true,
  }
  if (typeof payload.detail === 'string' && payload.detail.length > 0) {
    error.detail = payload.detail
  }
  if (typeof payload.entityId === 'string' && payload.entityId.length > 0) {
    error.entityId = payload.entityId
  }
  if (typeof payload.runId === 'string' && payload.runId.length > 0) {
    error.runId = payload.runId
  }
  if (payload.data !== undefined) {
    error.data = payload.data
  }
  return error
}

/**
 * Normalizes whatever Tauri rejected with (serialized `IpcError` object,
 * JSON string, transport `Error`, or anything else) into the stable envelope.
 */
export function parseIpcError(error: unknown): IpcError {
  if (typeof error === 'string') {
    try {
      const parsed: unknown = JSON.parse(error)
      if (isRecord(parsed)) {
        return normalizeIpcErrorPayload(parsed)
      }
    } catch {
      // Not JSON: fall through to a transport-level internal error.
    }
    return { code: 'internal', message: error, retryable: false }
  }
  if (error instanceof IpcErrorException) {
    return error.toJSON()
  }
  if (isRecord(error)) {
    return normalizeIpcErrorPayload(error)
  }
  if (error instanceof Error) {
    return { code: 'internal', message: error.message, retryable: false }
  }
  return { code: 'internal', message: String(error), retryable: false }
}

/** Error thrown by every client function; carries the typed IPC envelope. */
export class IpcErrorException extends Error implements IpcError {
  readonly code: IpcErrorCode
  readonly retryable: boolean
  readonly detail?: string
  readonly entityId?: string
  readonly runId?: string
  readonly data?: unknown

  constructor(payload: IpcError) {
    super(payload.message)
    this.name = 'IpcError'
    this.code = payload.code
    this.retryable = payload.retryable
    this.detail = payload.detail
    this.entityId = payload.entityId
    this.runId = payload.runId
    this.data = payload.data
    Object.setPrototypeOf(this, new.target.prototype)
  }

  toJSON(): IpcError {
    const payload: IpcError = {
      code: this.code,
      message: this.message,
      retryable: this.retryable,
    }
    if (this.detail !== undefined) payload.detail = this.detail
    if (this.entityId !== undefined) payload.entityId = this.entityId
    if (this.runId !== undefined) payload.runId = this.runId
    if (this.data !== undefined) payload.data = this.data
    return payload
  }
}

async function call<T>(command: string, args?: InvokeArgs): Promise<T> {
  try {
    return await invoke<T>(command, args)
  } catch (error) {
    throw new IpcErrorException(parseIpcError(error))
  }
}

/**
 * Unwrap a tauri-specta Result into the existing client throw/IpcErrorException
 * semantics so migrated call sites preserve behavior.
 *
 * The generic T is driven by the client function's declared return type (kept
 * hand-written for now where generated shapes diverge). Runtime payload is the
 * tauri-specta/serde source of truth; this cast only bridges the two type views.
 */
async function unwrap<T>(p: Promise<G.Result<any, unknown>>): Promise<T> {
  try {
    const r = await p
    if (r.status === 'ok') return r.data as T
    throw new IpcErrorException(parseIpcError(r.error))
  } catch (error) {
    if (error instanceof IpcErrorException) throw error
    throw new IpcErrorException(parseIpcError(error))
  }
}

// ---------------------------------------------------------------------------
// Read-model DTOs
// ---------------------------------------------------------------------------

export interface NavigationItem {
  id: string
  kind: RegistrationKind
  manifestId: string
  name: string
  available: boolean
  summaryKind: SummaryKind
  /** Active executions (tasks) or 1 for a running-like service session. */
  activeCount: number
  queued: boolean
  attention: boolean
}

export interface PluginSidebarEntry {
  registrationId: string
  viewId: string
  title: string
  icon: string | null
  order: number | null
  available: boolean
}

export interface GatewayNavSummary {
  status: GatewayNavStatus
  activeAlerts: number
}

export interface ShellNavigationSnapshot {
  revision: number
  items: NavigationItem[]
  pluginSidebarEntries: PluginSidebarEntry[]
  gatewayNav: GatewayNavSummary
  unreadNotificationCount: number
  latestNotificationId: number | null
}

export interface ExecutionCard {
  executionId: string
  requestId: string
  registrationId: string
  status: ExecutionState
  attempt: number
  runId: string | null
  triggerType: string | null
  principalType: string | null
  principalId: string | null
  startedAt: string | null
  finishedAt: string | null
  nextRetryAt: string | null
  exitCode: number | null
  failureReason: FailureReason | null
  /** Redacted request digest: key names only, never raw input values. */
  inputsSummary: string | null
  stage: StageInfo | null
  progress: ProgressInfo | null
}

export interface TaskSchedule {
  scheduleId: string | null
  spec: ScheduleSpec | null
  enabled: boolean
  lastOccurrenceUtc: string | null
  nextOccurrenceUtc: string | null
}

export interface ScheduleSummary {
  scheduleId: string
  registrationId: string
  taskName: string
  spec: ScheduleSpec
  enabled: boolean
  nextOccurrenceUtc: string | null
}

export interface DashboardService {
  registrationId: string
  name: string
  summaryKind: SummaryKind
  state: ServiceState
  sessionId: string | null
  pid: number | null
  startedAt: string | null
  readyUrl: string | null
  readyLinks: ReadyLink[]
  restartAttempt: number
  restartBudgetUsed: number
  remainingRestarts: number
  nextRestartAt: string | null
}

export interface DashboardSummary {
  activeTaskCount: number
  activeExecutionCount: number
  readyServiceCount: number
  attentionCount: number
  nextScheduledAt: string | null
}

export interface DashboardSnapshot {
  revision: number
  summary: DashboardSummary
  activeExecutions: ExecutionCard[]
  services: DashboardService[]
  nextScheduled: ScheduleSummary[]
  recentActivity: ActivityItem[]
  /** Plugin dashboard widgets: no contribution storage yet. */
  dashboardWidgets: unknown[]
}

export interface ActivityItem {
  id: number
  category: ActivityCategory
  severity: ActivitySeverity
  entityType: string
  entityId: string
  registrationId: string | null
  kind: string
  message: string
  createdAt: string
  navigateTo: string | null
  payload: unknown | null
}

export interface ActivityQuery {
  category?: ActivityCategory | null
  severity?: ActivitySeverity | null
  /** Inclusive lower bound on `createdAt` (RFC 3339 UTC string). */
  from?: string | null
  /** Inclusive upper bound on `createdAt` (RFC 3339 UTC string). */
  to?: string | null
  /** Cursor: only activities with `id < beforeId` are returned. */
  beforeId?: number | null
  limit?: number | null
  includeRemoved?: boolean
}

export interface ActivityPage {
  revision: number
  items: ActivityItem[]
  nextCursor: number | null
  unreadNotifications: number
  latestNotificationId: number | null
}

export interface ArchivedRegistrationDetail {
  revision: number
  registrationId: string
  name: string
  kind: RegistrationKind
  manifestId: string
  version: string | null
  path: string
  removedAt: string
  icon: string | null
  description: string | null
  createdAt: string
  updatedAt: string
  activities: ActivityItem[]
  nextCursor: number | null
}

export interface NotificationReadState {
  revision: number
  readThroughId: number
  unreadNotificationCount: number
  latestNotificationId: number | null
}

export interface NotificationQuery {
  /** Cursor: only notifications with `id < beforeId` are returned. */
  beforeId?: number | null
  limit?: number | null
}

export interface NotificationItem {
  id: number
  title: string
  body: string | null
  level: ActivitySeverity
  createdAt: string
  read: boolean
  targetPath: string | null
}

export interface NotificationPage {
  revision: number
  items: NotificationItem[]
  nextCursor: number | null
  unreadCount: number
  latestNotificationId: number | null
}

// -- Multi-channel notification routing (doc/01 §6.6.1) -------------------

export type NotificationChannelType = G.ChannelType
export type NotificationLevel = G.NotificationLevel
/** Write-only credential payload; never returned by the backend. */
export type NotificationChannelCredentials = G.ChannelCredentials

export interface NotificationChannelInput {
  name: string
  type: NotificationChannelType
  enabled?: boolean
  params?: Record<string, unknown>
  credentials?: NotificationChannelCredentials
  clearCredentials?: boolean
  timeoutSeconds?: number
  rateLimitPerMinute?: number
  followQuietHours?: boolean
}

export interface NotificationChannelView {
  id: string
  name: string
  type: NotificationChannelType
  enabled: boolean
  params: Record<string, unknown>
  timeoutSeconds: number
  rateLimitPerMinute: number
  followQuietHours: boolean
  builtIn: boolean
  hasCredentials: boolean
  credentialsRedacted: true
  createdAt: string
  updatedAt: string
}

export type NotificationRouteSourceScope = G.RouteSourceScope
export interface NotificationRouteInput {
  name: string
  enabled?: boolean
  sortOrder?: number
  sourceScope?: NotificationRouteSourceScope
  sourceRegistrationIds?: string[]
  minLevel?: NotificationLevel
  targetChannelIds: string[]
}

export interface NotificationRoute {
  id: string
  name: string
  enabled: boolean
  sortOrder: number
  sourceScope: NotificationRouteSourceScope
  sourceRegistrationIds: string[]
  minLevel: NotificationLevel
  targetChannelIds: string[]
  builtIn: boolean
  createdAt: string
  updatedAt: string
}

export type NotificationDeliveryStatus = G.DeliveryStatus
export interface NotificationDeliveryQuery {
  channelId?: string | null
  status?: NotificationDeliveryStatus | null
  limit?: number | null
}

export interface NotificationDeliveryRecord {
  id: number
  channelId: string
  channelType: NotificationChannelType
  sourceKey: string
  level: NotificationLevel
  title: string
  status: NotificationDeliveryStatus
  attempts: number
  httpStatus: number | null
  errorSummary: string | null
  startedAt: string
  finishedAt: string | null
  durationMs: number | null
}

export type NotificationTestResult = G.TestNotificationResult

export interface QuietHours {
  enabled?: boolean
  start?: string
  end?: string
  allowError?: boolean
}

// -- AI gateway configuration / governance (doc/01 §6.11, §6.12) -----------

export interface GatewaySettings {
  enabled?: boolean
  autoStart?: boolean
  port?: number
  /** Always locked to `127.0.0.1`. */
  listenHost?: string
}

export interface GatewayStatus {
  settings: GatewaySettings
  listenAddress: string
  activeRunTokens: number
  circuitBroken: boolean
  circuitPrincipals: string[]
  /** True only while the loopback HTTP/MCP listener is bound. */
  listening?: boolean
  bindError?: string | null
}

export interface AiProviderInput {
  name: string
  baseUrl: string
  apiKey?: string | null
  clearApiKey?: boolean
  timeoutSeconds?: number
  enabled?: boolean
  models?: string[]
}

export interface AiProviderView {
  id: string
  name: string
  baseUrl: string
  timeoutSeconds: number
  enabled: boolean
  models: string[]
  hasApiKey: boolean
  credentialsRedacted: boolean
  createdAt: string
  updatedAt: string
}

export interface ProviderTestResult {
  ok: boolean
  statusCode: number | null
  latencyMs: number
  errorSummary: string | null
}

export interface ModelTarget {
  providerId: string
  model: string
}

export interface ModelRouteInput {
  alias: string
  enabled?: boolean
  targets: ModelTarget[]
}

export interface ModelRouteView {
  id: string
  alias: string
  enabled: boolean
  targets: ModelTarget[]
  createdAt: string
  updatedAt: string
}

export interface ScriptAiPolicy {
  registrationId: string
  enabled?: boolean
  defaultModel?: string | null
  allowedModels?: string[]
  maxConcurrentStreams?: number
  rpmLimit?: number
  dailyRequestLimit?: number
  dailyTokenLimit?: number
  maxTokensPerRequest?: number
  updatedAt?: string
}

export type PrincipalType = G.PrincipalType
export interface ExternalCallerInput {
  name: string
  enabled?: boolean
  controlRpmLimit?: number
  defaultModel?: string | null
  allowedModels?: string[]
  maxConcurrentStreams?: number
  rpmLimit?: number
  dailyRequestLimit?: number
  dailyTokenLimit?: number
  maxTokensPerRequest?: number
}

export interface ExternalCallerView {
  id: string
  name: string
  enabled: boolean
  controlRpmLimit: number
  tokenPrefix: string
  hasToken: boolean
  defaultModel: string | null
  allowedModels: string[]
  maxConcurrentStreams: number
  rpmLimit: number
  dailyRequestLimit: number
  dailyTokenLimit: number
  maxTokensPerRequest: number
  lastActiveAt: string | null
  credentialsRedacted: boolean
  createdAt: string
  updatedAt: string
}

export interface CreatedExternalCaller {
  caller: ExternalCallerView
  /** Plaintext Bearer Token shown once; never persisted or logged. */
  token: string
}

export interface CallerScriptPermissionInput {
  principalType: PrincipalType
  principalId: string
  registrationId: string
  read?: boolean
  trigger?: boolean
  stop?: boolean
}

export interface CallerScriptPermission {
  principalType: PrincipalType
  principalId: string
  registrationId: string
  read: boolean
  trigger: boolean
  stop: boolean
  updatedAt: string
}

export type GatewayEntryType = G.GatewayEntryType
export type AuditPrincipalType = G.AuditPrincipalType
export interface GatewayAuditQuery {
  principalId?: string | null
  entryType?: GatewayEntryType | null
  onlyErrors?: boolean | null
  beforeId?: number | null
  limit?: number | null
}

export interface GatewayAuditRecord {
  id: number
  createdAt: string
  principalType: AuditPrincipalType
  principalId: string
  entryType: GatewayEntryType
  action: string
  targetModel: string | null
  targetRegistrationId: string | null
  upstreamProvider: string | null
  upstreamModel: string | null
  durationMs: number | null
  inputTokens: number | null
  outputTokens: number | null
  statusCode: number
  errorCode: string | null
}

export interface GatewayPrincipalUsage {
  principalId: string
  principalName: string | null
  requests: number
  inputTokens: number
  outputTokens: number
  /** `null` when unlimited or no quota policy is configured. */
  dailyRequestLimit: number | null
  dailyTokenLimit: number | null
}

export interface GatewayUsageSummary {
  /** Local natural day in `YYYY-MM-DD` form. */
  date: string
  totalRequests: number
  errorRequests: number
  totalInputTokens: number
  totalOutputTokens: number
  principals: GatewayPrincipalUsage[]
}

export type ShellSearchCategory =
  | 'registration'
  | 'pluginPage'
  | 'modelAlias'
  | 'caller'
  | 'activity'

export interface ShellSearchResult {
  id: string
  category: ShellSearchCategory
  title: string
  subtitle?: string
  path: string
  icon?: string
  kind?: RegistrationKind
}

export interface ShellSearchResponse {
  query: string
  results: ShellSearchResult[]
  truncated: boolean
}

export interface TaskPolicyDto {
  timeoutSeconds: number | null
  maxRetries: number
  retryIntervalSeconds: number
  stopGraceSeconds: number
  overlapPolicy: OverlapPolicy
  maxParallelExecutions: number
}

/** Partial task policy accepted by `registerPackage`; omitted fields use documented defaults. */
export type TaskPolicyInput = Partial<TaskPolicyDto>

export interface ServicePolicyDto {
  autoStart: boolean
  readyTimeoutSeconds: number
  maxRestarts: number
  restartBackoffSeconds: number[]
  autoRestartEnabled: boolean
  stableResetSeconds: number
  stopGraceSeconds: number
}

/** Partial service policy accepted by `registerPackage`; omitted fields use documented defaults. */
export type ServicePolicyInput = Partial<ServicePolicyDto>

export interface QueuedRequestCard {
  requestId: string
  registrationId: string
  queuedAt: string
  triggerType: string
  principalType: string
  principalId: string
  inputsSummary: string | null
}

export interface ExecutionResultDto {
  executionId: string
  requestId: string
  status: ExecutionState
  attempt: number
  startedAt: string | null
  finishedAt: string | null
  exitCode: number | null
  failureReason: FailureReason | null
  summary: string | null
}

export interface TaskDetail {
  revision: number
  registrationId: string
  taskDefinitionId: string
  kind: string
  manifestId: string
  name: string
  version: string | null
  packagePath: string
  available: boolean
  trusted: boolean
  summaryKind: SummaryKind
  policy: TaskPolicyDto
  /** Manifest `inputs[]` spec objects in declaration order. */
  inputSpecs: unknown[]
  schedule: TaskSchedule
  activeExecutions: ExecutionCard[]
  queuedOne: QueuedRequestCard | null
  nextRetryAt: string | null
  recentResult: ExecutionResultDto | null
  /** Not persisted in the v1.3 schema yet. */
  lastManualInputs: unknown | null
  /** Not persisted in the v1.3 schema yet. */
  scheduledInputs: unknown | null
  /** Script AI gateway policy: phase 4.2+. */
  aiPolicy: unknown | null
  /** Future `allowedInputRootsJson`. */
  allowedInputRoots: string[]
  contributedTabs: unknown[]
  contributedActions: unknown[]
  allowedActions: AllowedAction[]
}

export interface AttemptDto {
  attemptId: string
  /** Alias of `attemptId` for the run-scoped APIs. */
  runId: string
  attemptNo: number
  state: AttemptState
  exitCode: number | null
  failureReason: FailureReason | null
  startedAt: string | null
  finishedAt: string | null
  /** Whether the per-attempt log file still exists on disk. */
  logAvailable: boolean
  summary: string | null
  resultsTruncated: boolean
}

export interface ArtifactDto {
  id: string
  runId: string | null
  kind: string
  path: string
  label: string | null
  description: string | null
  available: boolean
  truncated: boolean
  createdAt: string
}

export interface StructuredEventDto {
  id: number
  seq: number
  eventType: string
  payload: unknown
  createdAt: string
}

export interface ExecutionDetail {
  revision: number
  execution: ExecutionCard
  taskName: string
  registrationId: string
  attempts: AttemptDto[]
  artifacts: ArtifactDto[]
  structuredEvents: StructuredEventDto[]
  /** PMSP 1.2 declarative `ui.blocks` results: not persisted yet. */
  uiBlocks: unknown[]
  /** Protocol warnings tied to this execution: not persisted yet. */
  protocolWarnings: unknown[]
}

export interface RecoveryChainDto {
  chainId: string
  state: RecoveryChainState
  restartAttempt: number
  restartBudgetUsed: number
  nextRestartAt: string | null
  createdAt: string
  updatedAt: string
}

export interface ServiceSessionDto {
  sessionId: string
  state: ServiceState
  triggerType: string
  callerId: string | null
  pid: number | null
  startedAt: string | null
  readyAt: string | null
  finishedAt: string | null
  exitCode: number | null
  summary: string | null
  recoveryChainId: string | null
  readyUrl: string | null
  readyMessage: string | null
  readyLinks: ReadyLink[]
}

export interface ServiceDetail {
  revision: number
  registrationId: string
  serviceDefinitionId: string
  kind: string
  manifestId: string
  name: string
  version: string | null
  packagePath: string
  available: boolean
  trusted: boolean
  summaryKind: SummaryKind
  state: ServiceState
  policy: ServicePolicyDto
  currentSession: ServiceSessionDto | null
  lastSession: ServiceSessionDto | null
  recentSessions: ServiceSessionDto[]
  recoveryChain: RecoveryChainDto | null
  restartAttempt: number
  restartBudgetUsed: number
  remainingRestarts: number
  nextRestartAt: string | null
  readyUrl: string | null
  readyMessage: string | null
  readyLinks: ReadyLink[]
  /** Script AI gateway policy: phase 4.2+. */
  aiPolicy: unknown | null
  contributedTabs: unknown[]
  contributedActions: unknown[]
  allowedActions: AllowedAction[]
}

export interface AppearanceSettings {
  revision: number
  theme: ThemePreference
  preferredLightTheme: BuiltInThemeId
  preferredDarkTheme: BuiltInThemeId
  density: Density
}

export interface UpdateAppearanceSettingsRequest {
  theme?: ThemePreference | null
  preferredLightTheme?: BuiltInThemeId | null
  preferredDarkTheme?: BuiltInThemeId | null
  density?: Density | null
}

// ---------------------------------------------------------------------------
// Config export / import DTOs (schemas/config-export, doc/02 §16)
// ---------------------------------------------------------------------------

export type ConfigImportAction = G.ConfigImportAction
export interface ConfigUnsupportedModule {
  path: string
  reason: string
}

export interface ConfigSettingChange {
  field: string
  current: unknown
  incoming: unknown
}

export interface ConfigThemeFallback {
  field: string
  requested: string
  applied: string
}

export interface ConfigConflictRef {
  registrationId: string
  manifestId: string
  path: string
}

export interface ConfigServicePolicyDto {
  autoStart: boolean
  readyTimeoutSeconds: number
  maxRestarts: number
  restartBackoffSeconds: number[]
  stableResetSeconds: number
  stopGraceSeconds: number
  autoRestart: boolean
}

export interface ConfigImportPreviewItem {
  index: number
  manifestId: string
  directory: string
  displayName: string
  kind: RegistrationKind
  directoryAvailable: boolean
  directoryError?: string
  canonicalPath?: string
  detectedManifestId?: string
  detectedKind?: RegistrationKind
  detectedVersion?: string
  packageFingerprint?: string
  manifestMatches: boolean
  manifestIdConflict?: ConfigConflictRef
  pathConflict?: ConfigConflictRef
  existingRegistrationId?: string
  existingPath?: string
  existingDirectoryAvailable: boolean
  existingPackageFingerprint?: string
  hasSchedule: boolean
  enabledSchedule?: boolean
  taskPolicy?: TaskPolicyDto
  servicePolicy?: ConfigServicePolicyDto
  scheduledInputs?: Record<string, string | number | boolean>
  aiPolicy?: ConfigAiPolicy
  widgetOrder?: string[]
  enabledSlots?: string[]
  grantedPermissions?: ConfigPermission[]
  authorizedTargets?: ConfigAuthorizedTarget[]
  allowedMediaRoots?: string[]
  grants?: ConfigGrant[]
  autoStartRequested: boolean
  requiresTrustConfirmation: boolean
  allowedDecisions: ConfigImportAction[]
}

export interface ConfigImportPreview {
  formatVersion: number
  exportedAt?: string
  previewToken: string
  settingsDiff: ConfigSettingChange[]
  themeFallbacks: ConfigThemeFallback[]
  registrations: ConfigImportPreviewItem[]
  unsupportedModules: ConfigUnsupportedModule[]
  canApply: boolean
}

export interface ConfigImportDecision {
  index: number
  action: ConfigImportAction
  directory?: string | null
  trustConfirmed?: boolean
  autoStartConfirmed?: boolean
}

export interface ConfigImportApplyRequest {
  content: string
  previewToken: string
  applySettings?: boolean
  decisions?: ConfigImportDecision[]
}

export interface ConfigImportAppliedItem {
  index: number
  manifestId: string
  action: ConfigImportAction
  registrationId?: string
  directory?: string
  trusted: boolean
  autoStart: boolean
}

export interface ConfigImportResult {
  revision: number
  appliedSettings: boolean
  registrations: ConfigImportAppliedItem[]
  suppressedAutoStart: string[]
}

export type ConfigPermission =
  | 'actions'
  | 'storage'
  | 'notify'
  | 'media.read'
  | 'ai.gateway'
  | 'capabilities'
  | 'host.open'

export interface ConfigNotificationChannel {
  name: string
  type: NotificationChannelType
  enabled: boolean
  params?: Record<string, string | number | boolean | null>
  timeoutSeconds?: number
  rateLimitPerMinute?: number
  followQuietHours?: boolean
  credentialsRedacted: true
}

export interface ConfigNotificationRoute {
  name: string
  enabled?: boolean
  sortOrder?: number
  sourceScope?: NotificationRouteSourceScope
  sourceRegistrationManifestIds?: string[]
  minLevel?: NotificationLevel
  eventTypes?: string[]
  channelNames: string[]
}

export interface ConfigAiProvider {
  name: string
  baseUrl: string
  timeoutSeconds?: number
  enabled?: boolean
  models?: string[]
  credentialsRedacted: true
}

export interface ConfigModelRouteTarget {
  providerName: string
  model: string
  priority?: number
}

export interface ConfigModelRoute {
  alias: string
  enabled?: boolean
  targets: ConfigModelRouteTarget[]
}

export interface ConfigExternalCaller {
  name: string
  enabled?: boolean
  controlRpmLimit?: number
  tokenPrefix?: string
  defaultModel?: string
  allowedModels?: string[]
  maxConcurrentStreams?: number
  rpmLimit?: number
  dailyRequestLimit?: number
  dailyTokenLimit?: number
  maxTokensPerRequest?: number
  credentialsRedacted: true
}

export interface ConfigAiPolicy {
  enabled?: boolean
  defaultModel?: string
  allowedModels?: string[]
  maxConcurrentStreams?: number
  rpmLimit?: number
  dailyRequestLimit?: number
  dailyTokenLimit?: number
  maxTokensPerRequest?: number
}

export interface ConfigAuthorizedTarget {
  slotType: 'detailTab' | 'detailAction'
  slotId: string
  target: {
    manifestIds?: string[]
    kinds?: Array<'task' | 'service'>
  }
}

export interface ConfigGrant {
  principalType: PrincipalType
  principalManifestId?: string
  externalCallerName?: string
  grants: {
    read: boolean
    trigger: boolean
    stop: boolean
  }
}

export interface ConfigExportSettings {
  theme: ThemePreference
  preferredLightTheme: BuiltInThemeId
  preferredDarkTheme: BuiltInThemeId
  density: Density
  quietHours?: QuietHours
  gateway?: GatewaySettings
  notificationChannels?: ConfigNotificationChannel[]
  notificationRoutes?: ConfigNotificationRoute[]
  aiProviders?: ConfigAiProvider[]
  modelRoutes?: ConfigModelRoute[]
  externalCallers?: ConfigExternalCaller[]
  [key: string]: unknown
}

export interface ConfigExportRegistration {
  manifestId: string
  directory: string
  displayName: string
  kind: RegistrationKind
  enabledSchedule?: boolean
  schedule?: Record<string, unknown>
  scheduledInputs?: Record<string, string | number | boolean>
  taskPolicy?: TaskPolicyDto
  servicePolicy?: ConfigServicePolicyDto
  aiPolicy?: ConfigAiPolicy
  widgetOrder?: string[]
  enabledSlots?: string[]
  grantedPermissions?: ConfigPermission[]
  authorizedTargets?: ConfigAuthorizedTarget[]
  allowedMediaRoots?: string[]
  notificationRouteRefs?: string[]
  grants?: ConfigGrant[]
  [key: string]: unknown
}

export interface ConfigExportDocument {
  formatVersion: 3
  exportedAt: string
  settings: ConfigExportSettings
  registrations: ConfigExportRegistration[]
}

// ---------------------------------------------------------------------------
// Task schedule / policy management DTOs
// ---------------------------------------------------------------------------

export interface TaskSchedulePreview {
  spec: ScheduleSpec
  /** RFC 3339 UTC occurrence timestamps (default 5 entries). */
  occurrences: string[]
}

export interface TaskScheduleSnapshot {
  revision: number
  scheduleId: string
  registrationId: string
  spec: ScheduleSpec
  enabled: boolean
  /** Persisted high-water mark of the last accepted scheduled trigger. */
  lastScheduledAt: string | null
  lastOccurrenceUtc: string | null
  nextOccurrenceUtc: string | null
  /** Non-sensitive preset applied to scheduled triggers (doc/01 §6.2.2). */
  scheduledInputs?: Record<string, unknown> | null
}

export interface TaskScheduleDeleteResult {
  revision: number
  registrationId: string
  deleted: boolean
}

export interface TaskPolicySnapshot {
  revision: number
  registrationId: string
  policy: TaskPolicyDto
}

export interface ServicePolicySnapshot {
  revision: number
  registrationId: string
  policy: ServicePolicyDto
}

// ---------------------------------------------------------------------------
// Command request / response DTOs
// ---------------------------------------------------------------------------

export interface RegistrationConflict {
  registrationId: string
  manifestId: string
  path: string
}

/** Preview returned by `precheckRegistration` (no raw manifest snapshot). */
export interface PrecheckResult {
  canonicalPath: string
  manifestId: string
  name: string
  version: string
  kind: RegistrationKind
  protocolVersion: string
  negotiatedCore: string
  capabilities: string[]
  missingOptional: string[]
  packageFingerprint: string
  requiresTrustConfirmation: boolean
  pathConflict: RegistrationConflict | null
  manifestIdConflict: RegistrationConflict | null
}

export interface RegisterPackageRequest {
  directory: string
  displayName?: string | null
  trustConfirmed?: boolean
  taskPolicy?: TaskPolicyInput | null
  servicePolicy?: ServicePolicyInput | null
}

export interface RegisterPackageResult {
  registrationId: string
  manifestId: string
  name: string
  version: string | null
  kind: RegistrationKind
  path: string
  protocolVersion: number | null
  trusted: boolean
  autoStart: boolean
  available: boolean
  packageGeneration: number
  packageFingerprint: string | null
  negotiationSummary: string | null
  authorizationRevision: number
  kvVersion: number
  taskDefinitionId: string | null
  serviceDefinitionId: string | null
  revision: number
}

export interface RequestReceipt {
  requestId: string
  outcome: RequestOutcome
  executionId?: string
}

export interface RequestView {
  requestId: string
  registrationId: string
  status: RequestStatus
  createdAt: string
  updatedAt: string
  executionId?: string
  reason?: RequestReason
}

export interface ExecutionSnapshot {
  requestId: string
  executionId: string
  registrationId: string
  revision: number
  status: ExecutionState
  attempt: number
  runId: string | null
  startedAt: string | null
  finishedAt: string | null
  nextRetryAt: string | null
  exitCode: number | null
  stage: StageInfo | null
  progress: ProgressInfo | null
}

/** Result of service start/stop/restart; re-read `getServiceDetail` for authority. */
export interface ServiceActionSnapshot {
  revision: number
  registrationId: string
  state: ServiceState
  sessionId: string | null
  recoveryChainId: string | null
  restartAttempt: number
  restartBudgetUsed: number
  remainingRestarts: number
  pid: number | null
  readyUrl: string | null
  readyMessage: string | null
  readyLinks: ReadyLink[]
  nextRestartAt: string | null
  stopRequested: boolean
}

// ---------------------------------------------------------------------------
// History & managed log DTOs
// ---------------------------------------------------------------------------

export type LogPageDirection = G.LogPageDirection
export type LogStream = G.LogStream
export type LoggingState = G.LoggingState
export interface RequestHistoryQuery {
  status?: RequestStatus | null
  /** Cursor: only requests with `rowid < beforeId` are returned. */
  beforeId?: number | null
  limit?: number | null
}

export interface RequestHistoryAttempt {
  runId: string
  attemptNo: number
  state: AttemptState
  exitCode: number | null
  failureReason: FailureReason | null
  startedAt: string | null
  finishedAt: string | null
  durationMs: number | null
  summary: string | null
  resultsTruncated: boolean
  logAvailable: boolean
}

export interface RequestHistoryExecution {
  executionId: string
  state: ExecutionState
  attemptCount: number
  startedAt: string | null
  finishedAt: string | null
  nextRetryAt: string | null
  exitCode: number | null
  failureReason: FailureReason | null
  summary: string | null
  durationMs: number | null
  attempts: RequestHistoryAttempt[]
}

export interface RequestHistoryItem {
  requestId: string
  registrationId: string
  triggerType: string
  principalType: string
  principalId: string
  scheduledAt: string | null
  inputsSummary: string | null
  outcome: RequestOutcome
  status: RequestStatus
  reason: RequestReason | null
  createdAt: string
  updatedAt: string
  execution: RequestHistoryExecution | null
}

export interface RequestHistoryPage {
  revision: number
  items: RequestHistoryItem[]
  nextCursor: number | null
}

export interface ExecutionHistoryQuery {
  state?: ExecutionState | null
  /** Cursor: only executions with `rowid < beforeId` are returned. */
  beforeId?: number | null
  limit?: number | null
}

export interface ExecutionHistoryItem {
  executionId: string
  requestId: string
  registrationId: string
  taskName: string
  state: ExecutionState
  attemptCount: number
  runId: string | null
  triggerType: string
  principalType: string
  principalId: string
  inputsSummary: string | null
  startedAt: string | null
  finishedAt: string | null
  nextRetryAt: string | null
  exitCode: number | null
  failureReason: FailureReason | null
  summary: string | null
  durationMs: number | null
}

export interface ExecutionHistoryPage {
  revision: number
  items: ExecutionHistoryItem[]
  nextCursor: number | null
}

export interface ServiceSessionHistoryQuery {
  state?: ServiceState | null
  /** Cursor: only sessions with `rowid < beforeId` are returned. */
  beforeId?: number | null
  limit?: number | null
}

export interface ServiceSessionHistoryItem {
  sessionId: string
  serviceDefinitionId: string
  registrationId: string
  state: ServiceState
  triggerType: string
  callerId: string | null
  pid: number | null
  startedAt: string | null
  readyAt: string | null
  finishedAt: string | null
  durationMs: number | null
  exitCode: number | null
  summary: string | null
  recoveryChainId: string | null
  restartAttempt: number
  readyUrl: string | null
  readyMessage: string | null
  readyLinks: ReadyLink[]
  logAvailable: boolean
}

export interface ServiceSessionHistoryPage {
  revision: number
  items: ServiceSessionHistoryItem[]
  nextCursor: number | null
}

export interface ServiceSessionDetail {
  revision: number
  session: ServiceSessionHistoryItem
  structuredEvents: StructuredEventDto[]
}

export interface LogPageQuery {
  stream?: LogStream | null
  /** Cursor: read lines that end at or before this byte offset (default file end). */
  beforeOffset?: number | null
  limit?: number | null
}

export interface LogTailQuery {
  stream?: LogStream | null
  /** Cursor: read lines starting at or after this byte offset (default 0). */
  afterOffset?: number | null
  limit?: number | null
}

export interface LogEntryDto {
  /** Stable line identity: the line's starting byte offset. */
  seq: number
  /** The line's starting byte offset in the log file. */
  offset: number
  stream: LogStream
  text: string
  timestamp: string | null
  lineTruncated: boolean
}

export interface LogPage {
  direction: LogPageDirection
  entries: LogEntryDto[]
  byteCursor: number
  nextCursor: number | null
  eof: boolean
  logAvailable: boolean
  loggingState: LoggingState
  degradedReason: string | null
  truncated: boolean
  truncatedAt: string | null
  totalBytes: number
  byteLimit: number
  summary: string | null
}

// ---------------------------------------------------------------------------
// Plugin hosting DTOs (doc/02 §6.10, §14.5; doc/03 §26–30)
// ---------------------------------------------------------------------------

export type PluginSlotKind = G.PluginSlotKind
export type PluginSlotTarget = G.SlotTargetView

export interface PluginContributionSlot {
  id: string
  title?: string
  label?: string
  icon?: string
  order?: number
  size?: string
  renderer?: string
  source?: string
  entry?: string
  actionId?: string
  refreshSeconds?: number
  path?: string
  kind?: string
  viewId?: string
  target?: PluginSlotTarget
}

export type PluginThemeSpec = G.ThemeSpecView

export interface PluginContributions {
  uiRoot?: string
  sidebarPages: PluginContributionSlot[]
  dashboardWidgets: PluginContributionSlot[]
  detailTabs: PluginContributionSlot[]
  detailActions: PluginContributionSlot[]
  themes: PluginThemeSpec[]
}

export type PluginThemeContrastCheck = G.ThemeContrastCheck

export type PluginThemeDiagnostics = G.ThemeDiagnostics

export interface PluginThemeSummary {
  id: string
  globalId: string
  name: string
  appearance: string
  extends: string
  file: string
  enabled: boolean
  diagnostics: PluginThemeDiagnostics
}

export interface PluginEnabledSlots {
  sidebarPages: Record<string, boolean>
  dashboardWidgets: Record<string, boolean>
  detailTabs: Record<string, boolean>
  detailActions: Record<string, boolean>
  themes: Record<string, boolean>
}

export type PluginAuthorizedTarget = G.AuthorizedTarget

export type PluginKvUsage = G.KvUsage

export type PluginResolvedMedia = G.MediaResolution

export interface PluginNotificationPayload {
  level: 'info' | 'warning' | 'error'
  title: string
  message: string
}

export interface PluginAiModel {
  alias: string
  label?: string
}

export interface PluginAiModels {
  defaultModel: string | null
  models: PluginAiModel[]
}

export interface PluginAiMessage {
  role: 'system' | 'user' | 'assistant'
  content: string
}

export interface PluginAiChatRequest {
  model?: string
  messages: PluginAiMessage[]
  temperature?: number
  max_tokens?: number
}

export interface PluginAiUsage {
  promptTokens: number
  completionTokens: number
  totalTokens: number
}

export interface PluginAiChatResponse {
  id: string
  model: string
  content: string
  finishReason: string | null
  usage?: PluginAiUsage
}

export interface PluginAiStreamChunk {
  delta: string
  finishReason?: string | null
}

/** Host-buffered stream result; FrameBridge replays chunks over the private MessagePort. */
export interface PluginAiStreamResult {
  chunks: PluginAiStreamChunk[]
  response: PluginAiChatResponse
}

export type PluginCapabilityGrants = G.CapabilityGrants

export interface PluginCapabilityTarget {
  registrationId: string
  manifestId: string
  name: string
  kind: string
  status: string
  grants: PluginCapabilityGrants
}

export interface PluginCapabilityRunOutcome {
  requestId: string
  outcome: 'started' | 'queued' | 'skipped'
  executionId?: string
}

export interface PluginCapabilityExecutionResultPage {
  executionId: string
  runId: string | null
  items: unknown[]
  nextCursor: string | null
  truncated: boolean
}

export interface PluginCapabilityArtifact {
  artifactId: string
  kind: string
  label?: string
  description?: string
  available: boolean
}

export interface PluginCapabilityArtifactPage {
  executionId: string
  runId: string | null
  items: PluginCapabilityArtifact[]
  nextCursor: string | null
  truncated: boolean
}

export interface PluginCapabilityServiceStatus {
  registrationId: string
  manifestId: string
  name: string
  kind: string
  state: string
  sessionId: string | null
  readyUrl: string | null
}

export type PluginServiceDependencyView = G.PluginServiceDependency

export type PluginServiceDependency = G.ServiceDependencyView

export interface PluginPackageDetail {
  registrationId: string
  manifestId: string
  name: string
  version: string | null
  kind: string
  path: string
  trusted: boolean
  available: boolean
  packageGeneration: number
  authorizationRevision: number
  kvVersion: number
  kvUsage: PluginKvUsage
  contributions: PluginContributions
  declaredPermissions: string[]
  permissions: string[]
  enabledSlots: PluginEnabledSlots
  widgetOrder: string[]
  authorizedTargets: PluginAuthorizedTarget[]
  allowedMediaRoots: string[]
  devUiUrl: string | null
  actionConcurrencyLimit: number | null
  effectiveActionConcurrencyLimit: number
  actionIds: string[]
  serviceDependencies: PluginServiceDependency[]
  themes: PluginThemeSummary[]
  updatedAt: string
}

export interface PluginReloadRequest {
  registrationId: string
  trustConfirmed?: boolean
  approveAuthorizationChanges?: boolean
  clearKvOnDowngrade?: boolean
}

export type PluginSlotRef = G.SlotRef

export interface PluginAuthorizationDiff {
  addedPermissions: string[]
  removedPermissions: string[]
  addedSlots: PluginSlotRef[]
  removedSlots: PluginSlotRef[]
  addedActions: string[]
  removedActions: string[]
  addedTargets: PluginAuthorizedTarget[]
  removedTargets: PluginAuthorizedTarget[]
  addedServiceDependencies: string[]
  removedServiceDependencies: string[]
}

export type PluginKvMigrationPlan = G.KvMigrationPlan

export interface PluginReloadOutcome {
  registrationId: string
  manifestId: string
  version: string | null
  packageGeneration: number
  kvVersion: number
  authorizationRevision: number
  authorizationDiff: PluginAuthorizationDiff
  permissions: string[]
  enabledSlots: PluginEnabledSlots
  authorizedTargets: PluginAuthorizedTarget[]
  kvMigration: PluginKvMigrationPlan | null
  removedServiceBindings: number
  warnings: string[]
  reloaded: boolean
}

export type PluginActionState = G.PluginActionState
export interface PluginActionResultSummary {
  runId: string
  exitCode: number | null
  timedOut: boolean
  cancelled: boolean
  results: unknown[]
  uiBlocks: unknown[]
  artifacts: unknown[]
  links: unknown[]
  warnings: string[]
}

export interface PluginActionRunView {
  id: string
  registrationId: string
  actionId: string
  slot: string
  targetRegistrationId: string | null
  payloadKeys: string[]
  packageGeneration: number
  state: PluginActionState
  exitCode: number | null
  timedOut: boolean
  cancelled: boolean
  result: PluginActionResultSummary | null
  logPath: string | null
  startedAt: string
  finishedAt: string | null
  durationMs: number | null
}

export interface StartPluginActionRequest {
  registrationId: string
  actionId: string
  slot: string
  payload: Record<string, unknown>
  targetRegistrationId?: string | null
}

export interface PluginThemeCatalogEntry {
  id: string
  name: string
  appearance: string
  extends: string | null
  source: string
  pluginRegistrationId: string | null
  pluginManifestId: string | null
  tokens: Record<string, string>
  warnings: string[]
  contrast: PluginThemeContrastCheck[]
}

export interface PluginThemeCatalog {
  themes: PluginThemeCatalogEntry[]
  warnings: string[]
}

export interface PluginContributionTab {
  pluginRegistrationId: string
  pluginManifestId: string
  pluginName: string
  slotId: string
  title: string
  renderer: string | null
  source: string | null
  entry: string | null
  actionId: string | null
  targetManifestId: string
  targetKind: string
}

export interface PluginContributionAction {
  pluginRegistrationId: string
  pluginManifestId: string
  pluginName: string
  slotId: string
  label: string
  kind: string | null
  actionId: string | null
  viewId: string | null
}

export interface PluginContributionsForTarget {
  tabs: PluginContributionTab[]
  actions: PluginContributionAction[]
}

export type ServiceDependencyState = G.ServiceDependencyState
export interface ServiceBindingView {
  id: string | null
  pluginRegistrationId: string
  serviceRegistrationId: string | null
  serviceManifestId: string
  declaredFingerprint: string | null
  minVersion: string | null
  maxVersionExclusive: string | null
  state: ServiceDependencyState
  serviceVersion: string | null
  sessionId: string | null
  url: string | null
  shared: boolean
  otherPluginRegistrationIds: string[]
  createdAt: string | null
  updatedAt: string | null
}

export type BoundServiceAction = G.BoundServiceAction
export interface ArchiveRegistrationResult {
  registrationId: string
  clearKv: boolean
  revision: number
}

// ---------------------------------------------------------------------------
// Typed command bindings
// ---------------------------------------------------------------------------

export const IPC_COMMANDS = {
  getShellNavigation: 'get_shell_navigation',
  getDashboard: 'get_dashboard',
  getActivityPage: 'get_activity_page',
  getArchivedRegistrationDetail: 'get_archived_registration_detail',
  getTaskDetail: 'get_task_detail',
  getServiceDetail: 'get_service_detail',
  getExecutionDetail: 'get_execution_detail',
  getAppearanceSettings: 'get_appearance_settings',
  searchShell: 'search_shell',
  getNotificationPage: 'get_notifications',
  listNotificationChannels: 'list_notification_channels',
  createNotificationChannel: 'create_notification_channel',
  updateNotificationChannel: 'update_notification_channel',
  deleteNotificationChannel: 'delete_notification_channel',
  testNotificationChannel: 'test_notification_channel',
  listNotificationRoutes: 'list_notification_routes',
  createNotificationRoute: 'create_notification_route',
  updateNotificationRoute: 'update_notification_route',
  deleteNotificationRoute: 'delete_notification_route',
  getNotificationDeliveries: 'get_notification_deliveries',
  getQuietHours: 'get_quiet_hours',
  updateQuietHours: 'update_quiet_hours',
  getGatewaySettings: 'get_gateway_settings',
  updateGatewaySettings: 'update_gateway_settings',
  getGatewayStatus: 'get_gateway_status',
  getGatewayUsageSummary: 'get_gateway_usage_summary',
  startGateway: 'start_gateway',
  stopGateway: 'stop_gateway',
  listAiProviders: 'list_ai_providers',
  getAiProvider: 'get_ai_provider',
  createAiProvider: 'create_ai_provider',
  updateAiProvider: 'update_ai_provider',
  deleteAiProvider: 'delete_ai_provider',
  testAiProvider: 'test_ai_provider',
  listAiModelRoutes: 'list_ai_model_routes',
  getAiModelRoute: 'get_ai_model_route',
  createAiModelRoute: 'create_ai_model_route',
  updateAiModelRoute: 'update_ai_model_route',
  deleteAiModelRoute: 'delete_ai_model_route',
  getScriptAiPolicy: 'get_script_ai_policy',
  saveScriptAiPolicy: 'save_script_ai_policy',
  deleteScriptAiPolicy: 'delete_script_ai_policy',
  listExternalCallers: 'list_external_callers',
  getExternalCaller: 'get_external_caller',
  createExternalCaller: 'create_external_caller',
  updateExternalCaller: 'update_external_caller',
  deleteExternalCaller: 'delete_external_caller',
  setExternalCallerEnabled: 'set_external_caller_enabled',
  rotateExternalCallerToken: 'rotate_external_caller_token',
  revokeExternalCallerToken: 'revoke_external_caller_token',
  listCallerScriptPermissions: 'list_caller_script_permissions',
  setCallerScriptPermission: 'set_caller_script_permission',
  deleteCallerScriptPermission: 'delete_caller_script_permission',
  getGatewayAudit: 'get_gateway_audit',
  exportConfig: 'export_config',
  previewConfigImport: 'preview_config_import',
  applyConfigImport: 'apply_config_import',
  previewTaskSchedule: 'preview_task_schedule',
  getTaskSchedule: 'get_task_schedule',
  saveTaskSchedule: 'save_task_schedule',
  setTaskScheduleEnabled: 'set_task_schedule_enabled',
  deleteTaskSchedule: 'delete_task_schedule',
  updateTaskPolicy: 'update_task_policy',
  updateServicePolicy: 'update_service_policy',
  updateAppearanceSettings: 'update_appearance_settings',
  markNotificationsRead: 'mark_notifications_read',
  markNotificationIdsRead: 'mark_notification_ids_read',
  precheckRegistration: 'precheck_registration',
  registerPackage: 'register_package',
  archiveRegistration: 'archive_registration',
  getPluginPackageDetail: 'get_plugin_package_detail',
  resolvePluginMedia: 'resolve_plugin_media',
  resolvePluginMediaArtifact: 'resolve_plugin_media_artifact',
  setPluginSlotEnabled: 'set_plugin_slot_enabled',
  setPluginWidgetOrder: 'set_plugin_widget_order',
  setPluginPermissions: 'set_plugin_permissions',
  setPluginAuthorizedTargets: 'set_plugin_authorized_targets',
  setPluginMediaRoots: 'set_plugin_media_roots',
  setPluginDevUiUrl: 'set_plugin_dev_ui_url',
  setPluginActionConcurrency: 'set_plugin_action_concurrency',
  reloadPlugin: 'reload_plugin',
  listPluginActionRuns: 'list_plugin_action_runs',
  startPluginAction: 'start_plugin_action',
  cancelPluginAction: 'cancel_plugin_action',
  getPluginKv: 'get_plugin_kv',
  setPluginKv: 'set_plugin_kv',
  deletePluginKv: 'delete_plugin_kv',
  listPluginKvKeys: 'list_plugin_kv_keys',
  sendPluginNotification: 'send_plugin_notification',
  openPluginExternalUrl: 'open_plugin_external_url',
  revealPluginPath: 'reveal_plugin_path',
  pluginAiModels: 'plugin_ai_models',
  pluginAiChat: 'plugin_ai_chat',
  pluginAiChatStream: 'plugin_ai_chat_stream',
  abortPluginAiStream: 'abort_plugin_ai_stream',
  listPluginCapabilityTargets: 'list_plugin_capability_targets',
  getPluginCapabilityTaskStatus: 'get_plugin_capability_task_status',
  runPluginCapabilityTask: 'run_plugin_capability_task',
  getPluginCapabilityRequest: 'get_plugin_capability_request',
  cancelPluginCapabilityRequest: 'cancel_plugin_capability_request',
  getPluginCapabilityExecution: 'get_plugin_capability_execution',
  getPluginCapabilityExecutionResult: 'get_plugin_capability_execution_result',
  getPluginCapabilityArtifacts: 'get_plugin_capability_artifacts',
  stopPluginCapabilityExecution: 'stop_plugin_capability_execution',
  getPluginCapabilityServiceStatus: 'get_plugin_capability_service_status',
  getPluginCapabilityServiceDependency: 'get_plugin_capability_service_dependency',
  startPluginCapabilityService: 'start_plugin_capability_service',
  restartPluginCapabilityService: 'restart_plugin_capability_service',
  stopPluginCapabilityService: 'stop_plugin_capability_service',
  getPluginKvUsage: 'get_plugin_kv_usage',
  clearPluginKv: 'clear_plugin_kv',
  getPluginThemeCatalog: 'get_plugin_theme_catalog',
  getPluginContributions: 'get_plugin_contributions',
  listPluginServiceDependencies: 'list_plugin_service_dependencies',
  bindPluginService: 'bind_plugin_service',
  unbindPluginService: 'unbind_plugin_service',
  controlPluginService: 'control_plugin_service',
  runTask: 'run_task',
  stopExecution: 'stop_execution',
  stopTaskExecutions: 'stop_task_executions',
  cancelQueuedRequest: 'cancel_queued_request',
  startService: 'start_service',
  stopService: 'stop_service',
  restartService: 'restart_service',
  getTaskRequestHistory: 'get_task_request_history',
  getRequestDetail: 'get_request_detail',
  getExecutionHistory: 'get_execution_history',
  getServiceSessionHistory: 'get_service_session_history',
  getServiceSessionDetail: 'get_service_session_detail',
  getRunLogPage: 'get_run_log_page',
  tailRunLog: 'tail_run_log',
  getServiceLogPage: 'get_service_log_page',
  tailServiceLog: 'tail_service_log',
} as const

export type IpcCommandName = (typeof IPC_COMMANDS)[keyof typeof IPC_COMMANDS]

// -- Reads ----------------------------------------------------------------

export function getShellNavigation(): Promise<ShellNavigationSnapshot> {
  return call<ShellNavigationSnapshot>(IPC_COMMANDS.getShellNavigation)
}

export function getDashboard(): Promise<DashboardSnapshot> {
  return call<DashboardSnapshot>(IPC_COMMANDS.getDashboard)
}

export function getActivityPage(query: ActivityQuery = {}): Promise<ActivityPage> {
  return unwrap(commands.getActivityPage(query as any))
}

export function getArchivedRegistrationDetail(
  registrationId: string,
  activityCursor?: number | null,
  activityLimit?: number | null,
): Promise<ArchivedRegistrationDetail> {
  return unwrap(commands.getArchivedRegistrationDetail(registrationId, activityCursor ?? null, activityLimit ?? null))
}

export function getTaskDetail(registrationId: string): Promise<TaskDetail> {
  return unwrap(commands.getTaskDetail(registrationId))
}

export function getServiceDetail(registrationId: string): Promise<ServiceDetail> {
  return unwrap(commands.getServiceDetail(registrationId))
}

export function getExecutionDetail(executionId: string): Promise<ExecutionDetail> {
  return unwrap(commands.getExecutionDetail(executionId))
}

export function getAppearanceSettings(): Promise<AppearanceSettings> {
  return call<AppearanceSettings>(IPC_COMMANDS.getAppearanceSettings)
}

export function searchShell(
  query: string,
  limit?: number | null,
): Promise<ShellSearchResponse> {
  return unwrap(commands.searchShell(query, limit ?? null))
}

export function getNotificationPage(query: NotificationQuery = {}): Promise<NotificationPage> {
  return unwrap(commands.getNotifications(query as any))
}

// -- Multi-channel notification routing ------------------------------------

export function listNotificationChannels(): Promise<NotificationChannelView[]> {
  return call<NotificationChannelView[]>(IPC_COMMANDS.listNotificationChannels)
}

export function createNotificationChannel(
  input: NotificationChannelInput,
): Promise<NotificationChannelView> {
  return unwrap(commands.createNotificationChannel(input as any))
}

export function updateNotificationChannel(
  channelId: string,
  input: NotificationChannelInput,
): Promise<NotificationChannelView> {
  return unwrap(commands.updateNotificationChannel(channelId, input as any))
}

export function deleteNotificationChannel(channelId: string): Promise<void> {
  return unwrap(commands.deleteNotificationChannel(channelId))
}

export function testNotificationChannel(channelId: string): Promise<NotificationTestResult> {
  return unwrap(commands.testNotificationChannel(channelId))
}

export function listNotificationRoutes(): Promise<NotificationRoute[]> {
  return call<NotificationRoute[]>(IPC_COMMANDS.listNotificationRoutes)
}

export function createNotificationRoute(
  input: NotificationRouteInput,
): Promise<NotificationRoute> {
  return unwrap(commands.createNotificationRoute(input))
}

export function updateNotificationRoute(
  routeId: string,
  input: NotificationRouteInput,
): Promise<NotificationRoute> {
  return unwrap(commands.updateNotificationRoute(routeId, input))
}

export function deleteNotificationRoute(routeId: string): Promise<void> {
  return unwrap(commands.deleteNotificationRoute(routeId))
}

export function getNotificationDeliveries(
  query: NotificationDeliveryQuery = {},
): Promise<NotificationDeliveryRecord[]> {
  return unwrap(commands.getNotificationDeliveries(query))
}

export function getQuietHours(): Promise<QuietHours> {
  return call<QuietHours>(IPC_COMMANDS.getQuietHours)
}

export function updateQuietHours(quietHours: QuietHours): Promise<QuietHours> {
  return unwrap(commands.updateQuietHours(quietHours))
}

// -- AI gateway configuration / governance ---------------------------------

export function getGatewaySettings(): Promise<GatewaySettings> {
  return call<GatewaySettings>(IPC_COMMANDS.getGatewaySettings)
}

export function updateGatewaySettings(settings: GatewaySettings): Promise<GatewaySettings> {
  return unwrap(commands.updateGatewaySettings(settings))
}

export function getGatewayStatus(): Promise<GatewayStatus> {
  return call<GatewayStatus>(IPC_COMMANDS.getGatewayStatus)
}

export function getGatewayUsageSummary(): Promise<GatewayUsageSummary> {
  return call<GatewayUsageSummary>(IPC_COMMANDS.getGatewayUsageSummary)
}

export function startGateway(): Promise<GatewayStatus> {
  return call<GatewayStatus>(IPC_COMMANDS.startGateway)
}

export function stopGateway(): Promise<GatewayStatus> {
  return call<GatewayStatus>(IPC_COMMANDS.stopGateway)
}

export function listAiProviders(): Promise<AiProviderView[]> {
  return call<AiProviderView[]>(IPC_COMMANDS.listAiProviders)
}

export function getAiProvider(providerId: string): Promise<AiProviderView> {
  return unwrap(commands.getAiProvider(providerId))
}

export function createAiProvider(input: AiProviderInput): Promise<AiProviderView> {
  return unwrap(commands.createAiProvider(input))
}

export function updateAiProvider(
  providerId: string,
  input: AiProviderInput,
): Promise<AiProviderView> {
  return unwrap(commands.updateAiProvider(providerId, input))
}

export function deleteAiProvider(providerId: string): Promise<void> {
  return unwrap(commands.deleteAiProvider(providerId))
}

export function testAiProvider(providerId: string): Promise<ProviderTestResult> {
  return unwrap(commands.testAiProvider(providerId))
}

export function listAiModelRoutes(): Promise<ModelRouteView[]> {
  return call<ModelRouteView[]>(IPC_COMMANDS.listAiModelRoutes)
}

export function getAiModelRoute(routeId: string): Promise<ModelRouteView> {
  return unwrap(commands.getAiModelRoute(routeId))
}

export function createAiModelRoute(input: ModelRouteInput): Promise<ModelRouteView> {
  return unwrap(commands.createAiModelRoute(input))
}

export function updateAiModelRoute(
  routeId: string,
  input: ModelRouteInput,
): Promise<ModelRouteView> {
  return unwrap(commands.updateAiModelRoute(routeId, input))
}

export function deleteAiModelRoute(routeId: string): Promise<void> {
  return unwrap(commands.deleteAiModelRoute(routeId))
}

export function getScriptAiPolicy(registrationId: string): Promise<ScriptAiPolicy | null> {
  return unwrap(commands.getScriptAiPolicy(registrationId))
}

export function saveScriptAiPolicy(policy: ScriptAiPolicy): Promise<ScriptAiPolicy> {
  return unwrap(commands.saveScriptAiPolicy(policy))
}

export function deleteScriptAiPolicy(registrationId: string): Promise<void> {
  return unwrap(commands.deleteScriptAiPolicy(registrationId))
}

export function listExternalCallers(): Promise<ExternalCallerView[]> {
  return call<ExternalCallerView[]>(IPC_COMMANDS.listExternalCallers)
}

export function getExternalCaller(callerId: string): Promise<ExternalCallerView> {
  return unwrap(commands.getExternalCaller(callerId))
}

export function createExternalCaller(
  input: ExternalCallerInput,
): Promise<CreatedExternalCaller> {
  return unwrap(commands.createExternalCaller(input))
}

export function updateExternalCaller(
  callerId: string,
  input: ExternalCallerInput,
): Promise<ExternalCallerView> {
  return unwrap(commands.updateExternalCaller(callerId, input))
}

export function deleteExternalCaller(callerId: string): Promise<void> {
  return unwrap(commands.deleteExternalCaller(callerId))
}

export function setExternalCallerEnabled(
  callerId: string,
  enabled: boolean,
): Promise<ExternalCallerView> {
  return unwrap(commands.setExternalCallerEnabled(callerId, enabled))
}

export function rotateExternalCallerToken(
  callerId: string,
): Promise<CreatedExternalCaller> {
  return unwrap(commands.rotateExternalCallerToken(callerId))
}

export function revokeExternalCallerToken(callerId: string): Promise<ExternalCallerView> {
  return unwrap(commands.revokeExternalCallerToken(callerId))
}

export function listCallerScriptPermissions(
  principalType: PrincipalType,
  principalId: string,
): Promise<CallerScriptPermission[]> {
  return unwrap(commands.listCallerScriptPermissions(principalType, principalId))
}

export function setCallerScriptPermission(
  input: CallerScriptPermissionInput,
): Promise<CallerScriptPermission> {
  return unwrap(commands.setCallerScriptPermission(input))
}

export function deleteCallerScriptPermission(
  principalType: PrincipalType,
  principalId: string,
  registrationId: string,
): Promise<void> {
  return unwrap(commands.deleteCallerScriptPermission(principalType, principalId, registrationId))
}

export function getGatewayAudit(query: GatewayAuditQuery = {}): Promise<GatewayAuditRecord[]> {
  return unwrap(commands.getGatewayAudit(query))
}

// -- Config export / import -----------------------------------------------

export function exportConfig(): Promise<ConfigExportDocument> {
  return call<ConfigExportDocument>(IPC_COMMANDS.exportConfig)
}

export function previewConfigImport(content: string): Promise<ConfigImportPreview> {
  return unwrap(commands.previewConfigImport(content))
}

export function applyConfigImport(request: ConfigImportApplyRequest): Promise<ConfigImportResult> {
  return unwrap(commands.applyConfigImport(request))
}

// -- Task schedules / policies --------------------------------------------

export function previewTaskSchedule(
  spec: ScheduleSpec,
  count?: number | null,
): Promise<TaskSchedulePreview> {
  return unwrap(commands.previewTaskSchedule(spec as any, count ?? null))
}

export function getTaskSchedule(registrationId: string): Promise<TaskScheduleSnapshot | null> {
  return unwrap(commands.getTaskSchedule(registrationId))
}

export function saveTaskSchedule(
  registrationId: string,
  spec: ScheduleSpec,
  enabled?: boolean | null,
  scheduledInputs?: Record<string, unknown> | null,
): Promise<TaskScheduleSnapshot> {
  return unwrap(commands.saveTaskSchedule(registrationId, spec as any, enabled ?? null, (scheduledInputs ?? null) as any))
}

export function setTaskScheduleEnabled(
  registrationId: string,
  enabled: boolean,
): Promise<TaskScheduleSnapshot> {
  return unwrap(commands.setTaskScheduleEnabled(registrationId, enabled))
}

export function deleteTaskSchedule(registrationId: string): Promise<TaskScheduleDeleteResult> {
  return unwrap(commands.deleteTaskSchedule(registrationId))
}

export function updateTaskPolicy(
  registrationId: string,
  policy: TaskPolicyDto,
): Promise<TaskPolicySnapshot> {
  return unwrap(commands.updateTaskPolicy(registrationId, policy))
}

export function updateServicePolicy(
  registrationId: string,
  policy: ServicePolicyDto,
): Promise<ServicePolicySnapshot> {
  return unwrap(commands.updateServicePolicy(registrationId, policy))
}

// -- Appearance / notifications / registration ---------------------------

export function updateAppearanceSettings(
  request: UpdateAppearanceSettingsRequest,
): Promise<AppearanceSettings> {
  return unwrap(commands.updateAppearanceSettings(request as any))
}

export function markNotificationsRead(
  throughActivityId?: number | null,
): Promise<NotificationReadState> {
  return unwrap(commands.markNotificationsRead(throughActivityId ?? null))
}

export function markNotificationIdsRead(ids: readonly number[]): Promise<NotificationReadState> {
  return unwrap(commands.markNotificationIdsRead([...ids]))
}

export function precheckRegistration(directory: string): Promise<PrecheckResult> {
  return unwrap(commands.precheckRegistration(directory))
}

export function registerPackage(
  request: RegisterPackageRequest,
): Promise<RegisterPackageResult> {
  return unwrap(commands.registerPackage(request as any))
}

export function archiveRegistration(
  registrationId: string,
  clearKv = false,
): Promise<ArchiveRegistrationResult> {
  return unwrap(commands.archiveRegistration(registrationId, clearKv))
}

// -- Plugin hosting --------------------------------------------------------

export function getPluginPackageDetail(
  registrationId: string,
): Promise<PluginPackageDetail> {
  return unwrap(commands.getPluginPackageDetail(registrationId))
}

export function resolvePluginMedia(
  registrationId: string,
  localPath: string,
): Promise<PluginResolvedMedia> {
  return unwrap(commands.resolvePluginMedia(registrationId, localPath))
}

export function resolvePluginMediaArtifact(
  registrationId: string,
  executionId: string,
  artifactId: string,
): Promise<PluginResolvedMedia> {
  return unwrap(commands.resolvePluginMediaArtifact(registrationId, executionId, artifactId))
}

export function setPluginSlotEnabled(
  registrationId: string,
  slot: PluginSlotKind,
  slotId: string,
  enabled: boolean,
): Promise<PluginPackageDetail> {
  return unwrap(commands.setPluginSlotEnabled(registrationId, slot, slotId, enabled))
}

export function setPluginWidgetOrder(
  registrationId: string,
  order: readonly string[],
): Promise<PluginPackageDetail> {
  return unwrap(commands.setPluginWidgetOrder(registrationId, [...order]))
}

export function setPluginPermissions(
  registrationId: string,
  permissions: readonly string[],
  confirmed = false,
): Promise<PluginPackageDetail> {
  return unwrap(commands.setPluginPermissions(registrationId, [...permissions], confirmed))
}

export function setPluginAuthorizedTargets(
  registrationId: string,
  targets: readonly PluginAuthorizedTarget[],
): Promise<PluginPackageDetail> {
  return unwrap(commands.setPluginAuthorizedTargets(registrationId, [...targets]))
}

export function setPluginMediaRoots(
  registrationId: string,
  roots: readonly string[],
): Promise<PluginPackageDetail> {
  return unwrap(commands.setPluginMediaRoots(registrationId, [...roots]))
}

export function setPluginDevUiUrl(
  registrationId: string,
  devUiUrl: string | null,
): Promise<PluginPackageDetail> {
  return unwrap(commands.setPluginDevUiUrl(registrationId, devUiUrl))
}

export function setPluginActionConcurrency(
  registrationId: string,
  limit: number | null,
): Promise<PluginPackageDetail> {
  return unwrap(commands.setPluginActionConcurrency(registrationId, limit))
}

export function reloadPlugin(request: PluginReloadRequest): Promise<PluginReloadOutcome> {
  return unwrap(commands.reloadPlugin(request))
}

export function listPluginActionRuns(
  registrationId: string,
  limit?: number | null,
): Promise<PluginActionRunView[]> {
  return unwrap(commands.listPluginActionRuns(registrationId, limit ?? null))
}

export function startPluginAction(
  request: StartPluginActionRequest,
): Promise<PluginActionRunView> {
  return unwrap(commands.startPluginAction(request as any))
}

export function cancelPluginAction(runId: string): Promise<PluginActionRunView> {
  return unwrap(commands.cancelPluginAction(runId))
}

export function getPluginKv(
  registrationId: string,
  key: string,
): Promise<unknown | null> {
  return unwrap(commands.getPluginKv(registrationId, key))
}

export function setPluginKv(
  registrationId: string,
  key: string,
  value: unknown,
): Promise<void> {
  return unwrap(commands.setPluginKv(registrationId, key, value as any))
}

export function deletePluginKv(registrationId: string, key: string): Promise<void> {
  return unwrap(commands.deletePluginKv(registrationId, key))
}

export function listPluginKvKeys(registrationId: string): Promise<string[]> {
  return unwrap(commands.listPluginKvKeys(registrationId))
}

export function sendPluginNotification(
  registrationId: string,
  payload: PluginNotificationPayload,
): Promise<void> {
  return unwrap(commands.sendPluginNotification(registrationId, payload))
}

export function openPluginExternalUrl(
  registrationId: string,
  url: string,
): Promise<void> {
  return unwrap(commands.openPluginExternalUrl(registrationId, url))
}

export function revealPluginPath(
  registrationId: string,
  localPath: string,
): Promise<void> {
  return unwrap(commands.revealPluginPath(registrationId, localPath))
}

export function pluginAiModels(registrationId: string): Promise<PluginAiModels> {
  return unwrap(commands.pluginAiModels(registrationId))
}

export function pluginAiChat(
  registrationId: string,
  request: PluginAiChatRequest,
): Promise<PluginAiChatResponse> {
  return unwrap(commands.pluginAiChat(registrationId, request as any))
}

export function pluginAiChatStream(
  registrationId: string,
  request: PluginAiChatRequest,
): Promise<PluginAiStreamResult> {
  return unwrap(commands.pluginAiChatStream(registrationId, request as any))
}

export function abortPluginAiStream(
  registrationId: string,
  streamId: string,
): Promise<void> {
  return unwrap(commands.abortPluginAiStream(registrationId, streamId))
}

export function listPluginCapabilityTargets(
  registrationId: string,
): Promise<PluginCapabilityTarget[]> {
  return unwrap(commands.listPluginCapabilityTargets(registrationId))
}

export function getPluginCapabilityTaskStatus(
  registrationId: string,
  targetRegistrationId: string,
): Promise<PluginCapabilityTarget> {
  return unwrap(commands.getPluginCapabilityTaskStatus(registrationId, targetRegistrationId))
}

export function runPluginCapabilityTask(
  registrationId: string,
  targetRegistrationId: string,
  inputs?: Record<string, unknown> | null,
  idempotencyKey?: string | null,
): Promise<PluginCapabilityRunOutcome> {
  return unwrap(commands.runPluginCapabilityTask(registrationId, targetRegistrationId, (inputs ?? null) as any, idempotencyKey ?? null))
}

export function getPluginCapabilityRequest(
  registrationId: string,
  requestId: string,
): Promise<RequestView> {
  return unwrap(commands.getPluginCapabilityRequest(registrationId, requestId))
}

export function cancelPluginCapabilityRequest(
  registrationId: string,
  requestId: string,
): Promise<RequestView> {
  return unwrap(commands.cancelPluginCapabilityRequest(registrationId, requestId))
}

export function getPluginCapabilityExecution(
  registrationId: string,
  executionId: string,
): Promise<ExecutionSnapshot> {
  return unwrap(commands.getPluginCapabilityExecution(registrationId, executionId))
}

export function getPluginCapabilityExecutionResult(
  registrationId: string,
  executionId: string,
  cursor?: string | null,
): Promise<PluginCapabilityExecutionResultPage> {
  return unwrap(commands.getPluginCapabilityExecutionResult(registrationId, executionId, cursor ?? null))
}

export function getPluginCapabilityArtifacts(
  registrationId: string,
  executionId: string,
  cursor?: string | null,
): Promise<PluginCapabilityArtifactPage> {
  return unwrap(commands.getPluginCapabilityArtifacts(registrationId, executionId, cursor ?? null))
}

export function stopPluginCapabilityExecution(
  registrationId: string,
  executionId: string,
): Promise<void> {
  return unwrap(commands.stopPluginCapabilityExecution(registrationId, executionId))
}

export function getPluginCapabilityServiceStatus(
  registrationId: string,
  targetRegistrationId: string,
): Promise<PluginCapabilityServiceStatus> {
  return unwrap(commands.getPluginCapabilityServiceStatus(registrationId, targetRegistrationId))
}

export function getPluginCapabilityServiceDependency(
  registrationId: string,
  manifestId: string,
): Promise<PluginServiceDependencyView> {
  return unwrap(commands.getPluginCapabilityServiceDependency(registrationId, manifestId))
}

export function startPluginCapabilityService(
  registrationId: string,
  targetRegistrationId: string,
): Promise<void> {
  return unwrap(commands.startPluginCapabilityService(registrationId, targetRegistrationId))
}

export function restartPluginCapabilityService(
  registrationId: string,
  targetRegistrationId: string,
): Promise<void> {
  return unwrap(commands.restartPluginCapabilityService(registrationId, targetRegistrationId))
}

export function stopPluginCapabilityService(
  registrationId: string,
  targetRegistrationId: string,
): Promise<void> {
  return unwrap(commands.stopPluginCapabilityService(registrationId, targetRegistrationId))
}

export function getPluginKvUsage(registrationId: string): Promise<PluginKvUsage> {
  return unwrap(commands.getPluginKvUsage(registrationId))
}

export function clearPluginKv(registrationId: string): Promise<number> {
  return unwrap(commands.clearPluginKv(registrationId))
}

export function getPluginThemeCatalog(): Promise<PluginThemeCatalog> {
  return call<PluginThemeCatalog>(IPC_COMMANDS.getPluginThemeCatalog)
}

export function getPluginContributions(
  registrationId: string,
): Promise<PluginContributionsForTarget> {
  return unwrap(commands.getPluginContributions(registrationId))
}

export function listPluginServiceDependencies(
  registrationId: string,
): Promise<ServiceBindingView[]> {
  return unwrap(commands.listPluginServiceDependencies(registrationId))
}

export function bindPluginService(
  registrationId: string,
  serviceRegistrationId: string,
): Promise<ServiceBindingView> {
  return unwrap(commands.bindPluginService(registrationId, serviceRegistrationId))
}

export function unbindPluginService(
  registrationId: string,
  serviceRegistrationId: string,
): Promise<void> {
  return unwrap(commands.unbindPluginService(registrationId, serviceRegistrationId))
}

export function controlPluginService(
  registrationId: string,
  serviceRegistrationId: string,
  action: BoundServiceAction,
  confirmed = false,
): Promise<ServiceActionSnapshot> {
  return unwrap(commands.controlPluginService(registrationId, serviceRegistrationId, action, confirmed))
}

// -- Task control ----------------------------------------------------------

export function runTask(
  registrationId: string,
  inputs?: Record<string, unknown> | null,
  idempotencyKey?: string | null,
): Promise<RequestReceipt> {
  return unwrap(commands.runTask(registrationId, (inputs ?? null) as any, idempotencyKey ?? null))
}

export function stopExecution(executionId: string): Promise<ExecutionSnapshot> {
  return unwrap(commands.stopExecution(executionId))
}

export function stopTaskExecutions(registrationId: string): Promise<ExecutionSnapshot[]> {
  return unwrap(commands.stopTaskExecutions(registrationId))
}

export function cancelQueuedRequest(requestId: string): Promise<RequestView> {
  return unwrap(commands.cancelQueuedRequest(requestId))
}

// -- Service control -------------------------------------------------------

export function startService(registrationId: string): Promise<ServiceActionSnapshot> {
  return unwrap(commands.startService(registrationId))
}

export function stopService(registrationId: string): Promise<ServiceActionSnapshot> {
  return unwrap(commands.stopService(registrationId))
}

export function restartService(registrationId: string): Promise<ServiceActionSnapshot> {
  return unwrap(commands.restartService(registrationId))
}

// -- History & managed logs ------------------------------------------------

export function getTaskRequestHistory(
  registrationId: string,
  query: RequestHistoryQuery = {},
): Promise<RequestHistoryPage> {
  return unwrap(commands.getTaskRequestHistory(registrationId, query as any))
}

export function getRequestDetail(requestId: string): Promise<RequestHistoryItem> {
  return unwrap(commands.getRequestDetail(requestId))
}

export function getExecutionHistory(
  registrationId: string,
  query: ExecutionHistoryQuery = {},
): Promise<ExecutionHistoryPage> {
  return unwrap(commands.getExecutionHistory(registrationId, query as any))
}

export function getServiceSessionHistory(
  registrationId: string,
  query: ServiceSessionHistoryQuery = {},
): Promise<ServiceSessionHistoryPage> {
  return unwrap(commands.getServiceSessionHistory(registrationId, query as any))
}

export function getServiceSessionDetail(sessionId: string): Promise<ServiceSessionDetail> {
  return unwrap(commands.getServiceSessionDetail(sessionId))
}

export function getRunLogPage(runId: string, query: LogPageQuery = {}): Promise<LogPage> {
  return unwrap(commands.getRunLogPage(runId, query as any))
}

export function tailRunLog(runId: string, query: LogTailQuery = {}): Promise<LogPage> {
  return unwrap(commands.tailRunLog(runId, query as any))
}

export function getServiceLogPage(sessionId: string, query: LogPageQuery = {}): Promise<LogPage> {
  return unwrap(commands.getServiceLogPage(sessionId, query as any))
}

export function tailServiceLog(sessionId: string, query: LogTailQuery = {}): Promise<LogPage> {
  return unwrap(commands.tailServiceLog(sessionId, query as any))
}
