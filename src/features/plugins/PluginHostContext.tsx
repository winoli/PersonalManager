import { createContext, useContext, useEffect, useMemo, useState, type ReactNode } from 'react'

import type { PagesPort } from '@/components/pages/port'
import type { ShellNavigationSnapshot } from '@/components/shell/contracts'
import type { AppearanceController } from '@/components/shell/useAppearance'

import type { PluginFrameTheme } from './bridge'

const FRAME_TOKEN_NAMES = [
  '--bg-canvas', '--bg-sidebar', '--bg-surface', '--bg-surface-hover', '--bg-elevated', '--bg-input', '--bg-log',
  '--border-subtle', '--border-default', '--border-strong', '--border-control',
  '--text-primary', '--text-secondary', '--text-muted', '--text-disabled',
  '--accent-primary', '--accent-hover', '--accent-pressed', '--accent-foreground', '--accent-soft', '--selection',
  '--focus-ring', '--focus-ring-inner', '--focus-ring-outer', '--focus-input-glow',
  '--font-ui', '--font-mono', '--font-body-size', '--font-body-line', '--font-compact-size',
  '--font-control-size', '--font-caption-size', '--font-badge-size', '--font-section-size',
  '--font-page-title-size', '--font-metric-size', '--font-log-size', '--font-log-line',
  '--space-1', '--space-2', '--space-3', '--space-4', '--space-6', '--space-8',
  '--radius-sm', '--radius-md', '--radius-lg', '--control-sm', '--control-md', '--row-sm', '--row-md',
  '--shadow-popover', '--shadow-dialog', '--shadow-button-secondary', '--motion-fast', '--motion-normal',
  '--log-stdout', '--log-stderr', '--log-timestamp', '--log-protocol', '--log-warning',
  '--log-row-hover', '--log-row-current', '--log-search-hit',
] as const

const STATUS_NAMES = [
  'running', 'ready', 'success', 'waiting', 'warning', 'stopping', 'error', 'unavailable', 'info', 'attention', 'idle',
] as const

function readFrameTokens(overrides: Record<string, string>): Record<string, string> {
  const tokens: Record<string, string> = {}
  const style = typeof window === 'undefined' ? null : window.getComputedStyle(document.documentElement)
  const names = [
    ...FRAME_TOKEN_NAMES,
    ...STATUS_NAMES.flatMap((status) => [`--status-${status}`, `--status-${status}-text`, `--status-${status}-soft`]),
  ]
  for (const name of names) {
    const value = style?.getPropertyValue(name).trim()
    if (value) tokens[name] = value
  }
  for (const [name, value] of Object.entries(overrides)) {
    if (/^--[a-z0-9-]+$/i.test(name) && value && !/url\s*\(|@import|[;{}<>\\]/i.test(value)) {
      tokens[name] = value
    }
  }
  return tokens
}

export interface PluginHostContextValue {
  port: PagesPort | null
  navigation: ShellNavigationSnapshot | null
  appearance: AppearanceController
  navigate: (path: string) => void
  theme: PluginFrameTheme
}

const PluginHostContext = createContext<PluginHostContextValue | null>(null)

export function PluginHostProvider({
  port,
  navigation,
  appearance,
  navigate,
  children,
}: {
  port: PagesPort | null
  navigation: ShellNavigationSnapshot | null
  appearance: AppearanceController
  navigate: (path: string) => void
  children: ReactNode
}) {
  const baseTheme = useMemo<PluginFrameTheme>(() => ({
    themeId: appearance.resolved.themeId,
    baseTheme: appearance.resolved.baseTheme,
    appearance: appearance.resolved.appearance,
    density: appearance.state.density,
    sidebarIndicator: appearance.resolved.sidebarIndicator,
    focusStyle: appearance.resolved.focusStyle,
    tokens: appearance.state.resolvedTokens,
  }), [appearance.resolved, appearance.state.density, appearance.state.resolvedTokens])
  const [theme, setTheme] = useState(baseTheme)
  useEffect(() => {
    setTheme({ ...baseTheme, tokens: readFrameTokens(baseTheme.tokens) })
  }, [baseTheme])
  const value = useMemo(
    () => ({ port, navigation, appearance, navigate, theme }),
    [appearance, navigate, navigation, port, theme],
  )
  return <PluginHostContext.Provider value={value}>{children}</PluginHostContext.Provider>
}

export function usePluginHost(): PluginHostContextValue {
  const value = useContext(PluginHostContext)
  if (!value) throw new Error('PluginHostProvider is required')
  return value
}
