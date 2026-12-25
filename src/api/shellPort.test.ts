import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { Mock } from 'vitest'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

import type { ThemeCatalogSnapshot } from '@/components/shell/contracts'
import { IpcErrorException, type AppearanceSettings } from './client'
import { createShellPort } from './shellPort'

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

  it('leaves capabilities without a real backend command unsupported', () => {
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    expect(port.search).toBeUndefined()
    expect(port.loadNotifications).toBeUndefined()
    expect(port.markNotificationsRead).toBeUndefined()
    expect(port.markAllNotificationsRead).toBeUndefined()
    expect(port.reloadPlugin).toBeUndefined()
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

  it('rejects plugin themes explicitly instead of silently dropping or faking them', async () => {
    const port = createShellPort({ getSystemAppearance: () => 'light' })

    const preferenceError = await port
      .updateAppearance!({ preference: 'plugin:theme.demo:ocean' })
      .catch((cause: unknown) => cause)
    expect(preferenceError).toBeInstanceOf(IpcErrorException)
    expect((preferenceError as IpcErrorException).toJSON()).toMatchObject({
      code: 'validation',
      detail: 'unsupported_theme',
      retryable: false,
    })

    const lightError = await port
      .updateAppearance!({ preferredLightTheme: 'plugin:theme.demo:ocean' })
      .catch((cause: unknown) => cause)
    expect(lightError).toBeInstanceOf(IpcErrorException)
    expect((lightError as IpcErrorException).detail).toBe('unsupported_theme')

    const darkError = await port
      .updateAppearance!({ preferredDarkTheme: 'plugin:theme.demo:ocean' })
      .catch((cause: unknown) => cause)
    expect(darkError).toBeInstanceOf(IpcErrorException)
    expect((darkError as IpcErrorException).detail).toBe('unsupported_theme')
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
