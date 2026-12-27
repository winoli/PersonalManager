import type {
  PluginActionRunView,
  PluginPackageDetail,
  PluginThemeCatalog,
  PluginThemeCatalogEntry,
} from '@/api/client'

export function pluginDetail(overrides: Partial<PluginPackageDetail> = {}): PluginPackageDetail {
  return {
    registrationId: '019ac200-1122-7000-8000-000000000001',
    manifestId: 'home.example.media',
    name: '媒体工作台',
    version: '1.2.0',
    kind: 'plugin',
    path: 'D:\\Plugins\\media',
    trusted: true,
    available: true,
    packageGeneration: 3,
    authorizationRevision: 2,
    kvVersion: 1,
    kvUsage: { usedBytes: 128, maxBytes: 10 * 1024 * 1024, entries: 1 },
    contributions: {
      uiRoot: 'ui',
      sidebarPages: [
        {
          id: 'studio',
          title: '创作工作台',
          renderer: 'declarative',
          actionId: 'load',
          order: 1,
        },
      ],
      dashboardWidgets: [
        {
          id: 'summary',
          title: '今日汇总',
          size: 'md',
          renderer: 'declarative',
          actionId: 'load',
          refreshSeconds: 60,
        },
      ],
      detailTabs: [],
      detailActions: [],
      themes: [],
    },
    declaredPermissions: ['actions'],
    permissions: ['actions'],
    enabledSlots: {
      sidebarPages: { studio: true },
      dashboardWidgets: { summary: true },
      detailTabs: {},
      detailActions: {},
      themes: {},
    },
    widgetOrder: ['summary'],
    authorizedTargets: [],
    allowedMediaRoots: [],
    devUiUrl: null,
    actionConcurrencyLimit: null,
    effectiveActionConcurrencyLimit: 4,
    actionIds: ['load', 'generate'],
    serviceDependencies: [],
    themes: [],
    updatedAt: '2026-12-27T01:02:03.000Z',
    ...overrides,
  }
}

export function pluginActionRun(overrides: Partial<PluginActionRunView> = {}): PluginActionRunView {
  return {
    id: '019ac2a0-4c91-7000-8a11-3f2b1c9d0e11',
    registrationId: '019ac200-1122-7000-8000-000000000001',
    actionId: 'load',
    slot: 'sidebarPage:studio',
    targetRegistrationId: null,
    payloadKeys: [],
    packageGeneration: 3,
    state: 'succeeded',
    exitCode: 0,
    timedOut: false,
    cancelled: false,
    result: {
      runId: '019ac2a0-4c91-7000-8a11-3f2b1c9d0e11',
      exitCode: 0,
      timedOut: false,
      cancelled: false,
      results: [],
      uiBlocks: [],
      artifacts: [],
      links: [],
      warnings: [],
    },
    logPath: null,
    startedAt: '2026-12-27T01:02:03.000Z',
    finishedAt: '2026-12-27T01:02:04.000Z',
    durationMs: 1000,
    ...overrides,
  }
}

export function pluginThemeCatalog(): PluginThemeCatalog {
  // globalId 是后端读模型的可选扩展字段（pluginTheme.ts 兼容读取）；
  // 8.1 的 src/api 类型尚未声明，测试夹具用断言补充，不改动 src/api。
  const themes = [
    {
      id: 'ocean',
      globalId: 'plugin:home.example.theme:ocean',
      name: 'Ocean',
      appearance: 'light',
      extends: 'notion-linear',
      source: 'plugin',
      pluginRegistrationId: '019ac200-1122-7000-8000-000000000009',
      pluginManifestId: 'home.example.theme',
      tokens: { '--bg-canvas': '#123456', '--accent-primary': 'rgb(1, 2, 3)' },
      warnings: ['正文对比度需要复查'],
      contrast: [
        { foreground: '#111111', background: '#ffffff', ratio: '3.2:1', passesAa: false },
      ],
    },
  ] as unknown as PluginThemeCatalogEntry[]
  return {
    warnings: ['示例主题存在一处非阻塞警告'],
    themes,
  }
}
