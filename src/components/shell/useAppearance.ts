import { useCallback, useEffect, useMemo, useRef, useState } from 'react'

import {
  BUILTIN_THEMES,
  DEFAULT_APPEARANCE,
  type Appearance,
  type AppearanceUpdate,
  type Density,
  type FocusStyle,
  type ShellPort,
  type SidebarIndicator,
  type ThemeCatalogSnapshot,
  type ThemeDescriptor,
  type ThemeId,
  type ThemePreference,
} from './contracts'
import { errorMessage } from './format'
import { applyThemeToRoot, resolveTheme, type ResolvedTheme } from './theme'
import { useTopicRevision, type InvalidationSignal } from './useShellInvalidation'

export interface AppearanceState {
  preference: ThemePreference
  preferredLightTheme: ThemeId
  preferredDarkTheme: ThemeId
  density: Density
  themes: ThemeDescriptor[]
  resolvedTokens: Record<string, string>
  warnings: readonly string[]
  sidebarIndicator?: SidebarIndicator
  focusStyle?: FocusStyle
  /** 与当前状态对应的后端生效主题；本地乐观切换后置空，避免沿用过期装饰属性。 */
  activeThemeId: ThemeId | null
}

export interface AppearanceController {
  state: AppearanceState
  resolved: ResolvedTheme
  systemAppearance: Appearance
  status: 'loading' | 'ready'
  loadError: string | null
  saveError: string | null
  saving: boolean
  saved: boolean
  savedTick: number
  canPersist: boolean
  update: (patch: AppearanceUpdate) => Promise<void>
  /** 重新读取后端外观设置（如配置导入应用全局设置之后）。 */
  refresh: () => void
}

const INITIAL_STATE: AppearanceState = {
  preference: DEFAULT_APPEARANCE.preference,
  preferredLightTheme: DEFAULT_APPEARANCE.preferredLightTheme,
  preferredDarkTheme: DEFAULT_APPEARANCE.preferredDarkTheme,
  density: DEFAULT_APPEARANCE.density,
  themes: [...BUILTIN_THEMES],
  resolvedTokens: {},
  warnings: [],
  activeThemeId: null,
}

function adoptSnapshot(snapshot: ThemeCatalogSnapshot): AppearanceState {
  return {
    preference: snapshot.preference,
    preferredLightTheme: snapshot.preferredLightTheme,
    preferredDarkTheme: snapshot.preferredDarkTheme,
    density: snapshot.density,
    themes: snapshot.themes && snapshot.themes.length > 0 ? snapshot.themes : [...BUILTIN_THEMES],
    resolvedTokens: snapshot.resolvedTokens ?? {},
    warnings: snapshot.warnings ?? [],
    sidebarIndicator: snapshot.sidebarIndicator,
    focusStyle: snapshot.focusStyle,
    activeThemeId: snapshot.activeThemeId,
  }
}

function applyPatch(state: AppearanceState, patch: AppearanceUpdate): AppearanceState {
  return {
    ...state,
    preference: patch.preference ?? state.preference,
    preferredLightTheme: patch.preferredLightTheme ?? state.preferredLightTheme,
    preferredDarkTheme: patch.preferredDarkTheme ?? state.preferredDarkTheme,
    density: patch.density ?? state.density,
    // 主题变化时不能沿用上一套插件 tokens；密度变化则保留当前覆写。
    resolvedTokens:
      patch.preference !== undefined ||
      patch.preferredLightTheme !== undefined ||
      patch.preferredDarkTheme !== undefined
        ? {}
        : state.resolvedTokens,
    // 乐观切换后快照装饰属性不再对应当前主题，解析时忽略直到后端返回新快照。
    activeThemeId: null,
  }
}

/**
 * 外观（主题偏好、系统首选主题、密度）状态与 `:root` 挂载。
 * - 有 `updateAppearance` 时乐观应用并采用后端返回的快照；失败回滚并给出原因。
 * - 没有保存接口时只在当前窗口生效，界面明确说明“尚未接入设置保存接口”。
 */
export function useAppearance(
  port: ShellPort | null,
  invalidation: InvalidationSignal | null = null,
  systemAppearance: Appearance = 'light',
): AppearanceController {
  const topicRevision = useTopicRevision(invalidation, 'theme')
  const canPersist = typeof port?.updateAppearance === 'function'
  const [state, setState] = useState<AppearanceState>(INITIAL_STATE)
  const [status, setStatus] = useState<'loading' | 'ready'>(() =>
    typeof port?.loadThemeCatalog === 'function' ? 'loading' : 'ready',
  )
  const [loadError, setLoadError] = useState<string | null>(null)
  const [saveError, setSaveError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [saved, setSaved] = useState(false)
  const [savedTick, setSavedTick] = useState(0)
  const [refreshNonce, setRefreshNonce] = useState(0)
  const stateRef = useRef<AppearanceState>(INITIAL_STATE)
  const sequenceRef = useRef(0)
  const aliveRef = useRef(true)

  useEffect(() => {
    aliveRef.current = true
    return () => {
      aliveRef.current = false
    }
  }, [])

  // 读取后端外观目录（若已接入）
  useEffect(() => {
    if (!port?.loadThemeCatalog) return undefined
    let alive = true
    setStatus('loading')
    port.loadThemeCatalog().then(
      (snapshot) => {
        if (!alive) return
        const adopted = adoptSnapshot(snapshot)
        stateRef.current = adopted
        setState(adopted)
        setLoadError(null)
        setStatus('ready')
      },
      (cause: unknown) => {
        if (!alive) return
        setLoadError(errorMessage(cause))
        setStatus('ready')
      },
    )
    return () => {
      alive = false
    }
  }, [port, topicRevision, refreshNonce])

  const resolved = useMemo<ResolvedTheme>(() => {
    const base = resolveTheme({
      preference: state.preference,
      preferredLightTheme: state.preferredLightTheme,
      preferredDarkTheme: state.preferredDarkTheme,
      systemAppearance,
      themes: state.themes,
    })
    const snapshotMatches =
      state.activeThemeId !== null &&
      state.activeThemeId === base.themeId &&
      (state.sidebarIndicator !== undefined || state.focusStyle !== undefined)
    if (!snapshotMatches) return base
    return resolveTheme({
      preference: state.preference,
      preferredLightTheme: state.preferredLightTheme,
      preferredDarkTheme: state.preferredDarkTheme,
      systemAppearance,
      themes: state.themes,
      sidebarIndicator: state.sidebarIndicator,
      focusStyle: state.focusStyle,
    })
  }, [
    state.preference,
    state.preferredLightTheme,
    state.preferredDarkTheme,
    state.themes,
    state.activeThemeId,
    state.sidebarIndicator,
    state.focusStyle,
    systemAppearance,
  ])

  // 挂载主题、密度与经过校验的插件变量到 :root（卸载清理由 App 负责）
  useEffect(() => {
    applyThemeToRoot(resolved, state.density, state.resolvedTokens)
  }, [resolved, state.density, state.resolvedTokens])

  const update = useCallback(
    async (patch: AppearanceUpdate) => {
      const previous = stateRef.current
      const optimistic = applyPatch(previous, patch)
      stateRef.current = optimistic
      setState(optimistic)
      setSaveError(null)
      if (!port?.updateAppearance) {
        setSaving(false)
        setSaved(false)
        return
      }
      const sequence = ++sequenceRef.current
      setSaving(true)
      setSaved(false)
      try {
        const next = await port.updateAppearance(patch)
        if (!aliveRef.current || sequence !== sequenceRef.current) return
        const adopted = adoptSnapshot(next)
        stateRef.current = adopted
        setState(adopted)
        setSaving(false)
        setSaved(true)
        setSavedTick((value) => value + 1)
      } catch (cause) {
        if (!aliveRef.current || sequence !== sequenceRef.current) return
        stateRef.current = previous
        setState(previous)
        setSaving(false)
        setSaved(false)
        setSaveError(errorMessage(cause))
      }
    },
    [port],
  )

  const refresh = useCallback(() => {
    setRefreshNonce((value) => value + 1)
  }, [])

  return {
    state,
    resolved,
    systemAppearance,
    status,
    loadError,
    saveError,
    saving,
    saved,
    savedTick,
    canPersist,
    update,
    refresh,
  }
}
