import type { PluginThemeCatalog, PluginThemeCatalogEntry } from '@/api/client'
import type { PagesPort } from '@/components/pages/port'
import {
  BUILTIN_THEMES,
  builtinThemeForAppearance,
  type AppearanceUpdate,
  type ShellPort,
  type ThemeCatalogSnapshot,
  type ThemeDescriptor,
} from '@/components/shell/contracts'

export interface PluginThemeCapabilities {
  getPluginThemeCatalog?(): Promise<PluginThemeCatalog>
  reloadPlugin?(request: { registrationId: string }): Promise<{ reloaded: boolean; warnings?: string[] }>
}

function globalThemeId(theme: PluginThemeCatalogEntry): ThemeDescriptor['id'] {
  // 8.1 的目录项以局部 id + 所属 manifest 表达身份；兼容后续可能直接
  // 返回 globalId 的读模型，但前端不依赖新增字段才能工作。
  const explicit = (theme as PluginThemeCatalogEntry & { globalId?: unknown }).globalId
  if (typeof explicit === 'string' && explicit.startsWith('plugin:')) {
    return explicit as ThemeDescriptor['id']
  }
  const owner = theme.pluginManifestId ?? theme.pluginRegistrationId ?? 'unknown'
  return `plugin:${owner}:${theme.id}`
}

function descriptor(theme: PluginThemeCatalogEntry): ThemeDescriptor {
  return {
    id: globalThemeId(theme),
    name: theme.name,
    appearance: theme.appearance === 'dark' ? 'dark' : 'light',
    extends: theme.extends === 'cyberpunk-2077' ? 'cyberpunk-2077' : 'notion-linear',
    source: 'plugin',
    pluginName: theme.pluginManifestId ?? undefined,
    warnings: theme.warnings,
    contrast: theme.contrast,
  }
}

/** 以目录事实计算当前主题；缺失插件主题只返回内置基线和空 tokens。 */
export function pluginThemeSnapshot(
  base: ThemeCatalogSnapshot,
  catalog: PluginThemeCatalog,
): ThemeCatalogSnapshot {
  const pluginThemes = catalog.themes.map(descriptor)
  const requested = base.preference === 'system'
    ? base.appearance === 'dark'
      ? base.preferredDarkTheme
      : base.preferredLightTheme
    : base.preference
  const selected = catalog.themes.find((theme) => globalThemeId(theme) === requested)
  if (!selected) {
    const fallback = base.activeThemeId === 'notion-linear' || base.activeThemeId === 'cyberpunk-2077'
      ? base.activeThemeId
      : builtinThemeForAppearance(base.appearance)
    return {
      ...base,
      activeThemeId: fallback,
      extends: fallback,
      appearance: fallback === 'cyberpunk-2077' ? 'dark' : 'light',
      themes: [...BUILTIN_THEMES.map((theme) => ({ ...theme })), ...pluginThemes],
      resolvedTokens: {},
      warnings: catalog.warnings,
    }
  }
  const active = descriptor(selected)
  return {
    ...base,
    activeThemeId: active.id,
    extends: active.extends,
    appearance: active.appearance,
    themes: [...BUILTIN_THEMES.map((theme) => ({ ...theme })), ...pluginThemes],
    resolvedTokens: { ...selected.tokens },
    warnings: [...catalog.warnings, ...selected.warnings],
  }
}

/**
 * 组件侧组合 ShellPort，不修改 8.1 的 src/api 适配器。主题选择仍调用原
 * updateAppearance；后端拒绝插件 ID 时由 useAppearance 回滚并显示真实错误。
 */
export function withPluginShellCapabilities(
  base: ShellPort,
  capabilities: PluginThemeCapabilities | PagesPort | null,
): ShellPort {
  if (!capabilities) return base
  const combined: ShellPort = { ...base }
  if (base.loadThemeCatalog && capabilities.getPluginThemeCatalog) {
    const loadBase = base.loadThemeCatalog.bind(base)
    const loadPlugins = capabilities.getPluginThemeCatalog.bind(capabilities)
    combined.loadThemeCatalog = async () => {
      const snapshot = await loadBase()
      const catalog = await loadPlugins()
      return pluginThemeSnapshot(snapshot, catalog)
    }
  }
  if (capabilities.reloadPlugin) {
    const reload = capabilities.reloadPlugin.bind(capabilities)
    combined.reloadPlugin = async (registrationId: string) => {
      const outcome = await reload({ registrationId })
      if (!outcome.reloaded) {
        throw new Error(outcome.warnings?.join('；') || '后端未接受插件重载。')
      }
    }
  }
  return combined
}

export type { AppearanceUpdate }
