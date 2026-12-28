import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type {
  PluginActionRunView,
  PluginPackageDetail,
  PluginThemeCatalog,
} from '@/api/client'
import type { ShellPort } from '@/components/shell/contracts'
import {
  applyAppearanceSnapshot,
  mockMatchMedia,
  navItem,
  navSnapshot,
  pagesPort,
  pluginEntry,
  renderApp,
  themeCatalog,
} from '@/test/helpers'
import {
  pluginActionRun,
  pluginDetail,
  pluginThemeCatalog,
} from '@/test/pluginFixtures'

function shellPort(overrides: Partial<ShellPort> = {}): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
    ...overrides,
  }
}

function withPlugins(
  port: ReturnType<typeof pagesPort>,
  detail: PluginPackageDetail,
  finalRun: PluginActionRunView = pluginActionRun(),
  overrides: Partial<ReturnType<typeof pagesPort>> = {},
) {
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
      kvVersion: detail.kvVersion,
      authorizationRevision: detail.authorizationRevision,
      authorizationDiff: {
        addedPermissions: [],
        removedPermissions: [],
        addedSlots: [],
        removedSlots: [],
        addedActions: [],
        removedActions: [],
        addedTargets: [],
        removedTargets: [],
        addedServiceDependencies: [],
        removedServiceDependencies: [],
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
    controlPluginService: vi.fn().mockResolvedValue(undefined),
    ...overrides,
  })
  return { port, finalRun }
}

describe('e2e：离线插件声明式页面与主题切换（doc/01 §12.3 #1/#2、doc/04 §15.7）', () => {
  it('侧栏入口打开声明式插件页，真实动作结果渲染 ui.blocks，切换主题保持路由与内容', async () => {
    mockMatchMedia({ dark: false })
    const baseDetail = pluginDetail()
    const detail = pluginDetail({
      registrationId: 'reg-hello',
      manifestId: 'pm.example.declarative.hello',
      name: '声明式面板',
      contributions: {
        ...baseDetail.contributions,
        sidebarPages: [
          {
            id: 'hello',
            title: '声明式面板',
            icon: 'sparkles',
            renderer: 'declarative',
            actionId: 'render',
            order: 10,
          },
        ],
        dashboardWidgets: [],
      },
      declaredPermissions: ['actions'],
      permissions: ['actions'],
      actionIds: ['render'],
      serviceDependencies: [],
      themes: [],
    })
    const finalRun = pluginActionRun({
      registrationId: detail.registrationId,
      actionId: 'render',
      result: {
        ...pluginActionRun().result!,
        uiBlocks: [
          {
            type: 'ui.blocks',
            sectionId: 'hello',
            mode: 'replace',
            blocks: [
              { kind: 'heading', level: 2, text: '声明式面板' },
              { kind: 'stats', items: [{ label: '协议', value: 'PMSP 1.2' }] },
            ],
          },
        ],
      },
    })
    const { port } = withPlugins(pagesPort(), detail, finalRun)
    let server = themeCatalog()
    const loadThemeCatalog = vi.fn(async () => server)
    const updateAppearance = vi.fn(async (update) => {
      server = applyAppearanceSnapshot(server, update, 'light')
      return server
    })
    const shell = shellPort({
      loadNavigation: vi.fn().mockResolvedValue(
        navSnapshot({
          pluginSidebarEntries: [
            pluginEntry(detail.registrationId, 'hello', '声明式面板', { order: 10 }),
          ],
        }),
      ),
      loadThemeCatalog,
      updateAppearance,
    })
    renderApp(shell, '/dashboard', { pagesPort: port })

    const sidebar = await screen.findByRole('complementary', { name: '家庭 PC 软件助手' })
    const entry = await within(sidebar).findByRole('button', { name: '声明式面板' })
    fireEvent.click(entry)
    expect(window.location.pathname).toBe(`/plugins/${detail.registrationId}/hello`)

    expect(
      await screen.findByRole('heading', { level: 2, name: '声明式面板' }),
    ).toBeInTheDocument()
    expect(await screen.findByText('PMSP 1.2')).toBeInTheDocument()
    await waitFor(() =>
      expect(port.startPluginAction).toHaveBeenCalledWith({
        registrationId: detail.registrationId,
        actionId: 'render',
        slot: 'sidebarPage:hello',
        payload: {},
        targetRegistrationId: null,
      }),
    )

    fireEvent.click(screen.getByRole('button', { name: /切换主题与密度/ }))
    const popover = screen.getByRole('dialog', { name: '外观与主题设置' })
    fireEvent.click(within(popover).getByRole('radio', { name: /Cyberpunk 2077/ }))
    await waitFor(() =>
      expect(updateAppearance).toHaveBeenCalledWith({ preference: 'cyberpunk-2077' }),
    )
    await waitFor(() =>
      expect(document.documentElement.getAttribute('data-theme-id')).toBe('cyberpunk-2077'),
    )
    expect(window.location.pathname).toBe(`/plugins/${detail.registrationId}/hello`)
    expect(screen.getByRole('heading', { level: 2, name: '声明式面板' })).toBeInTheDocument()
  })
})

describe('e2e：插件服务依赖与权限管理（doc/01 §12.4 #4/#5、doc/04 §15.7）', () => {
  it('展示共享服务降级状态，控制走真实端口并遵守共享确认，撤权勾选立即提交后端', async () => {
    const detail = pluginDetail({
      registrationId: 'reg-bind',
      manifestId: 'pm.acceptance.plugin-a',
      name: '共享服务插件',
      declaredPermissions: ['actions', 'capabilities'],
      permissions: ['actions', 'capabilities'],
      serviceDependencies: [
        {
          manifestId: 'pm.acceptance.media-service',
          minVersion: '1.0.0',
          maxVersionExclusive: '2.0.0',
        },
      ],
    })
    const binding = {
      id: 'binding-1',
      pluginRegistrationId: detail.registrationId,
      serviceRegistrationId: 's1',
      serviceManifestId: 'pm.acceptance.media-service',
      declaredFingerprint: 'sha256:declared',
      minVersion: '1.0.0',
      maxVersionExclusive: '2.0.0',
      state: 'incompatible' as const,
      serviceVersion: '2.1.0',
      sessionId: null,
      url: null,
      shared: true,
      otherPluginRegistrationIds: ['reg-plugin-b'],
      createdAt: '2026-12-26T01:02:03.000Z',
      updatedAt: '2026-12-26T01:02:03.000Z',
    }
    const { port } = withPlugins(
      pagesPort(),
      detail,
      pluginActionRun(),
      {
        listPluginServiceDependencies: vi.fn().mockResolvedValue([binding]),
        getPluginContributions: vi.fn().mockResolvedValue({ tabs: [], actions: [] }),
      },
    )
    const confirm = vi.spyOn(window, 'confirm').mockReturnValue(true)
    const shell = shellPort({
      loadNavigation: vi.fn().mockResolvedValue(
        navSnapshot({ items: [navItem('service', 's1', '媒体服务')] }),
      ),
    })
    renderApp(shell, `/plugins/${detail.registrationId}`, { pagesPort: port })

    expect(await screen.findByRole('heading', { name: '共享服务插件' })).toBeInTheDocument()
    expect(await screen.findByText(/incompatible/)).toBeInTheDocument()
    expect(screen.getByText(/2\.1\.0/)).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '启动服务' }))
    await waitFor(() =>
      expect(port.controlPluginService).toHaveBeenCalledWith(
        detail.registrationId,
        's1',
        'start',
        true,
      ),
    )
    fireEvent.click(screen.getByRole('button', { name: '停止服务' }))
    await waitFor(() =>
      expect(port.controlPluginService).toHaveBeenCalledWith(
        detail.registrationId,
        's1',
        'stop',
        true,
      ),
    )
    expect(confirm).toHaveBeenCalled()

    fireEvent.click(screen.getByRole('checkbox', { name: 'actions' }))
    await waitFor(() =>
      expect(port.setPluginPermissions).toHaveBeenCalledWith(
        detail.registrationId,
        ['capabilities'],
        true,
      ),
    )
  })
})

describe('e2e：插件主题包合并、实时令牌与缺失降级（doc/01 §12.3 #6、doc/04 §15.5）', () => {
  it('选中插件主题后把白名单语义令牌写入根元素，并可在主题面板识别', async () => {
    mockMatchMedia({ dark: false })
    const base = themeCatalog({
      preference: 'plugin:home.example.theme:ocean',
      activeThemeId: 'plugin:home.example.theme:ocean',
      appearance: 'light',
    })
    const port = pagesPort({
      getPluginThemeCatalog: vi.fn().mockResolvedValue(pluginThemeCatalog()),
    })
    const shell = shellPort({
      loadThemeCatalog: vi.fn().mockResolvedValue(base),
      updateAppearance: vi.fn().mockResolvedValue(base),
    })
    renderApp(shell, '/dashboard', { pagesPort: port })

    await waitFor(() =>
      expect(document.documentElement.getAttribute('data-theme-id')).toBe(
        'plugin:home.example.theme:ocean',
      ),
    )
    expect(document.documentElement.style.getPropertyValue('--bg-canvas')).toBe('#123456')
    fireEvent.click(screen.getByRole('button', { name: /切换主题与密度/ }))
    const popover = screen.getByRole('dialog', { name: '外观与主题设置' })
    expect(within(popover).getByRole('radio', { name: /Ocean/ })).toBeChecked()
  })

  it('插件主题缺失时无感降级回内置主题并清除插件令牌', async () => {
    mockMatchMedia({ dark: false })
    const base = themeCatalog({
      preference: 'plugin:home.example.theme:missing',
      activeThemeId: 'notion-linear',
      appearance: 'light',
    })
    const port = pagesPort({
      getPluginThemeCatalog: vi.fn().mockResolvedValue({ themes: [], warnings: [] } satisfies PluginThemeCatalog),
    })
    const shell = shellPort({
      loadThemeCatalog: vi.fn().mockResolvedValue(base),
      updateAppearance: vi.fn().mockResolvedValue(base),
    })
    renderApp(shell, '/dashboard', { pagesPort: port })

    await waitFor(() =>
      expect(document.documentElement.getAttribute('data-theme-id')).toBe('notion-linear'),
    )
    expect(document.documentElement.style.getPropertyValue('--bg-canvas')).toBe('')
    expect(screen.getByRole('heading', { level: 1, name: '概览' })).toBeInTheDocument()
  })
})

describe('e2e：详情页插件扩展与宿主核心控件并存（doc/01 §12.3 #4、doc/04 §15.7）', () => {
  it('任务页展示插件标签与动作，同时保留宿主执行区与停止控件', async () => {
    const detail = pluginDetail()
    const finalRun = pluginActionRun({
      result: {
        ...pluginActionRun().result!,
        uiBlocks: [
          {
            type: 'ui.blocks',
            sectionId: 'main',
            mode: 'replace',
            blocks: [{ kind: 'heading', level: 2, text: '真实运行结果' }],
          },
        ],
      },
    })
    const { port } = withPlugins(
      pagesPort(),
      detail,
      finalRun,
      {
        getPluginContributions: vi.fn().mockResolvedValue({
          tabs: [
            {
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
            },
          ],
          actions: [
            {
              pluginRegistrationId: detail.registrationId,
              pluginManifestId: detail.manifestId,
              pluginName: detail.name,
              slotId: 'analyze',
              label: '生成分析报告',
              kind: 'invoke_action',
              actionId: 'load',
              viewId: null,
            },
          ],
        }),
      },
    )
    renderApp(shellPort(), '/tasks/t1', { pagesPort: port })

    expect(await screen.findByRole('tab', { name: /插件分析/ })).toBeInTheDocument()
    expect(await screen.findByRole('heading', { name: '真实运行结果' })).toBeInTheDocument()
    expect(screen.getByRole('region', { name: '当前执行' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '运行' })).toBeEnabled()

    fireEvent.click(screen.getByRole('button', { name: '生成分析报告' }))
    await waitFor(() =>
      expect(port.startPluginAction).toHaveBeenCalledWith(
        expect.objectContaining({
          actionId: 'load',
          slot: 'detailAction:analyze',
          targetRegistrationId: 't1',
        }),
      ),
    )
  })
})
