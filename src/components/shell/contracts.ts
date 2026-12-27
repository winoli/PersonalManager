/**
 * 桌面外壳与真实后端（Tauri IPC）之间的数据端口契约。
 *
 * 说明：
 * - 这里只声明外壳消费的读模型切片，字段对齐 doc/02 §8.3 的
 *   `ShellNavigationSnapshot`、`ThemeCatalogSnapshot`，以及工具栏需要的
 *   全局搜索、通知中心数据。
 * - 真正的 Tauri `invoke` / `listen` 适配器由 `src/api/client.ts`（计划 4.1）实现，
 *   并通过 `<App port={...} />` 注入；本阶段**不**创建 src/api，也不伪造任何响应。
 * - 未注入 port 或 port 未实现某个可选能力时，对应功能明确显示“未接入”空态。
 */

export type RegistrationKind = 'task' | 'service' | 'plugin'

/** 后端提供的摘要主状态；任务按 doc/04 §3.4 的顺序由后端裁决。 */
export type SummaryKind = 'unavailable' | 'stopping' | 'running' | 'waiting' | 'attention' | 'idle'

export type TreeAvailability = 'available' | 'unavailable'

/** 侧栏登记项（任务 / 服务 / 插件）。所有字段均来自后端，前端不自行推断。 */
export interface NavigationItem {
  id: string
  kind: RegistrationKind
  name: string
  availability: TreeAvailability
  summaryKind: SummaryKind
  /** 活动执行数量（任务）或活动会话数量（服务）。 */
  activeCount: number
  /** 待执行排队请求数量（任务）。 */
  queuedCount: number
  /** 需要关注的事项数量（最近失败、注意事项等）。 */
  attentionCount: number
  /** 可选 Lucide 图标名（kebab-case）；未知名称回退到类型默认图标。 */
  icon?: string
}

/** 已启用的插件侧栏页（doc/02 §8.3 `PluginSidebarEntry`）。 */
export interface PluginSidebarEntry {
  registrationId: string
  viewId: string
  title: string
  icon?: string
  order: number
  availability: TreeAvailability
}

export type GatewayNavStatus = 'ready' | 'idle' | 'error'

export interface GatewayNavState {
  status: GatewayNavStatus
  /** 活跃的每日配额熔断告警数量。 */
  activeCircuitAlerts: number
}

/** `ShellNavigationSnapshot` 中桌面外壳需要的部分。 */
export interface ShellNavigationSnapshot {
  revision: number
  items: NavigationItem[]
  pluginSidebarEntries: PluginSidebarEntry[]
  gatewayNav: GatewayNavState
}

// ---------------------------------------------------------------------------
// 全局搜索
// ---------------------------------------------------------------------------

export type ShellSearchCategory = 'registration' | 'pluginPage' | 'modelAlias' | 'caller' | 'activity'

export interface ShellSearchResult {
  id: string
  category: ShellSearchCategory
  title: string
  subtitle?: string
  /** 应用内路由，例如 `/tasks/abc`；由后端给出可跳转目标。 */
  path: string
  icon?: string
  kind?: RegistrationKind
}

export interface ShellSearchResponse {
  query: string
  results: ShellSearchResult[]
  /** 结果被截断时为 true（仅展示前 N 条）。 */
  truncated?: boolean
}

// ---------------------------------------------------------------------------
// 通知中心
// ---------------------------------------------------------------------------

export type NotificationLevel = 'info' | 'warning' | 'error'

export interface ShellNotificationItem {
  id: string
  title: string
  body?: string
  level: NotificationLevel
  /** RFC 3339 时间。 */
  createdAt: string
  read: boolean
  /** 点击后要打开的宿主路由（如 `/tasks/:id` 或 `/history/removed/:id`）。 */
  targetPath?: string
}

export interface ShellNotificationSnapshot {
  revision: number
  unreadCount: number
  items: ShellNotificationItem[]
}

// ---------------------------------------------------------------------------
// 主题与外观
// ---------------------------------------------------------------------------

export type BuiltinThemeId = 'notion-linear' | 'cyberpunk-2077'
export type PluginThemeId = `plugin:${string}`
export type ThemeId = BuiltinThemeId | PluginThemeId
/** `settings.theme`：system 或具体主题（含 `plugin:<manifestId>:<themeId>`）。 */
export type ThemePreference = 'system' | ThemeId
export type Appearance = 'light' | 'dark'
export type Density = 'comfortable' | 'compact'
export type SidebarIndicator = 'bar' | 'pill'
export type FocusStyle = 'dual-ring' | 'outline-glow'

export interface ThemeDescriptor {
  id: ThemeId
  name: string
  appearance: Appearance
  extends: BuiltinThemeId
  source: 'builtin' | 'plugin'
  /** 插件主题所属扩展包名称（仅展示用）。 */
  pluginName?: string
  /** 后端 themes/*.json 合并与 WCAG 体检的非阻塞诊断。 */
  warnings?: readonly string[]
  contrast?: readonly {
    foreground: string
    background: string
    ratio: string
    passesAa: boolean
  }[]
}

/** doc/02 §8.3 `ThemeCatalogSnapshot` 中桌面外壳需要的部分。 */
export interface ThemeCatalogSnapshot {
  revision: number
  /** 用户设置的主题偏好（system 或具体主题）。 */
  preference: ThemePreference
  preferredLightTheme: ThemeId
  preferredDarkTheme: ThemeId
  /** 合并系统深浅色后最终生效的主题 ID。 */
  activeThemeId: ThemeId
  appearance: Appearance
  /** 生效主题继承的内置基线。 */
  extends: BuiltinThemeId
  density: Density
  themes: ThemeDescriptor[]
  /** 宿主已校验、合并后的最终语义变量；插件主题以 CSS 变量覆写到 :root。 */
  resolvedTokens: Record<string, string>
  /** 主题目录级的非阻塞协议/兼容性警告。 */
  warnings?: readonly string[]
  /** 如后端给出装饰属性则以快照为准，否则由基线推导。 */
  sidebarIndicator?: SidebarIndicator
  focusStyle?: FocusStyle
}

export interface AppearanceUpdate {
  preference?: ThemePreference
  preferredLightTheme?: ThemeId
  preferredDarkTheme?: ThemeId
  density?: Density
}

// ---------------------------------------------------------------------------
// 失效通知与端口
// ---------------------------------------------------------------------------

export type ShellTopic = 'navigation' | 'notifications' | 'theme' | 'search'

/** 后端读模型 revision 变化时的轻量失效通知；外壳据此重新拉取快照。 */
export interface ShellInvalidationEvent {
  topic: ShellTopic
  revision?: number
}

/**
 * 外壳数据端口。真实适配器在 `src/api/client.ts` 中实现并注入 App。
 * - `loadNavigation` 必填；其余能力缺失时 UI 显示明确的未接入状态。
 * - `subscribe` 返回退订函数；App 卸载时一定会调用。
 */
export interface ShellPort {
  loadNavigation(): Promise<ShellNavigationSnapshot>
  search?(query: string, signal?: AbortSignal): Promise<ShellSearchResponse>
  loadNotifications?(options?: { limit?: number }): Promise<ShellNotificationSnapshot>
  markNotificationsRead?(ids: readonly string[]): Promise<ShellNotificationSnapshot>
  /** 将全部未读通知标为已读（含尚未加载到列表中的条目）。 */
  markAllNotificationsRead?(): Promise<ShellNotificationSnapshot>
  loadThemeCatalog?(): Promise<ThemeCatalogSnapshot>
  updateAppearance?(update: AppearanceUpdate): Promise<ThemeCatalogSnapshot>
  reloadPlugin?(registrationId: string): Promise<void>
  subscribe?(listener: (event: ShellInvalidationEvent) => void): () => void
}

// ---------------------------------------------------------------------------
// 内置主题与默认值（与 doc/04 令牌一致）
// ---------------------------------------------------------------------------

export const BUILTIN_THEMES: readonly ThemeDescriptor[] = [
  {
    id: 'notion-linear',
    name: 'Notion · Linear',
    appearance: 'light',
    extends: 'notion-linear',
    source: 'builtin',
  },
  {
    id: 'cyberpunk-2077',
    name: 'Cyberpunk 2077',
    appearance: 'dark',
    extends: 'cyberpunk-2077',
    source: 'builtin',
  },
]

export const DEFAULT_APPEARANCE = {
  preference: 'system' as ThemePreference,
  preferredLightTheme: 'notion-linear' as ThemeId,
  preferredDarkTheme: 'cyberpunk-2077' as ThemeId,
  density: 'comfortable' as Density,
}

export function isBuiltinThemeId(id: string): id is BuiltinThemeId {
  return id === 'notion-linear' || id === 'cyberpunk-2077'
}

export function builtinThemeForAppearance(appearance: Appearance): BuiltinThemeId {
  return appearance === 'dark' ? 'cyberpunk-2077' : 'notion-linear'
}
