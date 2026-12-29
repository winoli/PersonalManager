import { render } from '@testing-library/react'
import { vi } from 'vitest'

import type {
  ActivityItem,
  ActivityPage,
  ConfigExportDocument,
  ConfigImportAppliedItem,
  ConfigImportPreview,
  ConfigImportPreviewItem,
  ConfigImportResult,
  DashboardService,
  DashboardSnapshot,
  ExecutionCard,
  ExecutionDetail,
  ExecutionHistoryItem,
  ExecutionHistoryPage,
  ExecutionResultDto,
  ArchivedRegistrationDetail,
  GatewayPrincipalUsage,
  GatewayUsageSummary,
  ExecutionSnapshot,
  LogEntryDto,
  LogPage,
  PrecheckResult,
  RegisterPackageResult,
  RequestHistoryAttempt,
  RequestHistoryExecution,
  RequestHistoryItem,
  RequestHistoryPage,
  RequestReceipt,
  RequestView,
  ServiceActionSnapshot,
  ServiceDetail,
  ServicePolicyDto,
  ServicePolicySnapshot,
  ServiceSessionDetail,
  ServiceSessionDto,
  ServiceSessionHistoryItem,
  ServiceSessionHistoryPage,
  TaskDetail,
  TaskPolicyDto,
  TaskPolicySnapshot,
  TaskScheduleDeleteResult,
  TaskSchedulePreview,
  TaskScheduleSnapshot,
} from '@/api/client'
import { App, type NavigateEventsSubscriber } from '@/App'
import type { PagesPort } from '@/components/pages/port'
import type {
  AppearanceUpdate,
  NavigationItem,
  PluginSidebarEntry,
  ShellNavigationSnapshot,
  ShellNotificationItem,
  ShellNotificationSnapshot,
  ShellPort,
  ThemeCatalogSnapshot,
  ThemeDescriptor,
} from '@/components/shell/contracts'
import { BUILTIN_THEMES, DEFAULT_APPEARANCE } from '@/components/shell/contracts'
import { readSystemAppearance, resolveTheme, SYSTEM_DARK_QUERY } from '@/components/shell/theme'

export const NARROW_QUERY = '(max-width: 1080px)'

// ---------------------------------------------------------------------------
// 系统媒体查询桩：同时驱动 prefers-color-scheme 与窄窗口响应式测试
// ---------------------------------------------------------------------------

type MediaListener = (event: { matches: boolean; media: string }) => void

export interface MediaMock {
  matchMedia: ReturnType<typeof vi.fn>
  set(query: string, matches: boolean): void
  setSystemDark(dark: boolean): void
  setNarrow(narrow: boolean): void
  listenerCount(query: string): number
}

export function mockMatchMedia(options: { dark?: boolean; narrow?: boolean; queries?: Record<string, boolean> } = {}): MediaMock {
  const state = new Map<string, boolean>()
  state.set(SYSTEM_DARK_QUERY, Boolean(options.dark))
  state.set(NARROW_QUERY, Boolean(options.narrow))
  for (const [query, matches] of Object.entries(options.queries ?? {})) state.set(query, matches)

  const listeners = new Map<string, Set<MediaListener>>()
  const subscribe = (query: string, listener: MediaListener) => {
    let set = listeners.get(query)
    if (!set) {
      set = new Set()
      listeners.set(query, set)
    }
    set.add(listener)
  }
  const unsubscribe = (query: string, listener: MediaListener) => {
    listeners.get(query)?.delete(listener)
  }

  const matchMedia = vi.fn((query: string) => ({
    media: query,
    get matches() {
      return state.get(query) ?? false
    },
    onchange: null,
    addEventListener: (type: string, listener: MediaListener) => {
      if (type === 'change') subscribe(query, listener)
    },
    removeEventListener: (type: string, listener: MediaListener) => {
      if (type === 'change') unsubscribe(query, listener)
    },
    addListener: (listener: MediaListener) => subscribe(query, listener),
    removeListener: (listener: MediaListener) => unsubscribe(query, listener),
    dispatchEvent: () => true,
  }))

  vi.stubGlobal('matchMedia', matchMedia)

  const set = (query: string, matches: boolean) => {
    state.set(query, matches)
    const set_ = listeners.get(query)
    if (!set_) return
    for (const listener of [...set_]) listener({ matches, media: query })
  }

  return {
    matchMedia,
    set,
    setSystemDark: (dark: boolean) => set(SYSTEM_DARK_QUERY, dark),
    setNarrow: (narrow: boolean) => set(NARROW_QUERY, narrow),
    listenerCount: (query: string) => listeners.get(query)?.size ?? 0,
  }
}

/** 在 jsdom 中输出当前系统的可见后代元素数量，便于断言“每行不是独立复杂组件”。 */
export function countByDataAttribute(container: ParentNode, attribute: string): number {
  return container.querySelectorAll(`[${attribute}]`).length
}

// ---------------------------------------------------------------------------
// 读模型夹具（仅测试使用；生产代码不包含任何示例业务数据）
// ---------------------------------------------------------------------------

export function navItem(
  kind: NavigationItem['kind'],
  id: string,
  name: string,
  extra: Partial<NavigationItem> = {},
): NavigationItem {
  return {
    id,
    kind,
    name,
    availability: 'available',
    summaryKind: 'idle',
    activeCount: 0,
    queuedCount: 0,
    attentionCount: 0,
    ...extra,
  }
}

export function pluginEntry(
  registrationId: string,
  viewId: string,
  title: string,
  extra: Partial<PluginSidebarEntry> = {},
): PluginSidebarEntry {
  return {
    registrationId,
    viewId,
    title,
    order: 1,
    availability: 'available',
    ...extra,
  }
}

export function navSnapshot(partial: Partial<ShellNavigationSnapshot> = {}): ShellNavigationSnapshot {
  return {
    revision: 1,
    items: [],
    pluginSidebarEntries: [],
    gatewayNav: { status: 'idle', activeCircuitAlerts: 0 },
    ...partial,
  }
}

export function notificationItem(
  id: string,
  extra: Partial<ShellNotificationItem> = {},
): ShellNotificationItem {
  return {
    id,
    title: `通知 ${id}`,
    body: `通知内容 ${id}`,
    level: 'info',
    createdAt: '2026-12-26T01:02:03.000Z',
    read: false,
    ...extra,
  }
}

export function notificationSnapshot(
  items: ShellNotificationItem[],
  extra: Partial<ShellNotificationSnapshot> = {},
): ShellNotificationSnapshot {
  const derivedUnread = items.filter((item) => !item.read).length
  return {
    revision: 1,
    unreadCount: derivedUnread,
    items,
    ...extra,
  }
}

export function themeCatalog(partial: Partial<ThemeCatalogSnapshot> = {}): ThemeCatalogSnapshot {
  const base: ThemeCatalogSnapshot = {
    revision: 1,
    preference: DEFAULT_APPEARANCE.preference,
    preferredLightTheme: DEFAULT_APPEARANCE.preferredLightTheme,
    preferredDarkTheme: DEFAULT_APPEARANCE.preferredDarkTheme,
    activeThemeId: 'notion-linear',
    appearance: 'light',
    extends: 'notion-linear',
    density: 'comfortable',
    themes: [...BUILTIN_THEMES],
    resolvedTokens: {},
  }
  return { ...base, ...partial }
}

/** 模拟后端 updateAppearance：保存后按当前系统深浅色返回新的快照。 */
export function applyAppearanceSnapshot(
  current: ThemeCatalogSnapshot,
  update: AppearanceUpdate,
  systemAppearance = readSystemAppearance(),
): ThemeCatalogSnapshot {
  const next: ThemeCatalogSnapshot = {
    ...current,
    preference: update.preference ?? current.preference,
    preferredLightTheme: update.preferredLightTheme ?? current.preferredLightTheme,
    preferredDarkTheme: update.preferredDarkTheme ?? current.preferredDarkTheme,
    density: update.density ?? current.density,
    revision: current.revision + 1,
  }
  const resolved = resolveTheme({
    preference: next.preference,
    preferredLightTheme: next.preferredLightTheme,
    preferredDarkTheme: next.preferredDarkTheme,
    systemAppearance,
    themes: next.themes,
  })
  return {
    ...next,
    activeThemeId: resolved.themeId,
    appearance: resolved.appearance,
    extends: resolved.baseTheme,
  }
}

/** 仅含内置主题的插件主题目录（用于验证外观设置的浅/深分组）。 */
export const PLUGIN_THEME_FIXTURE: ThemeDescriptor = {
  id: 'plugin:theme.demo:ocean',
  name: 'Ocean Plugin',
  appearance: 'light',
  extends: 'notion-linear',
  source: 'plugin',
  pluginName: 'Demo 主题包',
}

// ---------------------------------------------------------------------------
// 4.3 页面夹具（仅测试使用；生产代码不包含任何示例业务数据）
// ---------------------------------------------------------------------------

export const SAMPLE_TIME = '2026-12-26T01:02:03.000Z'

export function executionCard(overrides: Partial<ExecutionCard> = {}): ExecutionCard {
  return {
    executionId: 'exec-1',
    requestId: 'req-1',
    registrationId: 't1',
    status: 'running',
    attempt: 1,
    runId: 'run-1',
    triggerType: 'manual',
    principalType: 'user',
    principalId: 'local',
    startedAt: SAMPLE_TIME,
    finishedAt: null,
    nextRetryAt: null,
    exitCode: null,
    failureReason: null,
    inputsSummary: null,
    stage: null,
    progress: null,
    ...overrides,
  }
}

export function taskDetail(overrides: Partial<TaskDetail> = {}): TaskDetail {
  return {
    revision: 1,
    registrationId: 't1',
    taskDefinitionId: 'def-t1',
    kind: 'task',
    manifestId: 'demo.orders',
    name: '订单同步',
    version: '1.0.0',
    packagePath: 'C:\\Scripts\\orders',
    available: true,
    trusted: true,
    summaryKind: 'idle',
    policy: {
      timeoutSeconds: 300,
      maxRetries: 1,
      retryIntervalSeconds: 10,
      stopGraceSeconds: 5,
      overlapPolicy: 'skip',
      maxParallelExecutions: 1,
    },
    inputSpecs: [],
    schedule: {
      scheduleId: null,
      spec: null,
      enabled: false,
      lastOccurrenceUtc: null,
      nextOccurrenceUtc: null,
    },
    activeExecutions: [],
    queuedOne: null,
    nextRetryAt: null,
    recentResult: null,
    lastManualInputs: null,
    scheduledInputs: null,
    aiPolicy: null,
    allowedInputRoots: [],
    contributedTabs: [],
    contributedActions: [],
    allowedActions: [
      { action: 'run', allowed: true },
      { action: 'stopExecution', allowed: false, reason: 'no active execution' },
      { action: 'stopAll', allowed: false, reason: 'fewer than two active executions' },
      { action: 'cancelQueued', allowed: false, reason: 'no queued request' },
    ],
    ...overrides,
  }
}

export function serviceSession(overrides: Partial<ServiceSessionDto> = {}): ServiceSessionDto {
  return {
    sessionId: 'sess-1',
    state: 'ready',
    triggerType: 'manual',
    callerId: null,
    pid: 4321,
    startedAt: SAMPLE_TIME,
    readyAt: SAMPLE_TIME,
    finishedAt: null,
    exitCode: null,
    summary: null,
    recoveryChainId: null,
    readyUrl: 'http://127.0.0.1:8080/',
    readyMessage: null,
    readyLinks: [],
    ...overrides,
  }
}

export function serviceDetail(overrides: Partial<ServiceDetail> = {}): ServiceDetail {
  return {
    revision: 1,
    registrationId: 's1',
    serviceDefinitionId: 'def-s1',
    kind: 'service',
    manifestId: 'demo.web',
    name: '资料库',
    version: '1.0.0',
    packagePath: 'C:\\Services\\web',
    available: true,
    trusted: true,
    summaryKind: 'idle',
    state: 'stopped',
    policy: {
      autoStart: false,
      readyTimeoutSeconds: 30,
      maxRestarts: 3,
      restartBackoffSeconds: [1, 2, 4],
      autoRestartEnabled: true,
      stableResetSeconds: 60,
      stopGraceSeconds: 5,
    },
    currentSession: null,
    lastSession: null,
    recentSessions: [],
    recoveryChain: null,
    restartAttempt: 0,
    restartBudgetUsed: 0,
    remainingRestarts: 3,
    nextRestartAt: null,
    readyUrl: null,
    readyMessage: null,
    readyLinks: [],
    aiPolicy: null,
    contributedTabs: [],
    contributedActions: [],
    allowedActions: [
      { action: 'start', allowed: true },
      { action: 'stop', allowed: false, reason: 'service is not running' },
      { action: 'restart', allowed: false, reason: 'service is not running' },
    ],
    ...overrides,
  }
}

export function serviceActionSnapshot(
  overrides: Partial<ServiceActionSnapshot> = {},
): ServiceActionSnapshot {
  return {
    revision: 2,
    registrationId: 's1',
    state: 'starting',
    sessionId: 'sess-1',
    recoveryChainId: null,
    restartAttempt: 0,
    restartBudgetUsed: 0,
    remainingRestarts: 3,
    pid: null,
    readyUrl: null,
    readyMessage: null,
    readyLinks: [],
    nextRestartAt: null,
    stopRequested: false,
    ...overrides,
  }
}

export function dashboardService(overrides: Partial<DashboardService> = {}): DashboardService {
  return {
    registrationId: 's1',
    name: '资料库',
    summaryKind: 'running',
    state: 'ready',
    sessionId: 'sess-1',
    pid: 4321,
    startedAt: SAMPLE_TIME,
    readyUrl: 'http://127.0.0.1:8080/',
    readyLinks: [],
    restartAttempt: 0,
    restartBudgetUsed: 0,
    remainingRestarts: 3,
    nextRestartAt: null,
    ...overrides,
  }
}

export function activityItem(id: number, overrides: Partial<ActivityItem> = {}): ActivityItem {
  return {
    id,
    category: 'task',
    severity: 'info',
    entityType: 'task',
    entityId: 't1',
    registrationId: 't1',
    kind: 'task.run.started',
    message: `活动 ${id}`,
    createdAt: SAMPLE_TIME,
    navigateTo: null,
    payload: null,
    ...overrides,
  }
}

export function activityPage(
  items: ActivityItem[] = [],
  overrides: Partial<ActivityPage> = {},
): ActivityPage {
  return {
    revision: 1,
    items,
    nextCursor: null,
    unreadNotifications: 0,
    latestNotificationId: null,
    ...overrides,
  }
}

export function dashboardSnapshot(overrides: Partial<DashboardSnapshot> = {}): DashboardSnapshot {
  return {
    revision: 1,
    summary: {
      activeTaskCount: 0,
      activeExecutionCount: 0,
      readyServiceCount: 0,
      attentionCount: 0,
      nextScheduledAt: null,
    },
    activeExecutions: [],
    services: [],
    nextScheduled: [],
    recentActivity: [],
    dashboardWidgets: [],
    ...overrides,
  }
}

export function precheckResult(overrides: Partial<PrecheckResult> = {}): PrecheckResult {
  return {
    canonicalPath: 'C:\\Scripts\\orders',
    manifestId: 'demo.orders',
    name: '订单同步',
    version: '1.0.0',
    kind: 'task',
    protocolVersion: '1.1',
    negotiatedCore: '1.0',
    capabilities: ['run', 'result'],
    missingOptional: [],
    packageFingerprint: 'sha256:abcdef',
    requiresTrustConfirmation: false,
    pathConflict: null,
    manifestIdConflict: null,
    ...overrides,
  }
}

export function registerResult(
  overrides: Partial<RegisterPackageResult> = {},
): RegisterPackageResult {
  return {
    registrationId: 'reg-1',
    manifestId: 'demo.orders',
    name: '订单同步',
    version: '1.0.0',
    kind: 'task',
    path: 'C:\\Scripts\\orders',
    protocolVersion: 1,
    trusted: true,
    autoStart: false,
    available: true,
    packageGeneration: 1,
    packageFingerprint: 'sha256:abcdef',
    negotiationSummary: '核心 1.0 / 协议 1.1',
    authorizationRevision: 1,
    kvVersion: 1,
    taskDefinitionId: 'def-t1',
    serviceDefinitionId: null,
    revision: 1,
    ...overrides,
  }
}

export function requestReceipt(overrides: Partial<RequestReceipt> = {}): RequestReceipt {
  return {
    requestId: 'req-1',
    outcome: 'started',
    executionId: 'exec-1',
    ...overrides,
  }
}

export function requestView(overrides: Partial<RequestView> = {}): RequestView {
  return {
    requestId: 'req-1',
    registrationId: 't1',
    status: 'cancelled',
    createdAt: SAMPLE_TIME,
    updatedAt: SAMPLE_TIME,
    ...overrides,
  }
}

export function executionSnapshot(overrides: Partial<ExecutionSnapshot> = {}): ExecutionSnapshot {
  return {
    requestId: 'req-1',
    executionId: 'exec-1',
    registrationId: 't1',
    revision: 2,
    status: 'stopping',
    attempt: 1,
    runId: 'run-1',
    startedAt: SAMPLE_TIME,
    finishedAt: null,
    nextRetryAt: null,
    exitCode: null,
    stage: null,
    progress: null,
    ...overrides,
  }
}

export function executionResult(
  overrides: Partial<ExecutionResultDto> = {},
): ExecutionResultDto {
  return {
    executionId: 'exec-1',
    requestId: 'req-1',
    status: 'failed',
    attempt: 1,
    startedAt: SAMPLE_TIME,
    finishedAt: '2026-12-26T01:02:33.000Z',
    exitCode: 2,
    failureReason: 'non_zero_exit',
    summary: '导出失败',
    ...overrides,
  }
}

export function executionDetail(overrides: Partial<ExecutionDetail> = {}): ExecutionDetail {
  return {
    revision: 1,
    execution: executionCard({ status: 'failed', finishedAt: '2026-12-26T01:02:33.000Z', exitCode: 2 }),
    taskName: '订单同步',
    registrationId: 't1',
    attempts: [
      {
        attemptId: 'att-1',
        runId: 'run-1',
        attemptNo: 1,
        state: 'failed',
        exitCode: 2,
        failureReason: 'non_zero_exit',
        startedAt: SAMPLE_TIME,
        finishedAt: '2026-12-26T01:02:33.000Z',
        logAvailable: true,
        summary: '导出失败',
        resultsTruncated: false,
      },
    ],
    artifacts: [],
    structuredEvents: [],
    uiBlocks: [],
    protocolWarnings: [],
    ...overrides,
  }
}

export function configExportDocument(
  overrides: Partial<ConfigExportDocument> = {},
): ConfigExportDocument {
  return {
    formatVersion: 3,
    exportedAt: SAMPLE_TIME,
    settings: {
      theme: 'system',
      preferredLightTheme: 'notion-linear',
      preferredDarkTheme: 'cyberpunk-2077',
      density: 'comfortable',
    },
    registrations: [
      {
        manifestId: 'demo.orders',
        directory: 'C:\\Scripts\\orders',
        displayName: '订单同步',
        kind: 'task',
      },
    ],
    ...overrides,
  }
}

export function configPreviewItem(
  overrides: Partial<ConfigImportPreviewItem> = {},
): ConfigImportPreviewItem {
  return {
    index: 0,
    manifestId: 'demo.orders',
    directory: 'C:\\Scripts\\orders',
    displayName: '订单同步',
    kind: 'task',
    directoryAvailable: true,
    manifestMatches: true,
    existingDirectoryAvailable: false,
    hasSchedule: false,
    autoStartRequested: false,
    requiresTrustConfirmation: true,
    allowedDecisions: ['skip', 'add'],
    ...overrides,
  }
}

export function configImportPreview(
  overrides: Partial<ConfigImportPreview> = {},
): ConfigImportPreview {
  return {
    formatVersion: 3,
    exportedAt: SAMPLE_TIME,
    previewToken: 'preview-token-1',
    settingsDiff: [],
    themeFallbacks: [],
    registrations: [],
    unsupportedModules: [],
    canApply: true,
    ...overrides,
  }
}

export function configAppliedItem(
  overrides: Partial<ConfigImportAppliedItem> = {},
): ConfigImportAppliedItem {
  return {
    index: 0,
    manifestId: 'demo.orders',
    action: 'add',
    registrationId: 'reg-new',
    directory: 'C:\\Scripts\\orders',
    trusted: true,
    autoStart: false,
    ...overrides,
  }
}

export function configImportResult(
  overrides: Partial<ConfigImportResult> = {},
): ConfigImportResult {
  return {
    revision: 5,
    appliedSettings: false,
    registrations: [],
    suppressedAutoStart: [],
    ...overrides,
  }
}

export function taskPolicyDto(overrides: Partial<TaskPolicyDto> = {}): TaskPolicyDto {
  return {
    timeoutSeconds: null,
    maxRetries: 0,
    retryIntervalSeconds: 30,
    stopGraceSeconds: 10,
    overlapPolicy: 'skip',
    maxParallelExecutions: 4,
    ...overrides,
  }
}

export function taskPolicySnapshot(overrides: Partial<TaskPolicySnapshot> = {}): TaskPolicySnapshot {
  return {
    revision: 2,
    registrationId: 't1',
    policy: taskPolicyDto(),
    ...overrides,
  }
}

export function servicePolicyDto(overrides: Partial<ServicePolicyDto> = {}): ServicePolicyDto {
  return {
    autoStart: false,
    readyTimeoutSeconds: 30,
    maxRestarts: 3,
    restartBackoffSeconds: [1, 2, 4],
    autoRestartEnabled: true,
    stableResetSeconds: 60,
    stopGraceSeconds: 5,
    ...overrides,
  }
}

export function servicePolicySnapshot(
  overrides: Partial<ServicePolicySnapshot> = {},
): ServicePolicySnapshot {
  return {
    revision: 2,
    registrationId: 's1',
    policy: servicePolicyDto(),
    ...overrides,
  }
}

export function taskScheduleSnapshot(
  overrides: Partial<TaskScheduleSnapshot> = {},
): TaskScheduleSnapshot {
  return {
    revision: 2,
    scheduleId: 'sch-1',
    registrationId: 't1',
    spec: { type: 'daily', localTime: '09:00:00', timeZone: 'Asia/Shanghai' },
    enabled: true,
    lastScheduledAt: null,
    lastOccurrenceUtc: null,
    nextOccurrenceUtc: SAMPLE_TIME,
    ...overrides,
  }
}

export function taskSchedulePreview(
  overrides: Partial<TaskSchedulePreview> = {},
): TaskSchedulePreview {
  return {
    spec: { type: 'daily', localTime: '09:00:00', timeZone: 'Asia/Shanghai' },
    occurrences: [
      '2026-12-27T01:00:00.000Z',
      '2026-12-28T01:00:00.000Z',
      '2026-12-29T01:00:00.000Z',
      '2026-12-30T01:00:00.000Z',
      '2026-12-31T01:00:00.000Z',
    ],
    ...overrides,
  }
}

export function taskScheduleDeleteResult(
  overrides: Partial<TaskScheduleDeleteResult> = {},
): TaskScheduleDeleteResult {
  return {
    revision: 3,
    registrationId: 't1',
    deleted: true,
    ...overrides,
  }
}

// ---------------------------------------------------------------------------
// 历史与受管日志夹具（仅测试使用）
// ---------------------------------------------------------------------------

export function requestHistoryAttempt(
  overrides: Partial<RequestHistoryAttempt> = {},
): RequestHistoryAttempt {
  return {
    runId: 'run-1',
    attemptNo: 1,
    state: 'succeeded',
    exitCode: 0,
    failureReason: null,
    startedAt: SAMPLE_TIME,
    finishedAt: '2026-12-26T01:02:33.000Z',
    durationMs: 30000,
    summary: '已同步 3 条记录',
    resultsTruncated: false,
    logAvailable: true,
    ...overrides,
  }
}

export function requestHistoryExecution(
  overrides: Partial<RequestHistoryExecution> = {},
): RequestHistoryExecution {
  return {
    executionId: 'exec-1',
    state: 'succeeded',
    attemptCount: 1,
    startedAt: SAMPLE_TIME,
    finishedAt: '2026-12-26T01:02:33.000Z',
    nextRetryAt: null,
    exitCode: 0,
    failureReason: null,
    summary: '已同步 3 条记录',
    durationMs: 30000,
    attempts: [requestHistoryAttempt()],
    ...overrides,
  }
}

export function requestHistoryItem(
  overrides: Partial<RequestHistoryItem> = {},
): RequestHistoryItem {
  return {
    requestId: 'req-1',
    registrationId: 't1',
    triggerType: 'manual',
    principalType: 'user',
    principalId: 'local',
    scheduledAt: null,
    inputsSummary: null,
    outcome: 'started',
    status: 'started',
    reason: null,
    createdAt: SAMPLE_TIME,
    updatedAt: SAMPLE_TIME,
    execution: requestHistoryExecution(),
    ...overrides,
  }
}

export function requestHistoryPage(
  items: RequestHistoryItem[] = [],
  overrides: Partial<RequestHistoryPage> = {},
): RequestHistoryPage {
  return { revision: 1, items, nextCursor: null, ...overrides }
}

export function executionHistoryItem(
  overrides: Partial<ExecutionHistoryItem> = {},
): ExecutionHistoryItem {
  return {
    executionId: 'exec-1',
    requestId: 'req-1',
    registrationId: 't1',
    taskName: '订单同步',
    state: 'succeeded',
    attemptCount: 1,
    runId: 'run-1',
    triggerType: 'manual',
    principalType: 'user',
    principalId: 'local',
    inputsSummary: null,
    startedAt: SAMPLE_TIME,
    finishedAt: '2026-12-26T01:02:33.000Z',
    nextRetryAt: null,
    exitCode: 0,
    failureReason: null,
    summary: '已同步 3 条记录',
    durationMs: 30000,
    ...overrides,
  }
}

export function executionHistoryPage(
  items: ExecutionHistoryItem[] = [],
  overrides: Partial<ExecutionHistoryPage> = {},
): ExecutionHistoryPage {
  return { revision: 1, items, nextCursor: null, ...overrides }
}

export function serviceSessionHistoryItem(
  overrides: Partial<ServiceSessionHistoryItem> = {},
): ServiceSessionHistoryItem {
  return {
    sessionId: 'sess-1',
    serviceDefinitionId: 'def-s1',
    registrationId: 's1',
    state: 'ready',
    triggerType: 'manual',
    callerId: null,
    pid: 4321,
    startedAt: SAMPLE_TIME,
    readyAt: SAMPLE_TIME,
    finishedAt: null,
    durationMs: null,
    exitCode: null,
    summary: null,
    recoveryChainId: null,
    restartAttempt: 0,
    readyUrl: 'http://127.0.0.1:8080/',
    readyMessage: null,
    readyLinks: [],
    logAvailable: true,
    ...overrides,
  }
}

export function serviceSessionHistoryPage(
  items: ServiceSessionHistoryItem[] = [],
  overrides: Partial<ServiceSessionHistoryPage> = {},
): ServiceSessionHistoryPage {
  return { revision: 1, items, nextCursor: null, ...overrides }
}

export function serviceSessionDetail(
  overrides: Partial<ServiceSessionDetail> = {},
): ServiceSessionDetail {
  return {
    revision: 1,
    session: serviceSessionHistoryItem(),
    structuredEvents: [],
    ...overrides,
  }
}

export function logEntry(overrides: Partial<LogEntryDto> = {}): LogEntryDto {
  return {
    seq: 0,
    offset: 0,
    stream: 'stdout',
    text: 'server ready',
    timestamp: SAMPLE_TIME,
    lineTruncated: false,
    ...overrides,
  }
}

export function archivedRegistrationDetail(
  overrides: Partial<ArchivedRegistrationDetail> = {},
): ArchivedRegistrationDetail {
  return {
    revision: 3,
    registrationId: 't1',
    name: '订单同步',
    kind: 'task',
    manifestId: 'demo.orders',
    version: '1.0.0',
    path: 'C:\\Scripts\\orders',
    removedAt: SAMPLE_TIME,
    icon: null,
    description: null,
    createdAt: '2026-12-01T00:00:00.000Z',
    updatedAt: '2026-12-20T00:00:00.000Z',
    activities: [],
    nextCursor: null,
    ...overrides,
  }
}

export function gatewayPrincipalUsage(
  overrides: Partial<GatewayPrincipalUsage> = {},
): GatewayPrincipalUsage {
  return {
    principalId: 'reg:t1',
    principalName: '订单同步',
    requests: 0,
    inputTokens: 0,
    outputTokens: 0,
    dailyRequestLimit: null,
    dailyTokenLimit: null,
    ...overrides,
  }
}

export function gatewayUsageSummary(
  overrides: Partial<GatewayUsageSummary> = {},
): GatewayUsageSummary {
  return {
    date: '2026-12-29',
    totalRequests: 0,
    errorRequests: 0,
    totalInputTokens: 0,
    totalOutputTokens: 0,
    principals: [],
    ...overrides,
  }
}

export function logPage(overrides: Partial<LogPage> = {}): LogPage {
  return {
    direction: 'backward',
    entries: [],
    byteCursor: 0,
    nextCursor: null,
    eof: true,
    logAvailable: true,
    loggingState: 'ok',
    degradedReason: null,
    truncated: false,
    truncatedAt: null,
    totalBytes: 0,
    byteLimit: 268435456,
    summary: null,
    ...overrides,
  }
}

/** 页面端口假实现：所有方法默认返回真实形状的空值，测试按需覆盖。 */
export function pagesPort(overrides: Partial<PagesPort> = {}): PagesPort {
  return {
    getDashboard: vi.fn().mockResolvedValue(dashboardSnapshot()),
    getActivityPage: vi.fn().mockResolvedValue(activityPage()),
    getArchivedRegistrationDetail: vi
      .fn()
      .mockResolvedValue(archivedRegistrationDetail()),
    getTaskDetail: vi.fn().mockResolvedValue(taskDetail()),
    getServiceDetail: vi.fn().mockResolvedValue(serviceDetail()),
    getExecutionDetail: vi.fn().mockResolvedValue(executionDetail()),
    precheckRegistration: vi.fn().mockResolvedValue(precheckResult()),
    registerPackage: vi.fn().mockResolvedValue(registerResult()),
    runTask: vi.fn().mockResolvedValue(requestReceipt()),
    stopExecution: vi.fn().mockResolvedValue(executionSnapshot()),
    stopTaskExecutions: vi.fn().mockResolvedValue([executionSnapshot()]),
    cancelQueuedRequest: vi.fn().mockResolvedValue(requestView()),
    startService: vi.fn().mockResolvedValue(serviceActionSnapshot()),
    stopService: vi.fn().mockResolvedValue(serviceActionSnapshot({ state: 'stopped' })),
    restartService: vi.fn().mockResolvedValue(serviceActionSnapshot()),
    exportConfig: vi.fn().mockResolvedValue(configExportDocument()),
    previewConfigImport: vi.fn().mockResolvedValue(configImportPreview()),
    applyConfigImport: vi.fn().mockResolvedValue(configImportResult()),
    listNotificationChannels: vi.fn().mockResolvedValue([]),
    createNotificationChannel: vi.fn(),
    updateNotificationChannel: vi.fn(),
    deleteNotificationChannel: vi.fn().mockResolvedValue(undefined),
    testNotificationChannel: vi.fn(),
    listNotificationRoutes: vi.fn().mockResolvedValue([]),
    createNotificationRoute: vi.fn(),
    updateNotificationRoute: vi.fn(),
    deleteNotificationRoute: vi.fn().mockResolvedValue(undefined),
    getNotificationDeliveries: vi.fn().mockResolvedValue([]),
    getQuietHours: vi
      .fn()
      .mockResolvedValue({ enabled: false, start: '22:00', end: '07:00', allowError: false }),
    updateQuietHours: vi.fn(),
    getGatewaySettings: vi.fn().mockResolvedValue({
      enabled: false,
      autoStart: false,
      port: 17890,
      listenHost: '127.0.0.1',
    }),
    updateGatewaySettings: vi.fn(),
    getGatewayStatus: vi.fn().mockResolvedValue({
      settings: { enabled: false, autoStart: false, port: 17890, listenHost: '127.0.0.1' },
      listenAddress: '127.0.0.1:17890',
      activeRunTokens: 0,
      circuitBroken: false,
      circuitPrincipals: [],
    }),
    listAiProviders: vi.fn().mockResolvedValue([]),
    getAiProvider: vi.fn(),
    createAiProvider: vi.fn(),
    updateAiProvider: vi.fn(),
    deleteAiProvider: vi.fn().mockResolvedValue(undefined),
    testAiProvider: vi.fn(),
    listAiModelRoutes: vi.fn().mockResolvedValue([]),
    getAiModelRoute: vi.fn(),
    createAiModelRoute: vi.fn(),
    updateAiModelRoute: vi.fn(),
    deleteAiModelRoute: vi.fn().mockResolvedValue(undefined),
    getScriptAiPolicy: vi.fn().mockResolvedValue(null),
    saveScriptAiPolicy: vi.fn(),
    deleteScriptAiPolicy: vi.fn().mockResolvedValue(undefined),
    listExternalCallers: vi.fn().mockResolvedValue([]),
    getExternalCaller: vi.fn(),
    createExternalCaller: vi.fn(),
    updateExternalCaller: vi.fn(),
    deleteExternalCaller: vi.fn().mockResolvedValue(undefined),
    setExternalCallerEnabled: vi.fn(),
    rotateExternalCallerToken: vi.fn(),
    revokeExternalCallerToken: vi.fn(),
    listCallerScriptPermissions: vi.fn().mockResolvedValue([]),
    setCallerScriptPermission: vi.fn(),
    deleteCallerScriptPermission: vi.fn().mockResolvedValue(undefined),
    getGatewayAudit: vi.fn().mockResolvedValue([]),
    getGatewayUsageSummary: vi.fn().mockResolvedValue(gatewayUsageSummary()),
    previewTaskSchedule: vi.fn().mockResolvedValue(taskSchedulePreview()),
    getTaskSchedule: vi.fn().mockResolvedValue(null),
    saveTaskSchedule: vi.fn().mockResolvedValue(taskScheduleSnapshot()),
    setTaskScheduleEnabled: vi
      .fn()
      .mockResolvedValue(taskScheduleSnapshot({ enabled: false, nextOccurrenceUtc: null })),
    deleteTaskSchedule: vi.fn().mockResolvedValue(taskScheduleDeleteResult()),
    updateTaskPolicy: vi.fn().mockResolvedValue(taskPolicySnapshot()),
    updateServicePolicy: vi.fn().mockResolvedValue(servicePolicySnapshot()),
    getTaskRequestHistory: vi.fn().mockResolvedValue(requestHistoryPage()),
    getRequestDetail: vi.fn().mockResolvedValue(requestHistoryItem()),
    getExecutionHistory: vi.fn().mockResolvedValue(executionHistoryPage()),
    getServiceSessionHistory: vi.fn().mockResolvedValue(serviceSessionHistoryPage()),
    getServiceSessionDetail: vi.fn().mockResolvedValue(serviceSessionDetail()),
    getRunLogPage: vi.fn().mockResolvedValue(logPage()),
    tailRunLog: vi.fn().mockResolvedValue(logPage({ direction: 'forward', nextCursor: 0 })),
    getServiceLogPage: vi.fn().mockResolvedValue(logPage()),
    tailServiceLog: vi.fn().mockResolvedValue(logPage({ direction: 'forward', nextCursor: 0 })),
    ...overrides,
  }
}

export interface RenderAppOptions {
  pagesPort?: PagesPort | null
  navigateEvents?: NavigateEventsSubscriber | null
}

// ---------------------------------------------------------------------------
// App 渲染助手
// ---------------------------------------------------------------------------

export function renderApp(
  port: ShellPort | null = null,
  path = '/dashboard',
  options: RenderAppOptions = {},
) {
  window.history.replaceState(null, '', path)
  return render(
    <App
      port={port}
      pagesPort={options.pagesPort ?? null}
      navigateEvents={options.navigateEvents ?? null}
    />,
  )
}
