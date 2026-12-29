import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { Mock } from 'vitest'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

import type {
  AppearanceUpdate,
  ThemeCatalogSnapshot,
} from '@/components/shell/contracts'
import { IpcErrorException, type AppearanceSettings } from './client'
import { createShellPort, subscribeInvalidation } from './shellPort'

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }))

const invokeMock = invoke as unknown as Mock
const listenMock = listen as unknown as Mock

const LIGHT_SETTINGS: AppearanceSettings = {
  revision: 5,
  theme: 'system',
  preferredLightTheme: 'notion-linear',
  preferredDarkTheme: 'cyberpunk-2077',
  density: 'compact',
}

describe('createShellPort', () => {
  beforeEach(() => {
    invokeMock.mockReset()
    listenMock.mockReset()
  })

  it('maps backend navigation fields onto the shell contract', async () => {
    invokeMock.mockResolvedValue({
      revision: 12,
      items: [
        {
          id: 'reg-task',
          kind: 'task',
          manifestId: 'demo.task',
          name: 'Demo Task',
          available: true,
          summaryKind: 'waiting',
          activeCount: 0,
          queued: true,
          attention: false,
        },
        {
          id: 'reg-service',
          kind: 'service',
          manifestId: 'demo.service',
          name: 'Demo Service',
          available: false,
          summaryKind: 'unavailable',
          activeCount: 1,
          queued: false,
          attention: true,
        },
      ],
      pluginSidebarEntries: [
        {
          registrationId: 'reg-plugin',
          viewId: 'overview',
          title: 'Plugin Overview',
          icon: null,
          order: null,
          available: true,
        },
        {
          registrationId: 'reg-plugin',
          viewId: 'settings',
          title: 'Plugin Settings',
          icon: 'settings',
          order: 3,
          available: false,
        },
      ],
      gatewayNav: { status: 'error', activeAlerts: 2 },
      unreadNotificationCount: 4,
      latestNotificationId: 99,
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const snapshot = await port.loadNavigation()

    expect(invokeMock).toHaveBeenCalledWith('get_shell_navigation', undefined)
    expect(snapshot).toEqual({
      revision: 12,
      items: [
        {
          id: 'reg-task',
          kind: 'task',
          name: 'Demo Task',
          availability: 'available',
          summaryKind: 'waiting',
          activeCount: 0,
          queuedCount: 1,
          attentionCount: 0,
        },
        {
          id: 'reg-service',
          kind: 'service',
          name: 'Demo Service',
          availability: 'unavailable',
          summaryKind: 'unavailable',
          activeCount: 1,
          queuedCount: 0,
          attentionCount: 1,
        },
      ],
      pluginSidebarEntries: [
        {
          registrationId: 'reg-plugin',
          viewId: 'overview',
          title: 'Plugin Overview',
          order: 0,
          availability: 'available',
        },
        {
          registrationId: 'reg-plugin',
          viewId: 'settings',
          title: 'Plugin Settings',
          icon: 'settings',
          order: 3,
          availability: 'unavailable',
        },
      ],
      gatewayNav: { status: 'error', activeCircuitAlerts: 2 },
    })
    expect('icon' in snapshot.pluginSidebarEntries[0]).toBe(false)
    expect('icon' in snapshot.items[0]).toBe(false)
    expect('manifestId' in snapshot.items[0]).toBe(false)
    expect('unreadNotificationCount' in snapshot).toBe(false)
  })

  it('maps empty backend data without inventing items or alerts', async () => {
    invokeMock.mockResolvedValue({
      revision: 0,
      items: [],
      pluginSidebarEntries: [],
      gatewayNav: { status: 'idle', activeAlerts: 0 },
      unreadNotificationCount: 0,
      latestNotificationId: null,
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    await expect(port.loadNavigation()).resolves.toEqual({
      revision: 0,
      items: [],
      pluginSidebarEntries: [],
      gatewayNav: { status: 'idle', activeCircuitAlerts: 0 },
    })
  })

  it('propagates typed IPC errors unchanged from navigation loading', async () => {
    invokeMock.mockRejectedValue({
      code: 'storage',
      message: 'database unavailable',
      detail: 'sqlite',
      retryable: false,
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const error = await port.loadNavigation().catch((cause: unknown) => cause)

    expect(error).toBeInstanceOf(IpcErrorException)
    expect((error as IpcErrorException).toJSON()).toEqual({
      code: 'storage',
      message: 'database unavailable',
      detail: 'sqlite',
      retryable: false,
    })
  })

  it('exposes real search and notification capabilities while leaving reloadPlugin unsupported', () => {
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    expect(typeof port.search).toBe('function')
    expect(typeof port.loadNotifications).toBe('function')
    expect(typeof port.markNotificationsRead).toBe('function')
    expect(typeof port.markAllNotificationsRead).toBe('function')
    expect(port.reloadPlugin).toBeUndefined()
  })

  it('maps shell search results from the real backend query', async () => {
    invokeMock.mockResolvedValue({
      query: 'backup',
      results: [
        {
          id: 'reg-task',
          category: 'registration',
          title: 'Daily Backup',
          subtitle: 'demo.backup',
          path: '/tasks/reg-task',
          kind: 'task',
        },
        {
          id: 'activity:7',
          category: 'activity',
          title: 'Backup failed',
          path: '/tasks/reg-task',
        },
      ],
      truncated: false,
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const response = await port.search!('backup')

    expect(invokeMock).toHaveBeenLastCalledWith('search_shell', { query: 'backup', limit: null })
    expect(response).toEqual({
      query: 'backup',
      results: [
        {
          id: 'reg-task',
          category: 'registration',
          title: 'Daily Backup',
          subtitle: 'demo.backup',
          path: '/tasks/reg-task',
          kind: 'task',
        },
        {
          id: 'activity:7',
          category: 'activity',
          title: 'Backup failed',
          path: '/tasks/reg-task',
        },
      ],
      truncated: false,
    })
  })

  it('propagates search IPC errors', async () => {
    invokeMock.mockRejectedValue({
      code: 'storage',
      message: 'search failed',
      detail: 'sqlite',
      retryable: false,
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const error = await port.search!('backup').catch((cause: unknown) => cause)

    expect(error).toBeInstanceOf(IpcErrorException)
    expect((error as IpcErrorException).toJSON()).toEqual({
      code: 'storage',
      message: 'search failed',
      detail: 'sqlite',
      retryable: false,
    })
  })

  it('does not call the backend when search is already aborted', async () => {
    const controller = new AbortController()
    controller.abort()
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const error = await port.search!('backup', controller.signal).catch((cause: unknown) => cause)

    expect(error).toMatchObject({ name: 'AbortError' })
    expect(invokeMock).not.toHaveBeenCalled()
  })

  it('aborts an in-flight search even if the backend resolves later', async () => {
    let resolveInvoke: ((value: unknown) => void) | undefined
    invokeMock.mockReturnValue(
      new Promise((resolve) => {
        resolveInvoke = resolve
      }),
    )
    const controller = new AbortController()
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const pending = port.search!('backup', controller.signal)
    controller.abort()

    await expect(pending).rejects.toMatchObject({ name: 'AbortError' })
    resolveInvoke?.({ query: 'backup', results: [], truncated: false })
    await Promise.resolve()
  })

  it('loads notification pages with persisted read state and omits absent optional fields', async () => {
    invokeMock.mockResolvedValue({
      revision: 9,
      items: [
        {
          id: 12,
          title: 'Backup failed',
          body: 'exit code 1',
          level: 'error',
          createdAt: '2026-01-02T00:00:00.000Z',
          read: false,
          targetPath: '/tasks/reg-task',
        },
        {
          id: 8,
          title: 'Info',
          body: null,
          level: 'info',
          createdAt: '2026-01-01T00:00:00.000Z',
          read: true,
          targetPath: null,
        },
      ],
      nextCursor: 8,
      unreadCount: 3,
      latestNotificationId: 12,
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const snapshot = await port.loadNotifications!({ limit: 2 })

    expect(invokeMock).toHaveBeenLastCalledWith('get_notifications', { query: { limit: 2 } })
    expect(snapshot).toEqual({
      revision: 9,
      unreadCount: 3,
      items: [
        {
          id: '12',
          title: 'Backup failed',
          body: 'exit code 1',
          level: 'error',
          createdAt: '2026-01-02T00:00:00.000Z',
          read: false,
          targetPath: '/tasks/reg-task',
        },
        {
          id: '8',
          title: 'Info',
          level: 'info',
          createdAt: '2026-01-01T00:00:00.000Z',
          read: true,
        },
      ],
    })
    expect('body' in snapshot.items[1]).toBe(false)
    expect('targetPath' in snapshot.items[1]).toBe(false)
  })

  it('maps empty notification pages without inventing notifications', async () => {
    invokeMock.mockResolvedValue({
      revision: 0,
      items: [],
      nextCursor: null,
      unreadCount: 0,
      latestNotificationId: null,
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    await expect(port.loadNotifications!()).resolves.toEqual({
      revision: 0,
      unreadCount: 0,
      items: [],
    })
    expect(invokeMock).toHaveBeenLastCalledWith('get_notifications', { query: {} })
  })

  it('propagates notification load errors', async () => {
    invokeMock.mockRejectedValue({
      code: 'storage',
      message: 'notification query failed',
      detail: 'sqlite',
      retryable: false,
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const error = await port.loadNotifications!().catch((cause: unknown) => cause)

    expect(error).toBeInstanceOf(IpcErrorException)
    expect((error as IpcErrorException).code).toBe('storage')
  })

  it('marks only the requested notification ids and returns the synced unread snapshot', async () => {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === 'mark_notification_ids_read') {
        return {
          revision: 11,
          readThroughId: 0,
          unreadNotificationCount: 1,
          latestNotificationId: 12,
        }
      }
      if (command === 'get_notifications') {
        return {
          revision: 11,
          items: [
            {
              id: 12,
              title: 'Backup failed',
              body: null,
              level: 'error',
              createdAt: '2026-01-02T00:00:00.000Z',
              read: false,
              targetPath: null,
            },
            {
              id: 8,
              title: 'Info',
              body: null,
              level: 'info',
              createdAt: '2026-01-01T00:00:00.000Z',
              read: true,
              targetPath: null,
            },
          ],
          nextCursor: null,
          unreadCount: 1,
          latestNotificationId: 12,
        }
      }
      throw new Error(`unexpected command ${command}`)
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const snapshot = await port.markNotificationsRead!(['8'])

    expect(invokeMock).toHaveBeenNthCalledWith(1, 'mark_notification_ids_read', { ids: [8] })
    expect(invokeMock).toHaveBeenNthCalledWith(2, 'get_notifications', { query: {} })
    expect(snapshot.unreadCount).toBe(1)
    expect(snapshot.items.find((item) => item.id === '8')?.read).toBe(true)
  })

  it('rejects malformed notification ids locally without calling the backend', async () => {
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    for (const ids of [['abc'], ['0'], ['-1'], ['1.5'], ['01']]) {
      const error = await port.markNotificationsRead!(ids).catch((cause: unknown) => cause)
      expect(error).toBeInstanceOf(IpcErrorException)
      expect((error as IpcErrorException).toJSON()).toMatchObject({
        code: 'validation',
        detail: 'invalid_notification_ids',
        retryable: false,
      })
    }
    expect(invokeMock).not.toHaveBeenCalled()
  })

  it('reloads without a mark call when given an empty id list', async () => {
    invokeMock.mockResolvedValue({
      revision: 3,
      items: [],
      nextCursor: null,
      unreadCount: 0,
      latestNotificationId: null,
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    await port.markNotificationsRead!([])

    expect(invokeMock).toHaveBeenCalledTimes(1)
    expect(invokeMock).toHaveBeenCalledWith('get_notifications', { query: {} })
  })

  it('propagates mark failures without claiming success', async () => {
    invokeMock.mockRejectedValueOnce({
      code: 'not_found',
      message: 'notification 99 was not found',
      retryable: false,
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const error = await port.markNotificationsRead!(['99']).catch((cause: unknown) => cause)

    expect(error).toBeInstanceOf(IpcErrorException)
    expect((error as IpcErrorException).toJSON()).toEqual({
      code: 'not_found',
      message: 'notification 99 was not found',
      retryable: false,
    })
    expect(invokeMock).toHaveBeenCalledTimes(1)
  })

  it('marks all notifications through the persisted cursor and reloads the snapshot', async () => {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === 'mark_notifications_read') {
        return {
          revision: 14,
          readThroughId: 12,
          unreadNotificationCount: 0,
          latestNotificationId: 12,
        }
      }
      if (command === 'get_notifications') {
        return {
          revision: 14,
          items: [
            {
              id: 12,
              title: 'Backup failed',
              body: null,
              level: 'error',
              createdAt: '2026-01-02T00:00:00.000Z',
              read: true,
              targetPath: null,
            },
          ],
          nextCursor: null,
          unreadCount: 0,
          latestNotificationId: 12,
        }
      }
      throw new Error(`unexpected command ${command}`)
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const snapshot = await port.markAllNotificationsRead!()

    expect(invokeMock).toHaveBeenNthCalledWith(1, 'mark_notifications_read', {
      throughActivityId: null,
    })
    expect(invokeMock).toHaveBeenNthCalledWith(2, 'get_notifications', { query: {} })
    expect(snapshot.unreadCount).toBe(0)
    expect(snapshot.items.every((item) => item.read)).toBe(true)
  })

  it('propagates mark-all failures without loading a fake all-read snapshot', async () => {
    invokeMock.mockRejectedValueOnce({
      code: 'storage',
      message: 'cursor write failed',
      retryable: false,
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const error = await port.markAllNotificationsRead!().catch((cause: unknown) => cause)

    expect(error).toBeInstanceOf(IpcErrorException)
    expect((error as IpcErrorException).code).toBe('storage')
    expect(invokeMock).toHaveBeenCalledTimes(1)
  })

  it('maps persisted appearance settings to the theme catalog with builtin themes only', async () => {
    invokeMock.mockResolvedValue(LIGHT_SETTINGS)
    const darkPort = createShellPort({ getSystemAppearance: () => 'dark' })

    const dark = await darkPort.loadThemeCatalog!()

    expect(invokeMock).toHaveBeenCalledWith('get_appearance_settings', undefined)
    const expectedDark: Partial<ThemeCatalogSnapshot> = {
      revision: 5,
      preference: 'system',
      preferredLightTheme: 'notion-linear',
      preferredDarkTheme: 'cyberpunk-2077',
      activeThemeId: 'cyberpunk-2077',
      appearance: 'dark',
      extends: 'cyberpunk-2077',
      density: 'compact',
      resolvedTokens: {},
    }
    expect(dark).toMatchObject(expectedDark)
    expect(dark.themes.map((theme) => theme.id)).toEqual(['notion-linear', 'cyberpunk-2077'])
    expect(dark.themes.every((theme) => theme.source === 'builtin')).toBe(true)

    invokeMock.mockResolvedValue({ ...LIGHT_SETTINGS, theme: 'notion-linear' as const, density: 'comfortable' as const })
    const lightPort = createShellPort({ getSystemAppearance: () => 'dark' })
    const light = await lightPort.loadThemeCatalog!()
    expect(light).toMatchObject({
      revision: 5,
      preference: 'notion-linear',
      activeThemeId: 'notion-linear',
      appearance: 'light',
      extends: 'notion-linear',
      density: 'comfortable',
    })

    invokeMock.mockResolvedValue({ ...LIGHT_SETTINGS, theme: 'cyberpunk-2077' as const })
    const explicitDark = await lightPort.loadThemeCatalog!()
    expect(explicitDark.activeThemeId).toBe('cyberpunk-2077')
    expect(explicitDark.appearance).toBe('dark')
  })

  it('persists supported appearance updates and returns the backend snapshot', async () => {
    invokeMock.mockResolvedValue({
      ...LIGHT_SETTINGS,
      revision: 6,
      theme: 'cyberpunk-2077',
      density: 'compact',
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const snapshot = await port.updateAppearance!({
      preference: 'cyberpunk-2077',
      density: 'compact',
    })

    expect(invokeMock).toHaveBeenLastCalledWith('update_appearance_settings', {
      request: { theme: 'cyberpunk-2077', density: 'compact' },
    })
    expect(snapshot).toMatchObject({
      revision: 6,
      preference: 'cyberpunk-2077',
      activeThemeId: 'cyberpunk-2077',
      appearance: 'dark',
      extends: 'cyberpunk-2077',
      density: 'compact',
    })
  })

  it('passes plugin theme ids through to update_appearance_settings unchanged', async () => {
    invokeMock.mockResolvedValue({
      revision: 6,
      theme: 'plugin:theme.demo:ocean',
      preferredLightTheme: 'plugin:theme.demo:dawn',
      preferredDarkTheme: 'plugin:theme.demo:midnight',
      density: 'comfortable',
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const snapshot = await port.updateAppearance!({
      preference: 'plugin:theme.demo:ocean',
      preferredLightTheme: 'plugin:theme.demo:dawn',
      preferredDarkTheme: 'plugin:theme.demo:midnight',
    })

    expect(invokeMock).toHaveBeenCalledTimes(1)
    expect(invokeMock).toHaveBeenLastCalledWith('update_appearance_settings', {
      request: {
        theme: 'plugin:theme.demo:ocean',
        preferredLightTheme: 'plugin:theme.demo:dawn',
        preferredDarkTheme: 'plugin:theme.demo:midnight',
      },
    })
    expect(snapshot.preference).toBe('plugin:theme.demo:ocean')
    expect(snapshot.preferredLightTheme).toBe('plugin:theme.demo:dawn')
    expect(snapshot.preferredDarkTheme).toBe('plugin:theme.demo:midnight')
    expect(snapshot.activeThemeId).toBe('plugin:theme.demo:ocean')
  })

  it('rejects malformed plugin theme ids and invalid builtin values before invoking the backend', async () => {
    const port = createShellPort({ getSystemAppearance: () => 'light' })
    const invalidUpdates = [
      { preference: 'plugin:' },
      { preference: 'plugin:theme.demo' },
      { preference: 'plugin::ocean' },
      { preference: 'plugin:theme.demo:' },
      { preference: 'plugin:theme.demo:ocean:extra' },
      { preference: 'plugin:Theme.Demo:ocean' },
      { preference: 'plugin:theme.demo:Ocean' },
      { preference: 'plugin:theme demo:ocean' },
      { preference: 'plugin:theme.demo:ocean!' },
      { preference: 'tokyo-night' },
      { preferredLightTheme: 'plugin:theme.demo:ocean:extra' },
      { preferredLightTheme: 'system' },
      { preferredDarkTheme: 'plugin::ocean' },
      { preferredDarkTheme: 'system' },
    ] as unknown as AppearanceUpdate[]

    for (const update of invalidUpdates) {
      const error = await port.updateAppearance!(update).catch((cause: unknown) => cause)
      expect(error, JSON.stringify(update)).toBeInstanceOf(IpcErrorException)
      expect((error as IpcErrorException).toJSON(), JSON.stringify(update)).toMatchObject({
        code: 'validation',
        detail: 'unsupported_theme',
        retryable: false,
      })
    }
    expect(invokeMock).not.toHaveBeenCalled()
  })

  it('propagates appearance save failures from IPC', async () => {
    invokeMock.mockRejectedValue({
      code: 'validation',
      message: 'density is invalid',
      detail: 'invalid_density',
      retryable: false,
    })
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const error = await port.updateAppearance!({ density: 'compact' }).catch((cause: unknown) => cause)

    expect(error).toBeInstanceOf(IpcErrorException)
    expect((error as IpcErrorException).toJSON()).toEqual({
      code: 'validation',
      message: 'density is invalid',
      detail: 'invalid_density',
      retryable: false,
    })
  })

  it('subscribes to pm-navigate as a navigation invalidation and cleans up the listener', async () => {
    const unlisten = vi.fn()
    listenMock.mockResolvedValue(unlisten)
    const port = createShellPort({ getSystemAppearance: () => 'light' })
    const events: Array<{ topic: string; revision?: number }> = []

    const unsubscribe = port.subscribe!((event) => events.push(event))
    await Promise.resolve()

    expect(listenMock).toHaveBeenCalledWith('pm-navigate', expect.any(Function))
    const handler = listenMock.mock.calls[0][1] as (event: { payload: string }) => void
    handler({ payload: '/tasks/reg-task' })
    expect(events).toEqual([{ topic: 'navigation' }])

    unsubscribe()
    expect(unlisten).toHaveBeenCalledTimes(1)

    handler({ payload: '/services/reg-service' })
    expect(events).toHaveLength(1)

    unsubscribe()
    expect(unlisten).toHaveBeenCalledTimes(1)
  })

  it('cleans up a listener that finishes registering after unsubscribe', async () => {
    let resolveListen: ((fn: () => void) => void) | undefined
    listenMock.mockReturnValue(
      new Promise<() => void>((resolve) => {
        resolveListen = resolve
      }),
    )
    const unlisten = vi.fn()
    const port = createShellPort({ getSystemAppearance: () => 'light' })
    const listener = vi.fn()

    const unsubscribe = port.subscribe!(listener)
    unsubscribe()
    resolveListen?.(unlisten)
    await Promise.resolve()

    expect(unlisten).toHaveBeenCalledTimes(1)
    expect(listener).not.toHaveBeenCalled()
  })

  it('ignores an unavailable event bridge without throwing from subscribe', async () => {
    listenMock.mockRejectedValue(new Error('event bridge unavailable'))
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const unsubscribe = port.subscribe!(vi.fn())
    await Promise.resolve()
    expect(() => unsubscribe()).not.toThrow()
  })
})

describe('subscribeInvalidation', () => {
  beforeEach(() => {
    listenMock.mockReset()
  })

  it('forwards pm-invalidation payloads and unsubscribes through the Tauri listener', async () => {
    const unlisten = vi.fn()
    listenMock.mockResolvedValue(unlisten)
    const events: Array<{ revision: number; scopes: string[] }> = []

    const unsubscribe = await subscribeInvalidation((event) => events.push(event))

    expect(listenMock).toHaveBeenCalledWith('pm-invalidation', expect.any(Function))
    const handler = listenMock.mock.calls[0][1] as (event: {
      payload: { revision: number; scopes: string[] }
    }) => void
    handler({ payload: { revision: 7, scopes: ['global'] } })
    expect(events).toEqual([{ revision: 7, scopes: ['global'] }])

    unsubscribe()
    expect(unlisten).toHaveBeenCalledTimes(1)

    handler({ payload: { revision: 8, scopes: ['global'] } })
    expect(events).toHaveLength(1)

    unsubscribe()
    expect(unlisten).toHaveBeenCalledTimes(1)
  })

  it('ignores malformed payloads and keeps valid scope entries only', async () => {
    const unlisten = vi.fn()
    listenMock.mockResolvedValue(unlisten)
    const events: Array<{ revision: number; scopes: string[] }> = []

    await subscribeInvalidation((event) => events.push(event))
    const handler = listenMock.mock.calls[0][1] as (event: { payload: unknown }) => void

    handler({ payload: null })
    handler({ payload: { revision: 'nope', scopes: ['global'] } })
    handler({ payload: { revision: 3, scopes: ['global', 42, 'detail'] } })

    expect(events).toEqual([{ revision: 3, scopes: ['global', 'detail'] }])
  })

  it('cleans up a listener that finishes registering after unsubscribe', async () => {
    let resolveListen: ((fn: () => void) => void) | undefined
    listenMock.mockReturnValue(
      new Promise<() => void>((resolve) => {
        resolveListen = resolve
      }),
    )
    const unlisten = vi.fn()
    const listener = vi.fn()

    const pending = subscribeInvalidation(listener)
    // The caller cannot unsubscribe before the Promise settles; resolving then
    // unsubscribing must release the Tauri listener exactly once.
    resolveListen?.(unlisten)
    const unsubscribe = await pending
    unsubscribe()
    expect(unlisten).toHaveBeenCalledTimes(1)
  })

  it('resolves to a safe no-op unsubscribe when the event bridge is unavailable', async () => {
    listenMock.mockRejectedValue(new Error('event bridge unavailable'))

    const unsubscribe = await subscribeInvalidation(vi.fn())
    expect(() => unsubscribe()).not.toThrow()
  })
})
