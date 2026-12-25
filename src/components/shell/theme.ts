import {
  BUILTIN_THEMES,
  builtinThemeForAppearance,
  isBuiltinThemeId,
  type Appearance,
  type BuiltinThemeId,
  type Density,
  type FocusStyle,
  type SidebarIndicator,
  type ThemeDescriptor,
  type ThemeId,
  type ThemePreference,
} from './contracts'

/** 系统深浅色媒体查询（doc/04 §2）。 */
export const SYSTEM_DARK_QUERY = '(prefers-color-scheme: dark)'

export const ROOT_THEME_ATTRIBUTES = [
  'data-theme',
  'data-theme-id',
  'data-appearance',
  'data-density',
  'data-sidebar-indicator',
  'data-focus-style',
] as const

export interface ResolvedTheme {
  /** 最终生效的完整主题 ID（内置 ID 或 `plugin:<manifestId>:<themeId>`）。 */
  themeId: ThemeId
  /** 挂载 `:root[data-theme]` 的基线主题（插件主题取 `extends`）。 */
  baseTheme: BuiltinThemeId
  appearance: Appearance
  sidebarIndicator: SidebarIndicator
  focusStyle: FocusStyle
  isPlugin: boolean
  /** 所选主题缺失时已回退到对应深浅色的内置基线。 */
  fallbackApplied: boolean
}

export interface ResolveThemeInput {
  preference: ThemePreference
  preferredLightTheme: ThemeId
  preferredDarkTheme: ThemeId
  systemAppearance: Appearance
  themes: readonly ThemeDescriptor[]
  sidebarIndicator?: SidebarIndicator
  focusStyle?: FocusStyle
}

function getMediaQueryList(query: string): MediaQueryList | null {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return null
  try {
    return window.matchMedia(query)
  } catch {
    return null
  }
}

/** 读取系统当前深浅色；无法检测时按浅色处理（与默认浅色首选主题一致）。 */
export function readSystemAppearance(): Appearance {
  const mql = getMediaQueryList(SYSTEM_DARK_QUERY)
  return mql?.matches ? 'dark' : 'light'
}

/**
 * 订阅系统深浅色变化；返回退订函数。
 * 同时兼容 addEventListener 与旧版 addListener（Windows WebView2 两者均可用）。
 */
export function watchSystemAppearance(onChange: (appearance: Appearance) => void): () => void {
  const mql = getMediaQueryList(SYSTEM_DARK_QUERY)
  if (!mql) return () => {}
  const handler = (event?: { matches?: boolean }) => {
    const matches = typeof event?.matches === 'boolean' ? event.matches : Boolean(mql.matches)
    onChange(matches ? 'dark' : 'light')
  }
  if (typeof mql.addEventListener === 'function') {
    mql.addEventListener('change', handler)
    return () => mql.removeEventListener('change', handler)
  }
  if (typeof mql.addListener === 'function') {
    mql.addListener(handler)
    return () => mql.removeListener(handler)
  }
  return () => {}
}

function builtinDescriptor(id: BuiltinThemeId): ThemeDescriptor {
  return BUILTIN_THEMES.find((theme) => theme.id === id) ?? BUILTIN_THEMES[0]
}

/** 在目录中查找主题；内置主题即使在目录缺失时也始终可用。 */
export function findThemeDescriptor(id: string, themes: readonly ThemeDescriptor[]): ThemeDescriptor | null {
  const found = themes.find((theme) => theme.id === id)
  if (found) return found
  if (isBuiltinThemeId(id)) return builtinDescriptor(id)
  return null
}

/**
 * 解析最终生效主题：
 * - `system` 时根据 prefers-color-scheme 选择浅色/深色首选主题；
 * - 所选或首选主题缺失/被移除时回退到对应深浅色的内置基线（不阻塞、不报错）；
 * - 装饰属性默认跟随基线：Cyberpunk → 左侧强调条 + 电光青双环；Notion → 胶囊选中 + 实线焦点环。
 */
export function resolveTheme(input: ResolveThemeInput): ResolvedTheme {
  const { preference, preferredLightTheme, preferredDarkTheme, systemAppearance, themes } = input
  let fallbackApplied = false
  let descriptor: ThemeDescriptor | null

  if (preference === 'system') {
    const preferred = systemAppearance === 'dark' ? preferredDarkTheme : preferredLightTheme
    descriptor = findThemeDescriptor(preferred, themes)
    if (!descriptor) {
      fallbackApplied = true
      const fallbackId = builtinThemeForAppearance(systemAppearance)
      descriptor = builtinDescriptor(fallbackId)
    }
  } else {
    descriptor = findThemeDescriptor(preference, themes)
    if (!descriptor) {
      fallbackApplied = true
      descriptor = builtinDescriptor(builtinThemeForAppearance(systemAppearance))
    }
  }

  const baseTheme: BuiltinThemeId = isBuiltinThemeId(descriptor.extends)
    ? descriptor.extends
    : builtinThemeForAppearance(descriptor.appearance)
  const sidebarIndicator: SidebarIndicator =
    input.sidebarIndicator ?? (baseTheme === 'cyberpunk-2077' ? 'bar' : 'pill')
  const focusStyle: FocusStyle = input.focusStyle ?? (baseTheme === 'cyberpunk-2077' ? 'dual-ring' : 'outline-glow')

  return {
    themeId: descriptor.id,
    baseTheme,
    appearance: descriptor.appearance,
    sidebarIndicator,
    focusStyle,
    isPlugin: descriptor.source === 'plugin',
    fallbackApplied,
  }
}

// ---------------------------------------------------------------------------
// 挂载到 :root
// ---------------------------------------------------------------------------

const SAFE_TOKEN_NAME = /^--[a-z0-9-]+$/i
// 拒绝任何可能形成额外声明/外链的 CSS 值；颜色、阴影、字体栈不受影响。
const UNSAFE_TOKEN_VALUE = /(url\s*\(|@import|[;{}<>\\]|expression\s*\()/i

const appliedTokenKeys = new WeakMap<Element, string[]>()

/** `Element` 本身不声明 style；`:root` 与 SVG 根节点都带内联样式。 */
function rootStyle(root: Element): CSSStyleDeclaration {
  return (root as HTMLElement | SVGElement).style
}

/**
 * 将解析后的主题与密度写到 `:root` 属性（doc/04 §2、§4.7、§12.1）。
 * 只有插件主题且未回退时才以 CSS 变量形式覆写 `resolvedTokens`；内置主题完全由
 * `cyberpunk-2077.css` / `notion-linear.css` 的 `:root[data-theme]` 基线提供。
 */
export function applyThemeToRoot(
  resolved: ResolvedTheme,
  density: Density,
  resolvedTokens?: Record<string, string> | null,
  target?: Element,
): string[] {
  const root = target ?? document.documentElement
  const style = rootStyle(root)
  const previous = appliedTokenKeys.get(root) ?? []
  for (const key of previous) style.removeProperty(key)

  root.setAttribute('data-theme', resolved.baseTheme)
  root.setAttribute('data-theme-id', resolved.themeId)
  root.setAttribute('data-appearance', resolved.appearance)
  root.setAttribute('data-density', density)
  root.setAttribute('data-sidebar-indicator', resolved.sidebarIndicator)
  root.setAttribute('data-focus-style', resolved.focusStyle)

  const applied: string[] = []
  if (resolved.isPlugin && !resolved.fallbackApplied && resolvedTokens) {
    for (const [name, rawValue] of Object.entries(resolvedTokens)) {
      if (!SAFE_TOKEN_NAME.test(name)) continue
      if (typeof rawValue !== 'string') continue
      const value = rawValue.trim()
      if (value.length === 0 || value.length > 256) continue
      if (UNSAFE_TOKEN_VALUE.test(value)) continue
      style.setProperty(name, value)
      applied.push(name)
    }
  }
  appliedTokenKeys.set(root, applied)
  return applied
}

/** 移除主题挂载属性与已覆写的变量（主要供卸载清理与测试隔离）。 */
export function clearThemeFromRoot(target?: Element): void {
  const root = target ?? document.documentElement
  const style = rootStyle(root)
  const previous = appliedTokenKeys.get(root) ?? []
  for (const key of previous) style.removeProperty(key)
  appliedTokenKeys.set(root, [])
  for (const attribute of ROOT_THEME_ATTRIBUTES) root.removeAttribute(attribute)
}

/** 读取当前主题在 :root 上声明的日志行高（用于虚拟滚动测量）；不可用时返回回退值。 */
export function readLogLineHeight(element: Element | null, fallback: number): number {
  if (!element || typeof window === 'undefined' || typeof window.getComputedStyle !== 'function') return fallback
  try {
    const raw = window.getComputedStyle(element).getPropertyValue('--font-log-line')
    const parsed = Number.parseFloat(raw)
    return Number.isFinite(parsed) && parsed >= 12 ? parsed : fallback
  } catch {
    return fallback
  }
}
