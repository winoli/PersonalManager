import { fireEvent, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import { matchRoute } from '@/components/shell/router'
import { pluginThemeSnapshot, withPluginShellCapabilities } from '@/features/plugins/pluginTheme'
import { navItem, navSnapshot, pagesPort, pluginEntry, renderApp, themeCatalog } from './helpers'
import { pluginActionRun, pluginDetail, pluginThemeCatalog } from './pluginFixtures'
import type { ShellPort } from '@/components/shell/contracts'

function shellPort(overrides: Partial<ShellPort> = {}): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
    ...overrides,
  }
}

function withPlugins(port: ReturnType<typeof pagesPort>, detail = pluginDetail()) {
  const finalRun = pluginActionRun({
    result: {
      ...pluginActionRun().result!,
      uiBlocks: [
        {
          type: 'ui.blocks', sectionId: 'main', mode: 'replace',
          blocks: [{ kind: 'heading', level: 2, text: '真实动作结果' }],
        },
      ],
    },
  })
  Object.assign(port, {
    getPluginPackageDetail: vi.fn().mockResolvedValue(detail),
    setPluginSlotEnabled: vi.fn().mockResolvedValue(detail),
    setPluginWidgetOrder: vi.fn().mockResolvedValue(detail),
    setPluginPermissions: vi.fn().mockResolvedValue(detail),
    setPluginAuthorizedTargets: vi.fn().mockResolvedValue(detail),
    setPluginMediaRoots: vi.fn().mockResolvedValue(detail),
    setPluginDevUiUrl: vi.fn().mockResolvedValue(detail),
    setPluginActionConcurrency: vi.fn().mockResolvedValue(detail),
    reloadPlugin: vi.fn().mockResolvedValue({
      registrationId: detail.registrationId,
      manifestId: detail.manifestId,
      version: detail.version,
      packageGeneration: detail.packageGeneration,
      kvVersion: 1,
      authorizationRevision: detail.authorizationRevision,
      authorizationDiff: {
        addedPermissions: [], removedPermissions: [], addedSlots: [], removedSlots: [],
        addedActions: [], removedActions: [], addedTargets: [], removedTargets: [],
        addedServiceDependencies: [], removedServiceDependencies: [],
      },
      permissions: detail.permissions,
      enabledSlots: detail.enabledSlots,
      authorizedTargets: detail.authorizedTargets,
      kvMigration: null,
      removedServiceBindings: 0,
      warnings: [],
      reloaded: true,
    }),
    listPluginActionRuns: vi.fn().mockResolvedValue([finalRun]),
    startPluginAction: vi.fn().mockResolvedValue(finalRun),
    cancelPluginAction: vi.fn().mockResolvedValue(finalRun),
    getPluginKvUsage: vi.fn().mockResolvedValue(detail.kvUsage),
    clearPluginKv: vi.fn().mockResolvedValue(1),
    getPluginThemeCatalog: vi.fn().mockResolvedValue(pluginThemeCatalog()),
    getPluginContributions: vi.fn().mockResolvedValue({ tabs: [], actions: [] }),
    listPluginServiceDependencies: vi.fn().mockResolvedValue([]),
    bindPluginService: vi.fn(),
    unbindPluginService: vi.fn().mockResolvedValue(undefined),
    controlPluginService: vi.fn(),
  })
  return { port, finalRun }
}

describe('插件路由与独立页面', () => {
  it('保留 /plugins/:registrationId(/:viewId) 路由并在无页面端口时明确尚未接入', async () => {
    expect(matchRoute('/plugins/reg1')).toMatchObject({ name: 'pluginManage', registrationId: 'reg1' })
    expect(matchRoute('/plugins/reg1/studio')).toMatchObject({ name: 'pluginView', viewId: 'studio' })
    renderApp(shellPort(), '/plugins/reg1/studio')
    expect(await screen.findByRole('heading', { name: '插件页面模块尚未接入' })).toBeInTheDocument()
  })

  it('管理页读取真实包详情，槽位启停和重载都调用对应 IPC；失败不显示成功', async () => {
    const detail = pluginDetail()
    const { port } = withPlugins(pagesPort(), detail)
    renderApp(shellPort(), `/plugins/${detail.registrationId}`, { pagesPort: port })
    expect(await screen.findByRole('heading', { name: '媒体工作台' })).toBeInTheDocument()
    expect(screen.getByText('home.example.media')).toBeInTheDocument()

    const sidebarSwitch = await screen.findByRole('checkbox', { name: /侧栏页面 · 创作工作台/ })
    fireEvent.click(sidebarSwitch)
    await waitFor(() => expect(port.setPluginSlotEnabled).toHaveBeenCalledWith(
      detail.registrationId, 'sidebarPages', 'studio', false,
    ))

    fireEvent.click(screen.getByRole('button', { name: '重新加载插件' }))
    await waitFor(() => expect(port.reloadPlugin).toHaveBeenCalledWith({ registrationId: detail.registrationId }))
    expect(await screen.findByText(/插件已按后端结果重新加载/)).toBeInTheDocument()

    vi.mocked(port.reloadPlugin!).mockRejectedValueOnce(new Error('目录校验失败'))
    fireEvent.click(screen.getByRole('button', { name: '重新加载插件' }))
    expect(await screen.findByText(/重新加载失败：目录校验失败/)).toBeInTheDocument()
  })

  it('声明式独立页由 actionId 初载并渲染真实 ui.blocks；禁用/缺失视图不启动动作', async () => {
    const detail = pluginDetail()
    const { port } = withPlugins(pagesPort(), detail)
    renderApp(shellPort(), `/plugins/${detail.registrationId}/studio`, { pagesPort: port })
    expect(await screen.findByRole('heading', { name: '真实动作结果' })).toBeInTheDocument()
    expect(port.startPluginAction).toHaveBeenCalledWith({
      registrationId: detail.registrationId,
      actionId: 'load',
      slot: 'sidebarPage:studio',
      payload: {},
      targetRegistrationId: null,
    })

    vi.mocked(port.startPluginAction!).mockClear()
    const disabled = pluginDetail({ enabledSlots: { ...detail.enabledSlots, sidebarPages: { studio: false } } })
    Object.assign(port, { getPluginPackageDetail: vi.fn().mockResolvedValue(disabled) })
    renderApp(shellPort(), `/plugins/${detail.registrationId}/studio`, { pagesPort: port })
    expect(await screen.findByText(/视图未启用或不存在/)).toBeInTheDocument()
    expect(port.startPluginAction).not.toHaveBeenCalled()
  })
})

describe('概览与任务/服务详情的增量扩展槽', () => {
  it('概览按真实插件包声明挂载小组件，不覆盖现有运行/服务/日志控件', async () => {
    const detail = pluginDetail()
    const { port } = withPlugins(pagesPort(), detail)
    const shell = shellPort({
      loadNavigation: vi.fn().mockResolvedValue(navSnapshot({
        items: [navItem('plugin', detail.registrationId, detail.name)],
        pluginSidebarEntries: [pluginEntry(detail.registrationId, 'studio', '创作工作台')],
      })),
    })
    renderApp(shell, '/dashboard', { pagesPort: port })
    expect(await screen.findByRole('heading', { name: '今日汇总' })).toBeInTheDocument()
    expect(await screen.findByRole('heading', { name: '真实动作结果' })).toBeInTheDocument()
    expect(screen.getByRole('region', { name: '当前运行' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '打开插件页' })).toBeEnabled()
  })

  it('任务详情追加插件标签与动作，调用时携带目标 UUID，不替换宿主运行/停止区', async () => {
    const detail = pluginDetail()
    const { port } = withPlugins(pagesPort(), detail)
    Object.assign(port, {
      getPluginContributions: vi.fn().mockResolvedValue({
        tabs: [{
          pluginRegistrationId: detail.registrationId,
          pluginManifestId: detail.manifestId,
          pluginName: detail.name,
          slotId: 'analysis',
          title: '插件分析',
          renderer: 'declarative',
          source: null,
          entry: null,
          actionId: 'load',
          targetManifestId: 'demo.orders',
          targetKind: 'task',
        }],
        actions: [{
          pluginRegistrationId: detail.registrationId,
          pluginManifestId: detail.manifestId,
          pluginName: detail.name,
          slotId: 'analyze',
          label: '分析最近产物',
          kind: 'invoke_action',
          actionId: 'generate',
          viewId: null,
        }],
      }),
    })
    renderApp(shellPort(), '/tasks/t1', { pagesPort: port })
    expect(await screen.findByRole('tab', { name: /插件分析/ })).toBeInTheDocument()
    expect(await screen.findByRole('heading', { name: '真实动作结果' })).toBeInTheDocument()
    expect(screen.getByRole('region', { name: '当前执行' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '运行' })).toBeEnabled()

    fireEvent.click(screen.getByRole('button', { name: '分析最近产物' }))
    await waitFor(() => expect(port.startPluginAction).toHaveBeenCalledWith(
      expect.objectContaining({
        actionId: 'generate', slot: 'detailAction:analyze', targetRegistrationId: 't1',
      }),
    ))
  })
})

describe('插件主题目录与降级', () => {
  it('合并真实 themes/*.json 目录，注入 tokens/对比度警告；持久化失败沿用外观错误且不伪造保存', async () => {
    const base = themeCatalog()
    const shell = withPluginShellCapabilities(shellPort({
      loadThemeCatalog: vi.fn().mockResolvedValue(base),
      updateAppearance: vi.fn().mockRejectedValue(new Error('unsupported theme')),
    }), {
      getPluginThemeCatalog: vi.fn().mockResolvedValue(pluginThemeCatalog()),
    })
    const merged = await shell.loadThemeCatalog!()
    expect(merged.themes.some((theme) => theme.id === 'plugin:home.example.theme:ocean')).toBe(true)
    expect(merged.warnings).toContain('示例主题存在一处非阻塞警告')

    const selected = { ...base, preference: 'plugin:home.example.theme:ocean' as const }
    const withSelection = pluginThemeSnapshot(selected, pluginThemeCatalog())
    expect(withSelection.resolvedTokens['--bg-canvas']).toBe('#123456')
    expect(withSelection.activeThemeId).toBe('plugin:home.example.theme:ocean')
  })

  it('所选主题缺失时回退对应内置基线，不遗留插件 tokens', async () => {
    const base = themeCatalog({ preference: 'plugin:gone:ocean' as const })
    const shell = withPluginShellCapabilities(shellPort({
      loadThemeCatalog: vi.fn().mockResolvedValue(base),
    }), { getPluginThemeCatalog: vi.fn().mockResolvedValue({ themes: [], warnings: [] }) })
    const merged = await shell.loadThemeCatalog!()
    const resolved = pluginThemeSnapshot(merged, { themes: [], warnings: [] })
    expect(resolved.resolvedTokens).toEqual({})
    expect(merged.themes.map((theme) => theme.id)).toEqual(['notion-linear', 'cyberpunk-2077'])
  })
})
