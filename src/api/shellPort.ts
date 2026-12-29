/**
 * Adapter from the typed IPC client (`./client`) to the shell UI contract
 * (`src/components/shell/contracts.ts`).
 *
 * Only real backend data is mapped:
 * - `loadNavigation` reads the shell navigation read model.
 * - `search` queries live registrations, plugin sidebar pages declared in the
 *   stored plugin manifests and activity rows; `modelAlias` / `caller` results
 *   are not persisted by the backend yet and are never fabricated. An aborted
 *   `AbortSignal` rejects with `AbortError` and suppresses the late result.
 * - `loadNotifications` / `markNotificationsRead` / `markAllNotificationsRead`
 *   use the notification-only paginated backend query and persisted read state
 *   (per-id reads plus the monotonic mark-all cursor). They never treat other
 *   activities as notifications.
 * - `loadThemeCatalog` / `updateAppearance` map the persisted appearance
 *   settings. Plugin theme IDs (`plugin:<manifestId>:<themeId>`) of a valid
 *   shape are passed through to the backend, which validates them against
 *   live registered plugins; the shell's plugin capability wrapper merges the
 *   plugin theme catalogue and resolved tokens on top of this snapshot.
 * - `subscribe` maps `pm-navigate` to a navigation invalidation and cleans up
 *   the Tauri listener (including unsubscribe-before-registration).
 *
 * Capabilities without a backend command stay `undefined` so the shell renders
 * its explicit "not connected" states: `reloadPlugin` has no reload command.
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
  type PluginThemeId,
  type ShellNavigationSnapshot,
  type ShellNotificationItem,
  type ShellNotificationSnapshot,
  type ShellPort,
  type ShellSearchResponse as ContractShellSearchResponse,
  type ShellSearchResult as ContractShellSearchResult,
  type ThemeCatalogSnapshot,
  type ThemeId,
  type ThemePreference,
} from '@/components/shell/contracts'

import {
  IpcErrorException,
  getAppearanceSettings,
  getNotificationPage,
  getShellNavigation,
  markNotificationIdsRead,
  markNotificationsRead as markNotificationsThrough,
  searchShell,
  updateAppearanceSettings,
  type AppearanceSettings,
  type Density as BackendDensity,
  type IpcError,
  type NavigationItem as ClientNavigationItem,
  type NotificationPage,
  type NotificationQuery,
  type PluginSidebarEntry as ClientPluginSidebarEntry,
  type ShellNavigationSnapshot as ClientShellNavigationSnapshot,
  type ShellSearchResponse as ClientShellSearchResponse,
  type ShellSearchResult as ClientShellSearchResult,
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

// Mirrors the manifest/theme schema bounds: manifestId is a lowercase package
// identity and themeId is a lowercase slot identity, separated by single colons.
const PLUGIN_THEME_ID_PATTERN =
  /^plugin:[a-z0-9][a-z0-9._-]{0,127}:[a-z0-9_-]{1,64}$/

function isBuiltinThemeId(value: string): value is BuiltinThemeId {
  return (BUILTIN_THEME_IDS as readonly string[]).includes(value)
}

function isPluginThemeId(value: string): value is PluginThemeId {
  return PLUGIN_THEME_ID_PATTERN.test(value)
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

type BackendPreferredTheme = NonNullable<
  UpdateAppearanceSettingsRequest['preferredLightTheme']
>

function toBackendThemePreference(preference: ThemePreference): BackendThemePreference {
  if (preference === 'system' || isBuiltinThemeId(preference)) {
    return preference
  }
  if (isPluginThemeId(preference)) {
    // The backend accepts plugin:<manifestId>:<themeId> and validates it
    // against the live plugin theme catalog; the client DTO type predates it.
    return preference as unknown as BackendThemePreference
  }
  throw validationError(
    `theme preference "${preference}" is not a valid theme id`,
    'unsupported_theme',
  )
}

function toBackendPreferredTheme(
  value: ThemePreference,
  field: string,
): BackendPreferredTheme {
  if (isBuiltinThemeId(value)) {
    return value
  }
  if (isPluginThemeId(value)) {
    return value as unknown as BackendPreferredTheme
  }
  throw validationError(
    `${field} "${value}" is not a valid theme id`,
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
    request.preferredLightTheme = toBackendPreferredTheme(
      update.preferredLightTheme,
      'preferredLightTheme',
    )
  }
  if (update.preferredDarkTheme !== undefined) {
    request.preferredDarkTheme = toBackendPreferredTheme(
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
  // Runtime settings may hold plugin theme IDs even though the generated IPC
  // DTO type only lists builtins; the backend validates and persists them.
  const preference = settings.theme as ThemePreference
  const preferredLightTheme = settings.preferredLightTheme as ThemeId
  const preferredDarkTheme = settings.preferredDarkTheme as ThemeId
  const activeThemeId: ThemeId =
    preference === 'system'
      ? systemAppearance === 'dark'
        ? preferredDarkTheme
        : preferredLightTheme
      : preference
  return {
    revision: settings.revision,
    preference,
    preferredLightTheme,
    preferredDarkTheme,
    activeThemeId,
    appearance: isBuiltinThemeId(activeThemeId)
      ? builtinThemeAppearance(activeThemeId)
      : 'light',
    // Builtin themes extend themselves; plugin themes are resolved against
    // the plugin catalogue by the shell capability wrapper.
    extends: isBuiltinThemeId(activeThemeId) ? activeThemeId : 'notion-linear',
    density: settings.density,
    themes: BUILTIN_THEMES.map((theme) => ({ ...theme })),
    // Backend does not persist plugin token overrides yet.
    resolvedTokens: {},
  }
}

function mapSearchResult(result: ClientShellSearchResult): ContractShellSearchResult {
  const mapped: ContractShellSearchResult = {
    id: result.id,
    category: result.category,
    title: result.title,
    path: result.path,
  }
  if (result.subtitle !== undefined) mapped.subtitle = result.subtitle
  if (result.icon !== undefined) mapped.icon = result.icon
  if (result.kind !== undefined) mapped.kind = result.kind
  return mapped
}

function mapSearchResponse(response: ClientShellSearchResponse): ContractShellSearchResponse {
  return {
    query: response.query,
    results: response.results.map(mapSearchResult),
    truncated: response.truncated,
  }
}

function mapNotificationItem(
  item: NotificationPage['items'][number],
): ShellNotificationItem {
  const mapped: ShellNotificationItem = {
    id: String(item.id),
    title: item.title,
    level: item.level,
    createdAt: item.createdAt,
    read: item.read,
  }
  if (item.body !== null && item.body !== undefined && item.body.length > 0) {
    mapped.body = item.body
  }
  if (item.targetPath !== null && item.targetPath !== undefined && item.targetPath.length > 0) {
    mapped.targetPath = item.targetPath
  }
  return mapped
}

function mapNotificationPage(page: NotificationPage): ShellNotificationSnapshot {
  return {
    revision: page.revision,
    unreadCount: page.unreadCount,
    items: page.items.map(mapNotificationItem),
  }
}

function abortError(): Error {
  const error = new Error('search aborted')
  error.name = 'AbortError'
  return error
}

function runAbortableSearch(
  query: string,
  signal?: AbortSignal,
): Promise<ClientShellSearchResponse> {
  if (signal?.aborted) return Promise.reject(abortError())
  if (!signal) return searchShell(query)
  return new Promise((resolve, reject) => {
    let settled = false
    const onAbort = () => {
      if (settled) return
      settled = true
      reject(abortError())
    }
    signal.addEventListener('abort', onAbort, { once: true })
    const cleanup = () => signal.removeEventListener('abort', onAbort)
    searchShell(query).then(
      (response) => {
        if (settled) return
        settled = true
        cleanup()
        resolve(response)
      },
      (error: unknown) => {
        if (settled) return
        settled = true
        cleanup()
        reject(error)
      },
    )
  })
}

const NOTIFICATION_ID_PATTERN = /^[1-9]\d*$/

function parseNotificationIds(ids: readonly string[]): number[] {
  const unique = new Set<number>()
  for (const raw of ids) {
    if (typeof raw !== 'string' || !NOTIFICATION_ID_PATTERN.test(raw)) {
      throw validationError(
        `invalid notification id "${String(raw)}"`,
        'invalid_notification_ids',
      )
    }
    const value = Number(raw)
    if (!Number.isSafeInteger(value)) {
      throw validationError(
        `invalid notification id "${raw}"`,
        'invalid_notification_ids',
      )
    }
    unique.add(value)
  }
  return Array.from(unique)
}

function toNotificationQuery(limit?: number): NotificationQuery {
  return limit === undefined ? {} : { limit }
}

export interface ShellInvalidationEvent {
  revision: number
  scopes: string[]
}

/**
 * Subscribes to backend `pm-invalidation` events (post-commit read-model
 * revisions). Follows the same cleanup contract as `navigationEvents.ts`:
 * unsubscribing before Tauri finishes registering the listener unregisters it
 * as soon as registration completes, and a missing event bridge is ignored.
 */
export async function subscribeInvalidation(
  listener: (event: ShellInvalidationEvent) => void,
): Promise<() => void> {
  let active = true
  let unlisten: UnlistenFn | null = null
  try {
    const stop = await listen<ShellInvalidationEvent>('pm-invalidation', (event) => {
      if (!active) return
      const payload = event.payload
      if (!payload || typeof payload.revision !== 'number') return
      const scopes = Array.isArray(payload.scopes)
        ? payload.scopes.filter((scope): scope is string => typeof scope === 'string')
        : []
      listener({ revision: payload.revision, scopes })
    })
    if (active) {
      unlisten = stop
    } else {
      // Unsubscribed before Tauri finished registering the listener.
      stop()
    }
  } catch {
    // No Tauri event bridge (e.g. plain browser preview): nothing to clean up.
  }
  return () => {
    if (!active) return
    active = false
    if (unlisten) {
      const stop = unlisten
      unlisten = null
      stop()
    }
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
  const loadNotificationSnapshot = async (limit?: number): Promise<ShellNotificationSnapshot> =>
    mapNotificationPage(await getNotificationPage(toNotificationQuery(limit)))

  return {
    async loadNavigation(): Promise<ShellNavigationSnapshot> {
      return mapNavigationSnapshot(await getShellNavigation())
    },

    search(query: string, signal?: AbortSignal): Promise<ContractShellSearchResponse> {
      return runAbortableSearch(query, signal).then(mapSearchResponse)
    },

    loadNotifications(loadOptions?: { limit?: number }): Promise<ShellNotificationSnapshot> {
      return loadNotificationSnapshot(loadOptions?.limit)
    },

    async markNotificationsRead(ids: readonly string[]): Promise<ShellNotificationSnapshot> {
      const numericIds = parseNotificationIds(ids)
      if (numericIds.length === 0) {
        return loadNotificationSnapshot()
      }
      await markNotificationIdsRead(numericIds)
      return loadNotificationSnapshot()
    },

    async markAllNotificationsRead(): Promise<ShellNotificationSnapshot> {
      await markNotificationsThrough()
      return loadNotificationSnapshot()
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
