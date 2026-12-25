import { render } from '@testing-library/react'
import { vi } from 'vitest'

import { App } from '@/App'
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
// App 渲染助手
// ---------------------------------------------------------------------------

export function renderApp(port: ShellPort | null = null, path = '/dashboard') {
  window.history.replaceState(null, '', path)
  return render(<App port={port} />)
}
