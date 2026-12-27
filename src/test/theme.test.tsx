import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type { ShellPort, ThemeDescriptor } from '@/components/shell/contracts'
import { BUILTIN_THEMES } from '@/components/shell/contracts'
import {
  applyThemeToRoot,
  readSystemAppearance,
  resolveTheme,
  ROOT_THEME_ATTRIBUTES,
  SYSTEM_DARK_QUERY,
} from '@/components/shell/theme'
import {
  applyAppearanceSnapshot,
  mockMatchMedia,
  navSnapshot,
  PLUGIN_THEME_FIXTURE,
  renderApp,
  themeCatalog,
} from './helpers'

function rootAttrs() {
  const root = document.documentElement
  return {
    theme: root.getAttribute('data-theme'),
    themeId: root.getAttribute('data-theme-id'),
    appearance: root.getAttribute('data-appearance'),
    density: root.getAttribute('data-density'),
    indicator: root.getAttribute('data-sidebar-indicator'),
    focus: root.getAttribute('data-focus-style'),
  }
}

function basePort(overrides: Partial<ShellPort> = {}): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
    ...overrides,
  }
}

describe('主题解析（纯函数，doc/04 §2、§12.1）', () => {
  it('跟随系统：浅色 → notion-linear，深色 → cyberpunk-2077', () => {
    const light = resolveTheme({
      preference: 'system',
      preferredLightTheme: 'notion-linear',
      preferredDarkTheme: 'cyberpunk-2077',
      systemAppearance: 'light',
      themes: BUILTIN_THEMES,
    })
    expect(light).toMatchObject({
      themeId: 'notion-linear',
      baseTheme: 'notion-linear',
      appearance: 'light',
      sidebarIndicator: 'pill',
      focusStyle: 'outline-glow',
      isPlugin: false,
      fallbackApplied: false,
    })

    const dark = resolveTheme({
      preference: 'system',
      preferredLightTheme: 'notion-linear',
      preferredDarkTheme: 'cyberpunk-2077',
      systemAppearance: 'dark',
      themes: BUILTIN_THEMES,
    })
    expect(dark).toMatchObject({
      themeId: 'cyberpunk-2077',
      baseTheme: 'cyberpunk-2077',
      appearance: 'dark',
      sidebarIndicator: 'bar',
      focusStyle: 'dual-ring',
      isPlugin: false,
      fallbackApplied: false,
    })
  })

  it('显式主题忽略系统深浅色', () => {
    const resolved = resolveTheme({
      preference: 'notion-linear',
      preferredLightTheme: 'notion-linear',
      preferredDarkTheme: 'cyberpunk-2077',
      systemAppearance: 'dark',
      themes: BUILTIN_THEMES,
    })
    expect(resolved.themeId).toBe('notion-linear')
    expect(resolved.appearance).toBe('light')
  })

  it('所选插件主题被移除或缺失时回退到对应深浅色的内置基线', () => {
    const missingLight = resolveTheme({
      preference: 'plugin:gone:theme',
      preferredLightTheme: 'plugin:gone:theme',
      preferredDarkTheme: 'cyberpunk-2077',
      systemAppearance: 'dark',
      themes: BUILTIN_THEMES,
    })
    expect(missingLight).toMatchObject({
      themeId: 'cyberpunk-2077',
      baseTheme: 'cyberpunk-2077',
      appearance: 'dark',
      isPlugin: false,
      fallbackApplied: true,
    })

    const missingInSystem = resolveTheme({
      preference: 'system',
      preferredLightTheme: 'plugin:gone:theme',
      preferredDarkTheme: 'cyberpunk-2077',
      systemAppearance: 'light',
      themes: BUILTIN_THEMES,
    })
    expect(missingInSystem).toMatchObject({
      themeId: 'notion-linear',
      baseTheme: 'notion-linear',
      appearance: 'light',
      fallbackApplied: true,
    })
  })

  it('插件主题继承 extends 基线，并保留插件身份', () => {
    const resolved = resolveTheme({
      preference: PLUGIN_THEME_FIXTURE.id,
      preferredLightTheme: 'notion-linear',
      preferredDarkTheme: 'cyberpunk-2077',
      systemAppearance: 'dark',
      themes: [...BUILTIN_THEMES, PLUGIN_THEME_FIXTURE],
    })
    expect(resolved).toMatchObject({
      themeId: PLUGIN_THEME_FIXTURE.id,
      baseTheme: 'notion-linear',
      appearance: 'light',
      isPlugin: true,
      fallbackApplied: false,
      sidebarIndicator: 'pill',
      focusStyle: 'outline-glow',
    })
  })

  it('系统主题偏好选择插件主题时按其自身外观解析', () => {
    const darkPlugin: ThemeDescriptor = {
      id: 'plugin:theme.demo:midnight',
      name: 'Midnight',
      appearance: 'dark',
      extends: 'cyberpunk-2077',
      source: 'plugin',
    }
    const resolved = resolveTheme({
      preference: 'system',
      preferredLightTheme: 'plugin:theme.demo:ocean',
      preferredDarkTheme: 'plugin:theme.demo:midnight',
      systemAppearance: 'dark',
      themes: [...BUILTIN_THEMES, PLUGIN_THEME_FIXTURE, darkPlugin],
    })
    expect(resolved.themeId).toBe('plugin:theme.demo:midnight')
    expect(resolved.baseTheme).toBe('cyberpunk-2077')
    expect(resolved.appearance).toBe('dark')
    expect(resolved.isPlugin).toBe(true)
  })

  it('无法检测系统深浅色时按浅色处理', () => {
    expect(readSystemAppearance()).toBe('light')
  })

  it('applyThemeToRoot 只对插件主题写入经过校验的 CSS 变量，切回内置即清除', () => {
    const target = document.createElement('div')
    const plugin = resolveTheme({
      preference: PLUGIN_THEME_FIXTURE.id,
      preferredLightTheme: 'notion-linear',
      preferredDarkTheme: 'cyberpunk-2077',
      systemAppearance: 'light',
      themes: [...BUILTIN_THEMES, PLUGIN_THEME_FIXTURE],
    })
    const applied = applyThemeToRoot(
      plugin,
      'compact',
      {
        '--accent-primary': '#123456',
        '--bg-canvas': 'url(https://evil.example/x.png)',
        'bad-name': '#fff',
      },
      target,
    )
    expect(applied).toEqual(['--accent-primary'])
    expect(target.style.getPropertyValue('--accent-primary')).toBe('#123456')
    expect(target.style.getPropertyValue('--bg-canvas')).toBe('')
    expect(target.getAttribute('data-theme')).toBe('notion-linear')
    expect(target.getAttribute('data-theme-id')).toBe(PLUGIN_THEME_FIXTURE.id)
    expect(target.getAttribute('data-sidebar-indicator')).toBe('pill')
    expect(target.getAttribute('data-focus-style')).toBe('outline-glow')
    expect(target.getAttribute('data-density')).toBe('compact')

    const builtin = resolveTheme({
      preference: 'cyberpunk-2077',
      preferredLightTheme: 'notion-linear',
      preferredDarkTheme: 'cyberpunk-2077',
      systemAppearance: 'light',
      themes: BUILTIN_THEMES,
    })
    const nextApplied = applyThemeToRoot(builtin, 'comfortable', { '--accent-primary': '#ffffff' }, target)
    expect(nextApplied).toEqual([])
    expect(target.style.getPropertyValue('--accent-primary')).toBe('')
    expect(target.getAttribute('data-theme')).toBe('cyberpunk-2077')
    expect(target.getAttribute('data-sidebar-indicator')).toBe('bar')
    expect(target.getAttribute('data-focus-style')).toBe('dual-ring')
  })

  it('回退时忽略插件变量并写出内置基线属性', () => {
    const missing = resolveTheme({
      preference: 'system',
      preferredLightTheme: 'plugin:gone:x',
      preferredDarkTheme: 'plugin:gone:y',
      systemAppearance: 'light',
      themes: BUILTIN_THEMES,
    })
    const applied = applyThemeToRoot(missing, 'comfortable', { '--accent-primary': '#123456' })
    expect(applied).toEqual([])
    expect(document.documentElement.getAttribute('data-theme')).toBe('notion-linear')
    expect(document.documentElement.getAttribute('data-theme-id')).toBe('notion-linear')
    expect(document.documentElement.style.getPropertyValue('--accent-primary')).toBe('')
  })
})

describe('根属性与系统主题实时切换（App）', () => {
  it('默认跟随系统：浅色系统挂载 Notion / Linear 全套根属性', () => {
    mockMatchMedia({ dark: false })
    renderApp(basePort())
    expect(rootAttrs()).toEqual({
      theme: 'notion-linear',
      themeId: 'notion-linear',
      appearance: 'light',
      density: 'comfortable',
      indicator: 'pill',
      focus: 'outline-glow',
    })
  })

  it('系统切换到深色时实时解析为 Cyberpunk 2077，卸载后解除系统监听', () => {
    const media = mockMatchMedia({ dark: false })
    const view = renderApp(basePort())
    expect(rootAttrs().theme).toBe('notion-linear')
    expect(media.listenerCount(SYSTEM_DARK_QUERY)).toBe(1)

    act(() => media.setSystemDark(true))
    expect(rootAttrs()).toEqual({
      theme: 'cyberpunk-2077',
      themeId: 'cyberpunk-2077',
      appearance: 'dark',
      density: 'comfortable',
      indicator: 'bar',
      focus: 'dual-ring',
    })

    act(() => media.setSystemDark(false))
    expect(rootAttrs().themeId).toBe('notion-linear')

    view.unmount()
    expect(media.listenerCount(SYSTEM_DARK_QUERY)).toBe(0)
  })

  it('通过工具栏快捷入口切换主题与密度，并调用后端保存接口', async () => {
    mockMatchMedia({ dark: false })
    let server = themeCatalog({ preference: 'system', density: 'compact' })
    const loadThemeCatalog = vi.fn(async () => server)
    const updateAppearance = vi.fn(async (update) => {
      server = applyAppearanceSnapshot(server, update, 'light')
      return server
    })
    const port = basePort({ loadThemeCatalog, updateAppearance })
    renderApp(port)

    await waitFor(() => expect(document.documentElement.getAttribute('data-density')).toBe('compact'))
    expect(rootAttrs().theme).toBe('notion-linear')

    const trigger = screen.getByRole('button', { name: /切换主题与密度/ })
    expect(trigger).toHaveAttribute('aria-haspopup', 'dialog')
    fireEvent.click(trigger)

    const popover = screen.getByRole('dialog', { name: '外观与主题设置' })
    const cyberRadio = within(popover).getByRole('radio', { name: /Cyberpunk 2077/ })
    expect(cyberRadio).not.toBeChecked()
    fireEvent.click(cyberRadio)

    await waitFor(() => {
      expect(updateAppearance).toHaveBeenCalledWith({ preference: 'cyberpunk-2077' })
    })
    await waitFor(() => {
      expect(rootAttrs()).toMatchObject({
        theme: 'cyberpunk-2077',
        themeId: 'cyberpunk-2077',
        appearance: 'dark',
        indicator: 'bar',
        focus: 'dual-ring',
        density: 'compact',
      })
    })
    expect(within(popover).getByRole('radio', { name: /Cyberpunk 2077/ })).toBeChecked()
    // 系统首选主题下拉仅在“跟随系统”时展示
    expect(within(popover).queryByLabelText('浅色模式首选主题')).toBeNull()

    const comfortable = within(popover).getByRole('radio', { name: /标准/ })
    fireEvent.click(comfortable)
    await waitFor(() => expect(updateAppearance).toHaveBeenCalledWith({ density: 'comfortable' }))
    await waitFor(() => expect(document.documentElement.getAttribute('data-density')).toBe('comfortable'))
    expect(await screen.findByText('外观设置已保存')).toBeInTheDocument()

    fireEvent.keyDown(popover, { key: 'Escape' })
    expect(screen.queryByRole('dialog', { name: '外观与主题设置' })).toBeNull()
    expect(trigger).toHaveFocus()
  })

  it('没有保存接口时切换只在当前窗口生效并明确说明，不显示“已保存”', async () => {
    mockMatchMedia({ dark: false })
    renderApp(basePort())
    fireEvent.click(screen.getByRole('button', { name: /切换主题与密度/ }))
    const popover = screen.getByRole('dialog', { name: '外观与主题设置' })

    expect(within(popover).getByText(/尚未接入设置保存接口/)).toBeInTheDocument()
    expect(within(popover).queryByText('外观设置已保存')).toBeNull()

    fireEvent.click(within(popover).getByRole('radio', { name: /Cyberpunk 2077/ }))
    await waitFor(() => expect(rootAttrs().themeId).toBe('cyberpunk-2077'))
    expect(within(popover).getByText(/尚未接入设置保存接口/)).toBeInTheDocument()
    expect(within(popover).queryByText('外观设置已保存')).toBeNull()
  })

  it('保存失败时回滚到上一个外观并显示错误', async () => {
    mockMatchMedia({ dark: false })
    const loadThemeCatalog = vi.fn(async () => themeCatalog())
    const updateAppearance = vi.fn(async () => {
      throw new Error('设置写入失败')
    })
    renderApp(basePort({ loadThemeCatalog, updateAppearance }))
    await waitFor(() => expect(loadThemeCatalog).toHaveBeenCalled())

    fireEvent.click(screen.getByRole('button', { name: /切换主题与密度/ }))
    const popover = screen.getByRole('dialog', { name: '外观与主题设置' })
    fireEvent.click(within(popover).getByRole('radio', { name: /Cyberpunk 2077/ }))

    expect(await within(popover).findByText('外观设置保存失败：设置写入失败')).toBeInTheDocument()
    expect(rootAttrs().themeId).toBe('notion-linear')
    expect(within(popover).getByRole('radio', { name: /跟随系统/ })).toBeChecked()
  })

  it('外观设置页（/settings）包含主题、系统首选主题与密度控件', async () => {
    mockMatchMedia({ dark: false })
    let server = themeCatalog({
      preference: 'system',
      themes: [...BUILTIN_THEMES, PLUGIN_THEME_FIXTURE],
    })
    const loadThemeCatalog = vi.fn(async () => server)
    const updateAppearance = vi.fn(async (update) => {
      server = applyAppearanceSnapshot(server, update, 'light')
      return server
    })
    renderApp(basePort({ loadThemeCatalog, updateAppearance }), '/settings')

    await waitFor(() => expect(loadThemeCatalog).toHaveBeenCalled())
    expect(await screen.findByRole('heading', { name: '外观' })).toBeInTheDocument()

    // 插件主题按外观分组展示
    expect(screen.getByRole('radio', { name: /Ocean Plugin/ })).toBeInTheDocument()
    // 跟随系统时展示浅色/深色首选主题下拉
    const lightSelect = screen.getByLabelText('浅色模式首选主题') as HTMLSelectElement
    const darkSelect = screen.getByLabelText('深色模式首选主题') as HTMLSelectElement
    expect(lightSelect.value).toBe('notion-linear')
    expect(darkSelect.value).toBe('cyberpunk-2077')
    expect(Array.from(lightSelect.options).map((option) => option.value)).toEqual([
      'notion-linear',
      PLUGIN_THEME_FIXTURE.id,
    ])
    expect(Array.from(darkSelect.options).map((option) => option.value)).toEqual(['cyberpunk-2077'])

    fireEvent.change(lightSelect, { target: { value: PLUGIN_THEME_FIXTURE.id } })
    await waitFor(() =>
      expect(updateAppearance).toHaveBeenCalledWith({ preferredLightTheme: PLUGIN_THEME_FIXTURE.id }),
    )
    expect(await screen.findByText(/系统当前为浅色，正在使用 Ocean Plugin/)).toBeInTheDocument()

    fireEvent.click(screen.getByRole('radio', { name: /紧凑/ }))
    await waitFor(() => expect(updateAppearance).toHaveBeenCalledWith({ density: 'compact' }))
    await waitFor(() => expect(rootAttrs().density).toBe('compact'))

    fireEvent.click(screen.getByRole('radio', { name: /Cyberpunk 2077/ }))
    await waitFor(() => expect(rootAttrs().themeId).toBe('cyberpunk-2077'))
    expect(screen.queryByLabelText('浅色模式首选主题')).toBeNull()

    // 其他设置分组明确标记待接入，不伪造内容
    expect(screen.getByRole('heading', { name: '其他设置分组' })).toBeInTheDocument()
    expect(screen.getByText(/将在设置模块接入后显示/)).toBeInTheDocument()
  })

  it('组件样式与页面不硬编码主题颜色或已废弃的日志背景令牌', async () => {
    const modules = import.meta.glob('../**/*.{ts,tsx}', { query: '?raw', import: 'default', eager: true }) as Record<string, string>
    const hex = /#[0-9a-fA-F]{3,8}\b/
    const forbidden = ['components', 'App.tsx'].map((segment) => segment)
    for (const [file, source] of Object.entries(modules)) {
      const normalized = file.replace(/\\/g, '/')
      if (normalized.includes('/test/') || normalized.includes('i18n/')) continue
      if (normalized.endsWith('vite-env.d.ts') || normalized.endsWith('main.tsx')) continue
      if (!forbidden.some((segment) => normalized.includes(segment))) continue
      // 正则表达式、注释中的 `#` 数字（如 `#fff` 测试占位）不应出现
      expect(hex.test(source), `${file} 含硬编码颜色`).toBe(false)
      expect(source, `${file} 使用了废弃令牌 --log-bg`).not.toMatch(/--log-bg\b/)
    }
    expect(ROOT_THEME_ATTRIBUTES).toHaveLength(6)
  })
})
