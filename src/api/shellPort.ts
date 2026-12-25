/**
 * Adapter from the typed IPC client (`./client`) to the shell UI contract
 * (`src/components/shell/contracts.ts`).
 *
 * Only real backend data is mapped. Capabilities without a backend command or
 * with incompatible semantics are deliberately left `undefined` so the shell
 * renders its explicit "not connected" states instead of fabricated data:
 * - `search`: no search command exists.
 * - `loadNotifications` / `markNotificationsRead` / `markAllNotificationsRead`:
 *   the backend only exposes a monotonic notification read cursor and cannot
 *   represent per-notification read state or arbitrary id sets.
 * - `reloadPlugin`: no plugin reload command exists.
 * - Plugin themes, plugin theme descriptors and resolved plugin tokens are not
 *   persisted; the theme catalog therefore exposes builtin themes only and
 *   rejects plugin theme updates explicitly.
 */
import { listen } from '@tauri-apps/api/event'
import type { UnlistenFn } from '@tauri-apps/api/event'

import {
  BUILTIN_THEMES,
  type Appearance,
  type AppearanceUpdate,
  type BuiltinThemeId,
  type Density,
  type NavigationItem as ShellNavigationItem,
  type PluginSidebarEntry as ShellPluginSidebarEntry,
  type ShellNavigationSnapshot,
  type ShellPort,
  type ThemeCatalogSnapshot,
  type ThemePreference,
} from '@/components/shell/contracts'

import {
  IpcErrorException,
  getAppearanceSettings,
  getShellNavigation,
  updateAppearanceSettings,
  type AppearanceSettings,
  type Density as BackendDensity,
  type IpcError,
  type NavigationItem as ClientNavigationItem,
  type PluginSidebarEntry as ClientPluginSidebarEntry,
  type ShellNavigationSnapshot as ClientShellNavigationSnapshot,
  type ThemePreference as BackendThemePreference,
  type UpdateAppearanceSettingsRequest,
} from './client'

export interface ShellPortOptions {
  /**
   * Reads the OS/color-scheme appearance used to resolve `theme: 'system'`
   * into the effective builtin theme. Defaults to `prefers-color-scheme`.
   */
  getSystemAppearance?: () => Appearance
}

const BUILTIN_THEME_IDS: readonly BuiltinThemeId[] = ['notion-linear', 'cyberpunk-2077']

function isBuiltinThemeId(value: string): value is BuiltinThemeId {
  return (BUILTIN_THEME_IDS as readonly string[]).includes(value)
}

function validationError(message: string, detail: string): IpcErrorException {
  const payload: IpcError = {
    code: 'validation',
    message,
    detail,
    retryable: false,
  }
  return new IpcErrorException(payload)
}

function detectSystemAppearance(): Appearance {
  if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'
  }
  return 'light'
}

function mapNavigationItem(item: ClientNavigationItem): ShellNavigationItem {
  return {
    id: item.id,
    kind: item.kind,
    name: item.name,
    availability: item.available ? 'available' : 'unavailable',
    summaryKind: item.summaryKind,
    activeCount: item.activeCount,
    // The backend read model exposes boolean presence flags rather than counts.
    queuedCount: item.queued ? 1 : 0,
    attentionCount: item.attention ? 1 : 0,
  }
}

function mapPluginSidebarEntry(entry: ClientPluginSidebarEntry): ShellPluginSidebarEntry {
  const mapped: ShellPluginSidebarEntry = {
    registrationId: entry.registrationId,
    viewId: entry.viewId,
    title: entry.title,
    // Backend order is nullable; 0 keeps the declaration order without inventing a rank.
    order: entry.order ?? 0,
    availability: entry.available ? 'available' : 'unavailable',
  }
  if (entry.icon !== null && entry.icon !== undefined) {
    mapped.icon = entry.icon
  }
  return mapped
}

function mapNavigationSnapshot(source: ClientShellNavigationSnapshot): ShellNavigationSnapshot {
  return {
    revision: source.revision,
    items: source.items.map(mapNavigationItem),
    pluginSidebarEntries: source.pluginSidebarEntries.map(mapPluginSidebarEntry),
    gatewayNav: {
      status: source.gatewayNav.status,
      activeCircuitAlerts: source.gatewayNav.activeAlerts,
    },
  }
}

function toBackendThemePreference(preference: ThemePreference): BackendThemePreference {
  if (preference === 'system' || isBuiltinThemeId(preference)) {
    return preference
  }
  throw validationError(
    `theme preference "${preference}" is not supported by the backend yet`,
    'unsupported_theme',
  )
}

function toBackendBuiltinTheme(value: ThemePreference, field: string): BuiltinThemeId {
  if (isBuiltinThemeId(value)) {
    return value
  }
  throw validationError(
    `${field} "${value}" is not supported by the backend yet`,
    'unsupported_theme',
  )
}

function toBackendDensity(value: Density): BackendDensity {
  if (value === 'comfortable' || value === 'compact') {
    return value
  }
  throw validationError(`density "${String(value)}" is not supported`, 'invalid_density')
}

function toUpdateRequest(update: AppearanceUpdate): UpdateAppearanceSettingsRequest {
  const request: UpdateAppearanceSettingsRequest = {}
  if (update.preference !== undefined) {
    request.theme = toBackendThemePreference(update.preference)
  }
  if (update.preferredLightTheme !== undefined) {
    request.preferredLightTheme = toBackendBuiltinTheme(
      update.preferredLightTheme,
      'preferredLightTheme',
    )
  }
  if (update.preferredDarkTheme !== undefined) {
    request.preferredDarkTheme = toBackendBuiltinTheme(
      update.preferredDarkTheme,
      'preferredDarkTheme',
    )
  }
  if (update.density !== undefined) {
    request.density = toBackendDensity(update.density)
  }
  return request
}

function builtinThemeAppearance(themeId: BuiltinThemeId): Appearance {
  return themeId === 'cyberpunk-2077' ? 'dark' : 'light'
}

function toThemeCatalog(
  settings: AppearanceSettings,
  systemAppearance: Appearance,
): ThemeCatalogSnapshot {
  const activeThemeId: BuiltinThemeId =
    settings.theme === 'system'
      ? systemAppearance === 'dark'
        ? settings.preferredDarkTheme
        : settings.preferredLightTheme
      : settings.theme
  return {
    revision: settings.revision,
    preference: settings.theme,
    preferredLightTheme: settings.preferredLightTheme,
    preferredDarkTheme: settings.preferredDarkTheme,
    activeThemeId,
    appearance: builtinThemeAppearance(activeThemeId),
    // Both builtin themes extend themselves (see BUILTIN_THEMES).
    extends: activeThemeId,
    density: settings.density,
    themes: BUILTIN_THEMES.map((theme) => ({ ...theme })),
    // Backend does not persist plugin token overrides yet.
    resolvedTokens: {},
  }
}

/**
 * Builds the shell data port backed by the real Tauri IPC commands.
 *
 * Integration: `const port = createShellPort()` and pass it to `<App port={port} />`.
 * Call `port.subscribe?.(listener)` through the shell invalidation hook; the
 * returned unsubscribe function removes the Rust-emitted `pm-navigate` listener.
 */
export function createShellPort(options: ShellPortOptions = {}): ShellPort {
  const getSystemAppearance = options.getSystemAppearance ?? detectSystemAppearance

  return {
    async loadNavigation(): Promise<ShellNavigationSnapshot> {
      return mapNavigationSnapshot(await getShellNavigation())
    },

    async loadThemeCatalog(): Promise<ThemeCatalogSnapshot> {
      return toThemeCatalog(await getAppearanceSettings(), getSystemAppearance())
    },

    async updateAppearance(update: AppearanceUpdate): Promise<ThemeCatalogSnapshot> {
      const request = toUpdateRequest(update)
      return toThemeCatalog(await updateAppearanceSettings(request), getSystemAppearance())
    },

    subscribe(listener): () => void {
      // The backend currently emits only `pm-navigate` (notification activation
      // / secondary launch). It maps to a navigation invalidation because the
      // shell contract exposes no route callback; revision events for other
      // topics are not emitted by the backend yet.
      let active = true
      let unlisten: UnlistenFn | null = null
      void listen<string>('pm-navigate', () => {
        if (active) {
          listener({ topic: 'navigation' })
        }
      }).then(
        (stop) => {
          if (active) {
            unlisten = stop
          } else {
            // Unsubscribed before Tauri finished registering the listener.
            stop()
          }
        },
        () => {
          // No Tauri event bridge (e.g. plain browser preview): nothing to clean up.
        },
      )
      return () => {
        if (!active) return
        active = false
        if (unlisten) {
          const stop = unlisten
          unlisten = null
          stop()
        }
      }
    },
  }
}
