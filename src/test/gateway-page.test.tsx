import { App } from '@/App'
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type {
  AiProviderInput,
  AiProviderView,
  CallerScriptPermission,
  CallerScriptPermissionInput,
  CreatedExternalCaller,
  ExternalCallerInput,
  ExternalCallerView,
  GatewayAuditQuery,
  GatewayAuditRecord,
  GatewaySettings,
  GatewayStatus,
  ModelRouteInput,
  ModelRouteView,
  ProviderTestResult,
  ScriptAiPolicy,
} from '@/api/client'
import type { PagesPort } from '@/components/pages/port'
import type { ShellPort } from '@/components/shell/contracts'
import {
  SAMPLE_TIME,
  gatewayPrincipalUsage,
  gatewayUsageSummary,
  navItem,
  navSnapshot,
  pagesPort,
  renderApp,
} from './helpers'

const DEFAULT_SETTINGS: GatewaySettings = {
  enabled: false,
  autoStart: false,
  port: 17890,
  listenHost: '127.0.0.1',
}

function statusFor(
  settings: GatewaySettings,
  overrides: Partial<GatewayStatus> = {},
): GatewayStatus {
  return {
    settings,
    listenAddress: `127.0.0.1:${settings.port ?? 17890}`,
    activeRunTokens: 0,
    circuitBroken: false,
    circuitPrincipals: [],
    ...overrides,
  }
}

function providerView(overrides: Partial<AiProviderView> = {}): AiProviderView {
  return {
    id: 'prov-1',
    name: 'Main',
    baseUrl: 'https://api.example.test/v1',
    timeoutSeconds: 60,
    enabled: true,
    models: ['gpt-4o', 'gpt-4o-mini'],
    hasApiKey: true,
    credentialsRedacted: true,
    createdAt: SAMPLE_TIME,
    updatedAt: SAMPLE_TIME,
    ...overrides,
  }
}

function routeView(overrides: Partial<ModelRouteView> = {}): ModelRouteView {
  return {
    id: 'route-1',
    alias: 'fast',
    enabled: true,
    targets: [
      { providerId: 'prov-1', model: 'gpt-4o-mini' },
      { providerId: 'prov-2', model: 'gpt-4o' },
    ],
    createdAt: SAMPLE_TIME,
    updatedAt: SAMPLE_TIME,
    ...overrides,
  }
}

function callerView(overrides: Partial<ExternalCallerView> = {}): ExternalCallerView {
  return {
    id: 'caller-1',
    name: 'QQ Bot',
    enabled: true,
    controlRpmLimit: 60,
    tokenPrefix: 'pmx_abcdefgh',
    hasToken: true,
    defaultModel: 'fast',
    allowedModels: ['fast'],
    maxConcurrentStreams: 4,
    rpmLimit: 60,
    dailyRequestLimit: 100,
    dailyTokenLimit: 50000,
    maxTokensPerRequest: 2048,
    lastActiveAt: null,
    credentialsRedacted: true,
    createdAt: SAMPLE_TIME,
    updatedAt: SAMPLE_TIME,
    ...overrides,
  }
}

function policyView(overrides: Partial<ScriptAiPolicy> = {}): ScriptAiPolicy {
  return {
    registrationId: 't1',
    enabled: true,
    defaultModel: 'fast',
    allowedModels: ['fast', 'smart'],
    maxConcurrentStreams: 4,
    rpmLimit: 60,
    dailyRequestLimit: 100,
    dailyTokenLimit: 50000,
    maxTokensPerRequest: 2048,
    updatedAt: SAMPLE_TIME,
    ...overrides,
  }
}

function auditRecord(overrides: Partial<GatewayAuditRecord> = {}): GatewayAuditRecord {
  return {
    id: 1,
    createdAt: SAMPLE_TIME,
    principalType: 'external_caller',
    principalId: 'caller-1',
    entryType: 'ai_proxy',
    action: 'chat.completions',
    targetModel: 'fast',
    targetRegistrationId: null,
    upstreamProvider: 'Main',
    upstreamModel: 'gpt-4o-mini',
    durationMs: 42,
    inputTokens: 120,
    outputTokens: 45,
    statusCode: 200,
    errorCode: null,
    ...overrides,
  }
}

function renderGateway(
  overrides: Partial<PagesPort> = {},
  options: { navItems?: ReturnType<typeof navItem>[]; loadNavigation?: ReturnType<typeof vi.fn> } = {},
) {
  const port = pagesPort({
    getGatewaySettings: vi.fn().mockResolvedValue(DEFAULT_SETTINGS),
    getGatewayStatus: vi.fn().mockResolvedValue(statusFor(DEFAULT_SETTINGS)),
    listAiProviders: vi.fn().mockResolvedValue([]),
    listAiModelRoutes: vi.fn().mockResolvedValue([]),
    listExternalCallers: vi.fn().mockResolvedValue([]),
    ...overrides,
  })
  const loadNavigation =
    options.loadNavigation ??
    vi.fn().mockResolvedValue(
      navSnapshot({
        items: options.navItems ?? [],
      }),
    )
  const shell: ShellPort = {
    loadNavigation: loadNavigation as unknown as ShellPort['loadNavigation'],
  }
  renderApp(shell, '/gateway', { pagesPort: port })
  return { port, loadNavigation }
}

async function openTab(name: string): Promise<void> {
  const user = await screen.findByRole('tab', { name })
  fireEvent.click(user)
}

describe('AI 网关 · 概览与设置', () => {
  it('展示监听状态、回环地址说明、活跃运行期令牌、每日熔断状态与复制地址', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    const settings = { ...DEFAULT_SETTINGS, enabled: false }
    const status = statusFor(settings, {
      activeRunTokens: 2,
      circuitBroken: true,
      circuitPrincipals: ['caller:caller-1', 'registration:t1'],
    })
    const getGatewaySettings = vi.fn().mockResolvedValue(settings)
    const getGatewayStatus = vi.fn().mockResolvedValue(status)
    renderGateway(
      {
        getGatewaySettings,
        getGatewayStatus,
        listExternalCallers: vi.fn().mockResolvedValue([callerView()]),
      },
      {
        navItems: [
          navItem('task', 't1', '订单同步'),
          navItem('service', 's1', '后台服务', { summaryKind: 'running', activeCount: 1 }),
        ],
      },
    )

    expect(await screen.findByRole('button', { name: '开启网关' })).toBeEnabled()
    expect(getGatewaySettings).toHaveBeenCalledTimes(1)
    expect(getGatewayStatus).toHaveBeenCalledTimes(1)
    const header = screen.getByRole('banner', { name: 'AI 网关概览' })
    expect(within(header).getByText('已停止')).toBeInTheDocument()
    expect(within(header).getByText('监听地址：127.0.0.1:17890')).toBeInTheDocument()
    expect(screen.getByText(/仅绑定本机回环地址 127\.0\.0\.1/)).toBeInTheDocument()
    expect(screen.getByText('活跃运行期令牌')).toBeInTheDocument()
    expect(screen.getByText('2')).toBeInTheDocument()
    expect(screen.getByText('今日已熔断')).toBeInTheDocument()
    expect(
      screen.getByText(/QQ Bot（caller:caller-1）、订单同步（registration:t1）/),
    ).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: '概览与配额' })).toHaveAttribute(
      'aria-selected',
      'true',
    )
    expect(screen.getByRole('tab', { name: '上游与模型路由' })).toHaveAttribute(
      'aria-selected',
      'false',
    )

    const copyV1 = screen.getByRole('button', { name: '复制 /v1 入口' })
    expect(copyV1).toHaveTextContent('复制 /v1 入口')
    fireEvent.click(copyV1)
    await waitFor(() => expect(writeText).toHaveBeenLastCalledWith('http://127.0.0.1:17890/v1'))
    const copyMcp = screen.getByRole('button', { name: '复制 /mcp 端点' })
    expect(copyMcp).toHaveTextContent('复制 /mcp 端点')
    fireEvent.click(copyMcp)
    await waitFor(() => expect(writeText).toHaveBeenLastCalledWith('http://127.0.0.1:17890/mcp'))
  })

  it('页头状态以 listening/bindError 为准：端口绑定失败时展示原因', async () => {
    const settings = { ...DEFAULT_SETTINGS, enabled: true }
    const status = statusFor(settings, {
      listening: false,
      bindError: '端口 17890 已被其他进程占用',
    })
    const getGatewaySettings = vi.fn().mockResolvedValue(settings)
    const getGatewayStatus = vi.fn().mockResolvedValue(status)
    renderGateway({ getGatewaySettings, getGatewayStatus })

    expect(await screen.findByRole('button', { name: '停止网关' })).toBeEnabled()
    const header = screen.getByRole('banner', { name: 'AI 网关概览' })
    expect(within(header).getByText('端口绑定失败')).toBeInTheDocument()
    expect(
      within(header).getByText('端口绑定失败：端口 17890 已被其他进程占用'),
    ).toBeInTheDocument()
  })

  it('已启用但未监听时明确提示，不再把 savedSettings.enabled 当作监听状态', async () => {
    const settings = { ...DEFAULT_SETTINGS, enabled: true }
    const status = statusFor(settings, { listening: false, bindError: null })
    const getGatewaySettings = vi.fn().mockResolvedValue(settings)
    const getGatewayStatus = vi.fn().mockResolvedValue(status)
    renderGateway({ getGatewaySettings, getGatewayStatus })

    expect(await screen.findByRole('button', { name: '停止网关' })).toBeEnabled()
    const header = screen.getByRole('banner', { name: 'AI 网关概览' })
    expect(within(header).getByText('已启用但未监听')).toBeInTheDocument()
    expect(within(header).queryByText('监听中')).toBeNull()
  })

  it('外壳导航刷新（refreshToken 变化）时重新拉取网关设置与状态', async () => {
    const listenerRef: { current: ((event: { topic: string }) => void) | null } = { current: null }
    const subscribe = vi.fn((cb: (event: { topic: string }) => void) => {
      listenerRef.current = cb
      return () => {
        listenerRef.current = null
      }
    })
    const getGatewaySettings = vi.fn().mockResolvedValue(DEFAULT_SETTINGS)
    const getGatewayStatus = vi.fn().mockResolvedValue(statusFor(DEFAULT_SETTINGS))
    const port = pagesPort({ getGatewaySettings, getGatewayStatus })
    const loadNavigation = vi.fn().mockResolvedValue(navSnapshot())
    const shell: ShellPort = {
      loadNavigation: loadNavigation as unknown as ShellPort['loadNavigation'],
      subscribe: subscribe as unknown as ShellPort['subscribe'],
    }
    window.history.replaceState(null, '', '/gateway')
    render(<App port={shell} pagesPort={port} navigateEvents={null} />)

    expect(await screen.findByRole('button', { name: '开启网关' })).toBeEnabled()
    expect(getGatewayStatus).toHaveBeenCalledTimes(1)

    listenerRef.current?.({ topic: 'navigation' })
    await waitFor(() => expect(getGatewayStatus).toHaveBeenCalledTimes(2))
    expect(getGatewaySettings).toHaveBeenCalledTimes(2)
    // 今日用量作为独立资源一并跟随外部刷新重载。
    await waitFor(() =>
      expect(port.getGatewayUsageSummary).toHaveBeenCalledTimes(2),
    )
  })

  it('启停与端口设置走真实 IPC、回读状态、刷新外壳并提示需重启的常驻服务', async () => {
    let saved: GatewaySettings = { ...DEFAULT_SETTINGS }
    let status = statusFor(saved, { listening: false })
    const getGatewaySettings = vi.fn(async () => saved)
    const getGatewayStatus = vi.fn(async () => status)
    const updateGatewaySettings = vi.fn(async (next: GatewaySettings) => {
      saved = next
      status = { ...statusFor(next), listening: next.enabled === true }
      return next
    })
    const { loadNavigation } = renderGateway(
      { getGatewaySettings, getGatewayStatus, updateGatewaySettings },
      {
        navItems: [
          navItem('service', 's1', '后台服务', { summaryKind: 'running', activeCount: 1 }),
          navItem('service', 's2', '已停止服务', { summaryKind: 'idle', activeCount: 0 }),
        ],
      },
    )

    await screen.findByRole('button', { name: '开启网关' })
    await waitFor(() => expect(loadNavigation).toHaveBeenCalledTimes(1))
    fireEvent.click(screen.getByRole('button', { name: '开启网关' }))
    await waitFor(() => expect(updateGatewaySettings).toHaveBeenCalledTimes(1))
    expect(updateGatewaySettings).toHaveBeenLastCalledWith({
      enabled: true,
      autoStart: false,
      port: 17890,
      listenHost: '127.0.0.1',
    })
    await waitFor(() => expect(getGatewayStatus).toHaveBeenCalledTimes(2))
    expect(await screen.findByText('网关已开启。')).toBeInTheDocument()
    expect(screen.getByText('监听中')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '停止网关' })).toBeEnabled()
    const restart = await screen.findByRole('region', { name: '需要重启的常驻服务' })
    expect(within(restart).getByText(/后台服务/)).toBeInTheDocument()
    expect(within(restart).getByText(/需要重启后才能注入最新的网关地址与临时令牌/)).toBeInTheDocument()
    expect(within(restart).queryByText(/已停止服务/)).toBeNull()
    await waitFor(() => expect(loadNavigation).toHaveBeenCalledTimes(2))
    fireEvent.click(within(restart).getByRole('button', { name: '知道了' }))
    expect(
      screen.queryByRole('region', { name: '需要重启的常驻服务' }),
    ).toBeNull()

    // 本地校验阻止无效端口。
    const portInput = screen.getByLabelText('本地端口')
    fireEvent.change(portInput, { target: { value: '80' } })
    fireEvent.click(screen.getByRole('button', { name: '保存网关设置' }))
    expect(await screen.findByText('本地端口必须为 1024–65535 之间的整数。')).toBeInTheDocument()
    expect(updateGatewaySettings).toHaveBeenCalledTimes(1)

    fireEvent.change(portInput, { target: { value: '18080' } })
    fireEvent.click(screen.getByLabelText('随客户端启动自动开启'))
    fireEvent.click(screen.getByRole('button', { name: '保存网关设置' }))
    await waitFor(() => expect(updateGatewaySettings).toHaveBeenCalledTimes(2))
    expect(updateGatewaySettings).toHaveBeenLastCalledWith({
      enabled: true,
      autoStart: true,
      port: 18080,
      listenHost: '127.0.0.1',
    })
    await waitFor(() => expect(getGatewaySettings).toHaveBeenCalledTimes(3))
    expect(await screen.findByText('网关设置已保存。')).toBeInTheDocument()
    expect(screen.getByText('监听地址：127.0.0.1:18080')).toBeInTheDocument()
    expect(
      await screen.findByRole('region', { name: '需要重启的常驻服务' }),
    ).toHaveTextContent(/后台服务/)
    await waitFor(() => expect(loadNavigation).toHaveBeenCalledTimes(3))

    // 停止网关失败原样回显，不伪造已停止状态；失败分支重新拉取整个 bundle（设置+状态）。
    updateGatewaySettings.mockRejectedValueOnce(
      Object.assign(new Error('gateway port must be within 1024..=65535'), {
        code: 'validation',
        detail: 'validation',
        retryable: false,
      }),
    )
    fireEvent.click(screen.getByRole('button', { name: '停止网关' }))
    expect(
      await screen.findByText('停止网关失败：gateway port must be within 1024..=65535'),
    ).toBeInTheDocument()
    expect(screen.getByText('监听中')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '停止网关' })).toBeInTheDocument()
    await waitFor(() => expect(getGatewayStatus).toHaveBeenCalledTimes(4))
    expect(getGatewaySettings).toHaveBeenCalledTimes(4)
  })

  it('读取网关状态失败时显示错误并可重试', async () => {
    const getGatewaySettings = vi
      .fn()
      .mockRejectedValueOnce(new Error('数据库忙'))
      .mockResolvedValue(DEFAULT_SETTINGS)
    const getGatewayStatus = vi.fn().mockResolvedValue(statusFor(DEFAULT_SETTINGS))
    renderGateway({ getGatewaySettings, getGatewayStatus })
    expect(await screen.findByText('读取网关状态失败：数据库忙')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByRole('button', { name: '开启网关' })).toBeInTheDocument()
    expect(getGatewaySettings).toHaveBeenCalledTimes(2)
  })
})

describe('AI 网关 · 今日用量', () => {
  it('概览与配额展示今日汇总与各调用主体配额占用：≥80% 警告、100% 错误、无限制', async () => {
    const usage = gatewayUsageSummary({
      date: '2026-12-29',
      totalRequests: 143,
      errorRequests: 7,
      totalInputTokens: 1200,
      totalOutputTokens: 3400,
      principals: [
        gatewayPrincipalUsage({
          principalId: 'reg:t1',
          principalName: '订单同步',
          requests: 90,
          inputTokens: 400,
          outputTokens: 200,
          dailyRequestLimit: 100,
          dailyTokenLimit: 1000,
        }),
        gatewayPrincipalUsage({
          principalId: 'caller-1',
          principalName: 'QQ Bot',
          requests: 50,
          inputTokens: 700,
          outputTokens: 3100,
          dailyRequestLimit: 50,
          dailyTokenLimit: null,
        }),
        gatewayPrincipalUsage({
          principalId: 'reg:t9',
          principalName: null,
          requests: 3,
          inputTokens: 0,
          outputTokens: 0,
          dailyRequestLimit: null,
          dailyTokenLimit: null,
        }),
      ],
    })
    const getGatewayUsageSummary = vi.fn().mockResolvedValue(usage)
    renderGateway({ getGatewayUsageSummary })
    await openTab('概览与配额')

    const card = await screen.findByRole('region', { name: '今日用量' })
    expect(getGatewayUsageSummary).toHaveBeenCalledTimes(1)
    expect(within(card).getByText('本地自然日 2026-12-29')).toBeInTheDocument()
    expect(within(card).getByText('143')).toBeInTheDocument()
    expect(within(card).getByText('失败 7')).toBeInTheDocument()
    expect(within(card).getByText('1200')).toBeInTheDocument()
    expect(within(card).getByText('3400')).toBeInTheDocument()

    const table = within(card).getByRole('table', { name: '调用主体用量与配额占用' })
    expect(
      within(table).getByRole('columnheader', { name: '调用主体' }),
    ).toBeInTheDocument()
    expect(
      within(table).getByRole('columnheader', { name: '请求数（每日上限）' }),
    ).toBeInTheDocument()

    // 90% 请求配额 → 警告；60% Token 配额 → 普通
    const ordersRow = within(table).getByRole('row', { name: '订单同步 的当日用量' })
    expect(within(ordersRow).getByText('90 / 100')).toBeInTheDocument()
    const requestMeter = within(ordersRow).getByRole('progressbar', {
      name: '订单同步 请求配额',
    })
    expect(requestMeter).toHaveAttribute('aria-valuenow', '90')
    expect(requestMeter).toHaveAttribute('data-tone', 'warning')
    const tokenMeter = within(ordersRow).getByRole('progressbar', {
      name: '订单同步 Token 配额',
    })
    expect(tokenMeter).toHaveAttribute('aria-valuenow', '60')
    expect(tokenMeter).toHaveAttribute('data-tone', 'neutral')
    expect(within(ordersRow).getByText('输入 400 · 输出 200')).toBeInTheDocument()

    // 100% 请求配额 → 错误；Token 无限制 → 不渲染进度条
    const callerRow = within(table).getByRole('row', { name: 'QQ Bot 的当日用量' })
    expect(within(callerRow).getByText('50 / 50')).toBeInTheDocument()
    expect(
      within(callerRow).getByRole('progressbar', { name: 'QQ Bot 请求配额' }),
    ).toHaveAttribute('data-tone', 'error')
    expect(within(callerRow).getByText('3800 · 无限制')).toBeInTheDocument()
    expect(within(callerRow).queryByRole('progressbar', { name: /Token 配额/ })).toBeNull()

    // 名称缺失时回退为 principalId，且完全无限额时不渲染任何进度条
    const fallbackRow = within(table).getByRole('row', { name: 'reg:t9 的当日用量' })
    expect(within(fallbackRow).getByText('3 · 无限制')).toBeInTheDocument()
    expect(within(fallbackRow).queryByRole('progressbar')).toBeNull()
  })

  it('今日暂无转发时展示诚实空态，不渲染表格', async () => {
    renderGateway({})
    await openTab('概览与配额')

    const card = await screen.findByRole('region', { name: '今日用量' })
    expect(within(card).getByText('今日暂无转发。')).toBeInTheDocument()
    expect(within(card).queryByRole('table')).toBeNull()
    expect(within(card).getAllByText('0').length).toBeGreaterThanOrEqual(3)
  })

  it('用量加载失败展示错误并可重试，不伪造数据', async () => {
    const getGatewayUsageSummary = vi
      .fn()
      .mockRejectedValueOnce(new Error('数据库忙'))
      .mockResolvedValue(
        gatewayUsageSummary({
          totalRequests: 5,
          principals: [gatewayPrincipalUsage({ requests: 5 })],
        }),
      )
    renderGateway({ getGatewayUsageSummary })
    await openTab('概览与配额')

    const card = await screen.findByRole('region', { name: '今日用量' })
    expect(
      await within(card).findByText('读取今日用量失败：数据库忙'),
    ).toBeInTheDocument()
    expect(within(card).queryByRole('table')).toBeNull()

    fireEvent.click(within(card).getByRole('button', { name: '重试' }))
    await waitFor(() => expect(getGatewayUsageSummary).toHaveBeenCalledTimes(2))
    expect(await within(card).findByText('5')).toBeInTheDocument()
    expect(within(card).getByRole('table', { name: '调用主体用量与配额占用' })).toBeInTheDocument()
  })
})

describe('AI 网关 · Provider 与模型路由', () => {
  it('Provider：表单校验、API Key 不回显/留空保持/替换/清除、测试连通性、启停删除与错误回显', async () => {
    let providers: AiProviderView[] = [providerView()]
    const listAiProviders = vi.fn(async () => providers)
    const createAiProvider = vi.fn(async (input: AiProviderInput) => {
      const created = providerView({
        id: 'prov-new',
        name: input.name,
        baseUrl: input.baseUrl,
        timeoutSeconds: input.timeoutSeconds ?? 60,
        enabled: input.enabled ?? true,
        models: input.models ?? [],
        hasApiKey: typeof input.apiKey === 'string' && input.apiKey.length > 0,
      })
      providers = [...providers, created]
      return created
    })
    const updateAiProvider = vi.fn(async (providerId: string, input: AiProviderInput) => {
      const existing = providers.find((item) => item.id === providerId)
      if (!existing) throw new Error('provider not found')
      const updated: AiProviderView = {
        ...existing,
        name: input.name,
        baseUrl: input.baseUrl,
        timeoutSeconds: input.timeoutSeconds ?? existing.timeoutSeconds,
        enabled: input.enabled ?? existing.enabled,
        models: input.models ?? existing.models,
      }
      providers = providers.map((item) => (item.id === providerId ? updated : item))
      return updated
    })
    const deleteAiProvider = vi.fn(async (providerId: string) => {
      providers = providers.filter((item) => item.id !== providerId)
    })
    const testAiProvider = vi
      .fn()
      .mockResolvedValueOnce({
        ok: true,
        statusCode: 200,
        latencyMs: 37,
        errorSummary: null,
      } satisfies ProviderTestResult)
      .mockResolvedValueOnce({
        ok: false,
        statusCode: 500,
        latencyMs: 120,
        errorSummary: 'HTTP 500',
      } satisfies ProviderTestResult)
      .mockRejectedValueOnce(
        Object.assign(new Error('provider test timed out'), {
          code: 'unavailable',
          detail: 'unavailable',
          retryable: true,
        }),
      )
    renderGateway({
      listAiProviders,
      createAiProvider,
      updateAiProvider,
      deleteAiProvider,
      testAiProvider,
    })

    await openTab('上游与模型路由')
    const region = await screen.findByRole('region', { name: '上游 Provider' })
    expect(await within(region).findByText('Main')).toBeInTheDocument()
    const row = within(region).getByRole('article', { name: 'Main' })
    expect(within(row).getByText('已启用')).toBeInTheDocument()
    expect(within(row).getByText('API Key 已配置')).toBeInTheDocument()
    expect(within(row).getByText('凭据已脱敏')).toBeInTheDocument()
    expect(row).toHaveTextContent('基础地址：https://api.example.test/v1')
    expect(row).toHaveTextContent('超时 60 秒')
    expect(row).toHaveTextContent('模型：gpt-4o、gpt-4o-mini')

    // 新建校验与提交。
    fireEvent.click(within(region).getByRole('button', { name: '新建 Provider' }))
    let form = within(region).getByRole('form', { name: '新建 Provider' })
    fireEvent.click(within(form).getByRole('button', { name: '保存 Provider' }))
    expect(await within(form).findByText('Provider 名称需为 1–100 个字符。')).toBeInTheDocument()
    expect(within(form).getByText('请填写基础地址（Base URL）。')).toBeInTheDocument()
    expect(createAiProvider).not.toHaveBeenCalled()

    fireEvent.change(within(form).getByLabelText('Provider 名称'), {
      target: { value: 'Backup' },
    })
    fireEvent.change(within(form).getByLabelText('基础地址（Base URL）'), {
      target: { value: 'https://backup.example.test/v1' },
    })
    fireEvent.change(within(form).getByLabelText('请求超时（秒）'), { target: { value: '45' } })
    fireEvent.change(within(form).getByLabelText('模型列表'), {
      target: { value: 'gpt-4o-mini\ngpt-4o\ngpt-4o-mini' },
    })
    const keyInput = within(form).getByLabelText('API Key') as HTMLInputElement
    expect(keyInput).toHaveAttribute('type', 'password')
    fireEvent.change(keyInput, { target: { value: 'sk-new-secret' } })
    fireEvent.click(within(form).getByRole('button', { name: '保存 Provider' }))

    await waitFor(() => expect(createAiProvider).toHaveBeenCalledTimes(1))
    expect(createAiProvider).toHaveBeenCalledWith({
      name: 'Backup',
      baseUrl: 'https://backup.example.test/v1',
      timeoutSeconds: 45,
      enabled: true,
      models: ['gpt-4o-mini', 'gpt-4o'],
      apiKey: 'sk-new-secret',
    })
    await waitFor(() => expect(listAiProviders).toHaveBeenCalledTimes(2))
    expect(await within(region).findByText('Provider 已保存。')).toBeInTheDocument()
    expect(within(region).getByRole('article', { name: 'Backup' })).toBeInTheDocument()
    expect(document.body.innerHTML).not.toContain('sk-new-secret')

    // 编辑：API Key 不回填，留空保持。
    fireEvent.click(
      within(within(region).getByRole('article', { name: 'Main' })).getByRole('button', {
        name: '编辑',
      }),
    )
    form = within(region).getByRole('form', { name: '编辑 Provider' })
    expect(within(form).getByText('已保存 API Key（不回显）')).toBeInTheDocument()
    const editKey = within(form).getByLabelText('API Key') as HTMLInputElement
    expect(editKey).toHaveAttribute('type', 'password')
    expect(editKey.value).toBe('')
    fireEvent.change(within(form).getByLabelText('Provider 名称'), {
      target: { value: 'Main 2' },
    })
    fireEvent.click(within(form).getByRole('button', { name: '保存 Provider' }))
    await waitFor(() => expect(updateAiProvider).toHaveBeenCalledTimes(1))
    expect(updateAiProvider).toHaveBeenLastCalledWith('prov-1', {
      name: 'Main 2',
      baseUrl: 'https://api.example.test/v1',
      timeoutSeconds: 60,
      enabled: true,
      models: ['gpt-4o', 'gpt-4o-mini'],
    })
    const keptKeyInput = updateAiProvider.mock.calls[0][1]
    expect(keptKeyInput).not.toHaveProperty('apiKey')
    expect(keptKeyInput).not.toHaveProperty('clearApiKey')
    await waitFor(() => expect(listAiProviders).toHaveBeenCalledTimes(3))
    expect(within(region).getByRole('article', { name: 'Main 2' })).toBeInTheDocument()

    // 再次编辑填写新 API Key。
    fireEvent.click(
      within(within(region).getByRole('article', { name: 'Main 2' })).getByRole('button', {
        name: '编辑',
      }),
    )
    form = within(region).getByRole('form', { name: '编辑 Provider' })
    fireEvent.change(within(form).getByLabelText('API Key'), {
      target: { value: 'sk-rotated-secret' },
    })
    fireEvent.click(within(form).getByRole('button', { name: '保存 Provider' }))
    await waitFor(() => expect(updateAiProvider).toHaveBeenCalledTimes(2))
    expect(updateAiProvider.mock.calls[1][1].apiKey).toBe('sk-rotated-secret')
    await waitFor(() => expect(listAiProviders).toHaveBeenCalledTimes(4))
    expect(document.body.innerHTML).not.toContain('sk-rotated-secret')

    // 显式清除 API Key。
    fireEvent.click(
      within(within(region).getByRole('article', { name: 'Main 2' })).getByRole('button', {
        name: '编辑',
      }),
    )
    form = within(region).getByRole('form', { name: '编辑 Provider' })
    fireEvent.click(within(form).getByLabelText('清除已保存的 API Key'))
    expect(within(form).getByLabelText('API Key')).toBeDisabled()
    fireEvent.click(within(form).getByRole('button', { name: '保存 Provider' }))
    await waitFor(() => expect(updateAiProvider).toHaveBeenCalledTimes(3))
    expect(updateAiProvider.mock.calls[2][1].clearApiKey).toBe(true)
    expect(updateAiProvider.mock.calls[2][1]).not.toHaveProperty('apiKey')
    await waitFor(() => expect(listAiProviders).toHaveBeenCalledTimes(5))

    // 测试连通性：成功、失败原因与异常回显。
    const mainRow = within(region).getByRole('article', { name: 'Main 2' })
    fireEvent.click(within(mainRow).getByRole('button', { name: '测试连通性' }))
    expect(testAiProvider).toHaveBeenCalledWith('prov-1')
    expect(
      await within(mainRow).findByText('连通性测试通过：HTTP 200，耗时 37 ms。'),
    ).toBeInTheDocument()
    fireEvent.click(within(mainRow).getByRole('button', { name: '测试连通性' }))
    expect(await within(mainRow).findByText(/连通性测试失败：HTTP 500/)).toBeInTheDocument()
    expect(mainRow).toHaveTextContent('耗时 120 ms')
    expect(mainRow).toHaveTextContent('HTTP 500')
    fireEvent.click(within(mainRow).getByRole('button', { name: '测试连通性' }))
    expect(
      await within(mainRow).findByText('测试连通性失败：provider test timed out'),
    ).toBeInTheDocument()

    // 启停。
    fireEvent.click(within(mainRow).getByRole('button', { name: '停用' }))
    await waitFor(() => expect(updateAiProvider).toHaveBeenCalledTimes(4))
    expect(updateAiProvider.mock.calls[3][1].enabled).toBe(false)
    await waitFor(() => expect(listAiProviders).toHaveBeenCalledTimes(6))
    expect(await within(region).findByText('Provider 已停用。')).toBeInTheDocument()
    expect(
      within(within(region).getByRole('article', { name: 'Main 2' })).getByText('已停用'),
    ).toBeInTheDocument()

    // 删除失败回显并保留，随后成功删除。
    deleteAiProvider.mockRejectedValueOnce(
      Object.assign(new Error('AI provider is still referenced by a model route'), {
        code: 'conflict',
        detail: 'provider_in_use',
        retryable: true,
      }),
    )
    fireEvent.click(
      within(within(region).getByRole('article', { name: 'Main 2' })).getByRole('button', {
        name: '删除',
      }),
    )
    expect(
      await within(region).findByText(
        '删除 Provider 失败：AI provider is still referenced by a model route',
      ),
    ).toBeInTheDocument()
    expect(within(region).getByRole('article', { name: 'Main 2' })).toBeInTheDocument()
    fireEvent.click(
      within(within(region).getByRole('article', { name: 'Main 2' })).getByRole('button', {
        name: '删除',
      }),
    )
    await waitFor(() => expect(deleteAiProvider).toHaveBeenLastCalledWith('prov-1'))
    await waitFor(() => expect(listAiProviders).toHaveBeenCalledTimes(7))
    expect(await within(region).findByText('Provider 已删除。')).toBeInTheDocument()
    expect(within(region).queryByRole('article', { name: 'Main 2' })).toBeNull()
  })

  it('Provider 保存失败保留草稿并原样回显错误', async () => {
    const updateAiProvider = vi.fn().mockRejectedValueOnce(
      Object.assign(new Error('apiKey must not be empty'), {
        code: 'validation',
        detail: 'validation',
        retryable: false,
      }),
    )
    const listAiProviders = vi.fn().mockResolvedValue([providerView()])
    renderGateway({ listAiProviders, updateAiProvider })
    await openTab('上游与模型路由')
    const region = await screen.findByRole('region', { name: '上游 Provider' })
    await within(region).findByText('Main')
    fireEvent.click(
      within(within(region).getByRole('article', { name: 'Main' })).getByRole('button', {
        name: '编辑',
      }),
    )
    const form = within(region).getByRole('form', { name: '编辑 Provider' })
    fireEvent.change(within(form).getByLabelText('Provider 名称'), {
      target: { value: '保留草稿' },
    })
    fireEvent.click(within(form).getByRole('button', { name: '保存 Provider' }))
    expect(
      await within(region).findByText('保存 Provider 失败：apiKey must not be empty'),
    ).toBeInTheDocument()
    expect(within(region).getByRole('form', { name: '编辑 Provider' })).toBeInTheDocument()
    expect(within(form).getByLabelText('Provider 名称')).toHaveValue('保留草稿')
    expect(listAiProviders).toHaveBeenCalledTimes(1)
  })

  it('模型路由：主备链编辑/排序/校验、启停删除、别名冲突错误回显', async () => {
    const providers = [
      providerView({ id: 'prov-1', name: 'Main' }),
      providerView({
        id: 'prov-2',
        name: 'Backup',
        baseUrl: 'https://backup.example.test/v1',
        models: ['gpt-4o'],
      }),
    ]
    let routes: ModelRouteView[] = [routeView()]
    const listAiModelRoutes = vi.fn(async () => routes)
    const createAiModelRoute = vi.fn(async (input: ModelRouteInput) => {
      const created = routeView({
        id: 'route-new',
        alias: input.alias,
        enabled: input.enabled ?? true,
        targets: input.targets,
      })
      routes = [...routes, created]
      return created
    })
    const updateAiModelRoute = vi.fn(async (routeId: string, input: ModelRouteInput) => {
      const existing = routes.find((item) => item.id === routeId)
      if (!existing) throw new Error('route not found')
      const updated: ModelRouteView = {
        ...existing,
        alias: input.alias,
        enabled: input.enabled ?? existing.enabled,
        targets: input.targets,
      }
      routes = routes.map((item) => (item.id === routeId ? updated : item))
      return updated
    })
    const deleteAiModelRoute = vi.fn(async (routeId: string) => {
      routes = routes.filter((item) => item.id !== routeId)
    })
    renderGateway({
      listAiProviders: vi.fn().mockResolvedValue(providers),
      listAiModelRoutes,
      createAiModelRoute,
      updateAiModelRoute,
      deleteAiModelRoute,
    })

    await openTab('上游与模型路由')
    const region = await screen.findByRole('region', { name: '模型别名与主备路由' })
    expect(await within(region).findByText('fast')).toBeInTheDocument()
    let row = within(region).getByRole('article', { name: 'fast' })
    expect(within(row).getByText('已启用')).toBeInTheDocument()
    expect(row).toHaveTextContent(
      '目标链：主：Main / gpt-4o-mini → 备：Backup / gpt-4o',
    )

    fireEvent.click(within(region).getByRole('button', { name: '新建模型路由' }))
    let form = within(region).getByRole('form', { name: '新建模型路由' })
    fireEvent.click(within(form).getByRole('button', { name: '保存模型路由' }))
    expect(
      await within(form).findByText(
        '逻辑模型别名需以小写字母开头，仅含小写字母、数字、点、下划线和连字符，最长 64 个字符。',
      ),
    ).toBeInTheDocument()
    expect(within(form).getByText('请选择 Provider。')).toBeInTheDocument()
    expect(within(form).getByText('请填写模型 ID。')).toBeInTheDocument()
    expect(createAiModelRoute).not.toHaveBeenCalled()

    fireEvent.change(within(form).getByLabelText('逻辑模型别名'), {
      target: { value: 'smart' },
    })
    fireEvent.change(within(form).getByLabelText('Provider'), { target: { value: 'prov-1' } })
    fireEvent.change(within(form).getByLabelText('模型 ID'), { target: { value: 'gpt-4o' } })
    fireEvent.click(within(form).getByRole('button', { name: '添加备用目标' }))
    const secondTarget = within(form).getByRole('group', { name: '目标 2' })
    fireEvent.change(within(secondTarget).getByLabelText('Provider'), {
      target: { value: 'prov-2' },
    })
    fireEvent.change(within(secondTarget).getByLabelText('模型 ID'), {
      target: { value: 'gpt-4o-mini' },
    })
    // 上移备用目标 -> Backup 成为主目标。
    fireEvent.click(within(secondTarget).getByRole('button', { name: '上移' }))
    fireEvent.click(within(form).getByRole('button', { name: '保存模型路由' }))

    await waitFor(() => expect(createAiModelRoute).toHaveBeenCalledTimes(1))
    expect(createAiModelRoute).toHaveBeenCalledWith({
      alias: 'smart',
      enabled: true,
      targets: [
        { providerId: 'prov-2', model: 'gpt-4o-mini' },
        { providerId: 'prov-1', model: 'gpt-4o' },
      ],
    })
    await waitFor(() => expect(listAiModelRoutes).toHaveBeenCalledTimes(2))
    expect(await within(region).findByText('模型路由已保存。')).toBeInTheDocument()
    row = within(region).getByRole('article', { name: 'smart' })
    expect(row).toHaveTextContent('目标链：主：Backup / gpt-4o-mini → 备：Main / gpt-4o')

    // 编辑：重复目标被本地校验拦截。
    fireEvent.click(within(row).getByRole('button', { name: '编辑' }))
    form = within(region).getByRole('form', { name: '编辑模型路由' })
    expect(within(form).getByLabelText('逻辑模型别名')).toHaveValue('smart')
    const editTargets = within(form).getAllByRole('group', { name: /目标 \d/ })
    expect(editTargets).toHaveLength(2)
    fireEvent.change(within(editTargets[1]).getByLabelText('Provider'), {
      target: { value: 'prov-2' },
    })
    fireEvent.change(within(editTargets[1]).getByLabelText('模型 ID'), {
      target: { value: 'gpt-4o-mini' },
    })
    fireEvent.click(within(form).getByRole('button', { name: '保存模型路由' }))
    expect(
      await within(form).findByText('主备目标链中不能出现重复的 Provider 与模型组合。'),
    ).toBeInTheDocument()
    expect(updateAiModelRoute).not.toHaveBeenCalled()
    fireEvent.change(within(editTargets[1]).getByLabelText('Provider'), {
      target: { value: 'prov-1' },
    })
    fireEvent.change(within(editTargets[1]).getByLabelText('模型 ID'), {
      target: { value: 'gpt-4o' },
    })
    fireEvent.click(within(form).getByRole('button', { name: '保存模型路由' }))

    await waitFor(() => expect(updateAiModelRoute).toHaveBeenCalledTimes(1))
    expect(updateAiModelRoute).toHaveBeenLastCalledWith('route-new', {
      alias: 'smart',
      enabled: true,
      targets: [
        { providerId: 'prov-2', model: 'gpt-4o-mini' },
        { providerId: 'prov-1', model: 'gpt-4o' },
      ],
    })
    await waitFor(() => expect(listAiModelRoutes).toHaveBeenCalledTimes(3))

    // 启停与删除。
    row = within(region).getByRole('article', { name: 'smart' })
    fireEvent.click(within(row).getByRole('button', { name: '停用' }))
    await waitFor(() => expect(updateAiModelRoute).toHaveBeenCalledTimes(2))
    expect(updateAiModelRoute.mock.calls[1][1]).toEqual({
      alias: 'smart',
      enabled: false,
      targets: [
        { providerId: 'prov-2', model: 'gpt-4o-mini' },
        { providerId: 'prov-1', model: 'gpt-4o' },
      ],
    })
    await waitFor(() => expect(listAiModelRoutes).toHaveBeenCalledTimes(4))
    expect(await within(region).findByText('模型路由已停用。')).toBeInTheDocument()
    row = within(region).getByRole('article', { name: 'smart' })
    expect(within(row).getByText('已停用')).toBeInTheDocument()
    fireEvent.click(within(row).getByRole('button', { name: '删除' }))
    await waitFor(() => expect(deleteAiModelRoute).toHaveBeenCalledWith('route-new'))
    await waitFor(() => expect(listAiModelRoutes).toHaveBeenCalledTimes(5))
    expect(await within(region).findByText('模型路由已删除。')).toBeInTheDocument()
    expect(within(region).queryByRole('article', { name: 'smart' })).toBeNull()

    // 别名冲突错误原样回显，表单草稿保留。
    createAiModelRoute.mockRejectedValueOnce(
      Object.assign(new Error('model alias `fast` already exists'), {
        code: 'conflict',
        detail: 'alias_exists',
        retryable: true,
      }),
    )
    fireEvent.click(within(region).getByRole('button', { name: '新建模型路由' }))
    form = within(region).getByRole('form', { name: '新建模型路由' })
    fireEvent.change(within(form).getByLabelText('逻辑模型别名'), { target: { value: 'fast' } })
    fireEvent.change(within(form).getByLabelText('Provider'), { target: { value: 'prov-1' } })
    fireEvent.change(within(form).getByLabelText('模型 ID'), { target: { value: 'gpt-4o' } })
    fireEvent.click(within(form).getByRole('button', { name: '保存模型路由' }))
    expect(
      await within(region).findByText('保存模型路由失败：model alias `fast` already exists'),
    ).toBeInTheDocument()
    expect(within(region).getByRole('form', { name: '新建模型路由' })).toBeInTheDocument()
    expect(within(form).getByLabelText('逻辑模型别名')).toHaveValue('fast')
    expect(listAiModelRoutes).toHaveBeenCalledTimes(5)
  })
})

describe('AI 网关 · 脚本 AI 策略', () => {
  const navItems = [
    navItem('task', 't1', '订单同步'),
    navItem('service', 's1', '后台服务', { summaryKind: 'running', activeCount: 1 }),
  ]
  const routes = [
    routeView({ id: 'route-fast', alias: 'fast', targets: [{ providerId: 'p', model: 'm' }] }),
    routeView({ id: 'route-smart', alias: 'smart', targets: [{ providerId: 'p', model: 'm' }] }),
  ]

  it('按登记项读取/保存策略：校验并发/额度、默认模型、删除与错误回显', async () => {
    let policies: Record<string, ScriptAiPolicy | null> = { t1: policyView(), s1: null }
    const getScriptAiPolicy = vi.fn(async (registrationId: string) => policies[registrationId] ?? null)
    const saveScriptAiPolicy = vi.fn(async (policy: ScriptAiPolicy) => {
      const saved = { ...policy, updatedAt: SAMPLE_TIME }
      policies = { ...policies, [policy.registrationId]: saved }
      return saved
    })
    const deleteScriptAiPolicy = vi.fn(async (registrationId: string) => {
      policies = { ...policies, [registrationId]: null }
    })
    renderGateway(
      {
        listAiModelRoutes: vi.fn().mockResolvedValue(routes),
        getScriptAiPolicy,
        saveScriptAiPolicy,
        deleteScriptAiPolicy,
      },
      { navItems },
    )

    await openTab('脚本 AI 策略')
    const region = await screen.findByRole('region', { name: '脚本 AI 策略' })
    const selector = await within(region).findByLabelText('登记项')
    expect(selector).toHaveValue('t1')
    await waitFor(() => expect(getScriptAiPolicy).toHaveBeenCalledWith('t1'))
    const form = await within(region).findByRole('form', { name: '脚本 AI 策略' })
    expect(within(form).getByLabelText('允许访问本地 AI 网关')).toBeChecked()
    expect(within(form).getByLabelText(/^fast/)).toBeChecked()
    expect(within(form).getByLabelText(/^smart/)).toBeChecked()
    expect(within(form).getByLabelText('默认逻辑模型')).toHaveValue('fast')
    expect(within(form).getByLabelText('最大并发流数')).toHaveValue(4)
    expect(within(form).getByLabelText('每分钟最大请求数')).toHaveValue(60)
    expect(within(form).getByLabelText('每日最大请求数')).toHaveValue(100)
    expect(within(form).getByLabelText('每日总 Token 预算上限')).toHaveValue(50000)
    expect(within(form).getByLabelText('单次请求最大输出 Token')).toHaveValue(2048)
    expect(within(region).getByText(/最近更新：/)).toBeInTheDocument()

    // 本地校验：数字边界、默认模型必须在允许列表、启用时至少一个允许模型。
    fireEvent.change(within(form).getByLabelText('最大并发流数'), { target: { value: '65' } })
    fireEvent.click(within(form).getByRole('button', { name: '保存策略' }))
    expect(
      await within(form).findByText('最大并发流数必须为 1–64 之间的整数。'),
    ).toBeInTheDocument()
    expect(saveScriptAiPolicy).not.toHaveBeenCalled()
    fireEvent.change(within(form).getByLabelText('最大并发流数'), { target: { value: '8' } })

    fireEvent.click(within(form).getByLabelText(/^fast/))
    expect(within(form).getByLabelText('默认逻辑模型')).toHaveValue('')
    fireEvent.click(within(form).getByLabelText(/^smart/))
    fireEvent.click(within(form).getByRole('button', { name: '保存策略' }))
    expect(
      await within(form).findByText('启用策略时至少需要允许一个逻辑模型。'),
    ).toBeInTheDocument()
    expect(saveScriptAiPolicy).not.toHaveBeenCalled()

    fireEvent.click(within(form).getByLabelText(/^fast/))
    fireEvent.change(within(form).getByLabelText('默认逻辑模型'), { target: { value: 'fast' } })
    fireEvent.change(within(form).getByLabelText('每分钟最大请求数'), { target: { value: '120' } })
    fireEvent.change(within(form).getByLabelText('每日最大请求数'), { target: { value: '500' } })
    fireEvent.change(within(form).getByLabelText('每日总 Token 预算上限'), {
      target: { value: '100000' },
    })
    fireEvent.change(within(form).getByLabelText('单次请求最大输出 Token'), {
      target: { value: '4096' },
    })
    fireEvent.click(within(form).getByRole('button', { name: '保存策略' }))

    await waitFor(() => expect(saveScriptAiPolicy).toHaveBeenCalledTimes(1))
    expect(saveScriptAiPolicy).toHaveBeenCalledWith({
      registrationId: 't1',
      enabled: true,
      defaultModel: 'fast',
      allowedModels: ['fast'],
      maxConcurrentStreams: 8,
      rpmLimit: 120,
      dailyRequestLimit: 500,
      dailyTokenLimit: 100000,
      maxTokensPerRequest: 4096,
    })
    await waitFor(() => expect(getScriptAiPolicy).toHaveBeenCalledTimes(2))
    expect(await within(region).findByText('脚本 AI 策略已保存。')).toBeInTheDocument()

    // 切换登记项读取空策略并创建。
    fireEvent.change(selector, { target: { value: 's1' } })
    await waitFor(() => expect(getScriptAiPolicy).toHaveBeenCalledWith('s1'))
    expect(await within(region).findByText('该登记项尚未配置 AI 策略，保存后将创建。')).toBeInTheDocument()
    const s1Form = within(region).getByRole('form', { name: '脚本 AI 策略' })
    expect(within(s1Form).getByLabelText('允许访问本地 AI 网关')).not.toBeChecked()
    fireEvent.click(within(s1Form).getByLabelText(/^fast/))
    fireEvent.click(within(s1Form).getByRole('button', { name: '保存策略' }))
    await waitFor(() => expect(saveScriptAiPolicy).toHaveBeenCalledTimes(2))
    expect(saveScriptAiPolicy).toHaveBeenLastCalledWith({
      registrationId: 's1',
      enabled: false,
      defaultModel: null,
      allowedModels: ['fast'],
      maxConcurrentStreams: 4,
      rpmLimit: 0,
      dailyRequestLimit: 0,
      dailyTokenLimit: 0,
      maxTokensPerRequest: 4096,
    })
    await waitFor(() => expect(getScriptAiPolicy).toHaveBeenCalledTimes(4))

    // 删除策略。
    fireEvent.change(selector, { target: { value: 't1' } })
    await waitFor(() => expect(getScriptAiPolicy).toHaveBeenCalledWith('t1'))
    await waitFor(() => expect(getScriptAiPolicy).toHaveBeenCalledTimes(5))
    fireEvent.click(within(region).getByRole('button', { name: '删除策略' }))
    await waitFor(() => expect(deleteScriptAiPolicy).toHaveBeenCalledWith('t1'))
    await waitFor(() => expect(getScriptAiPolicy).toHaveBeenCalledTimes(6))
    expect(await within(region).findByText('脚本 AI 策略已删除。')).toBeInTheDocument()

    // 保存失败原样回显并保留草稿。
    saveScriptAiPolicy.mockRejectedValueOnce(
      Object.assign(new Error('registration `t1` not found'), {
        code: 'not_found',
        detail: 'not_found',
        retryable: false,
      }),
    )
    const failedForm = within(region).getByRole('form', { name: '脚本 AI 策略' })
    fireEvent.click(within(failedForm).getByLabelText(/^smart/))
    fireEvent.click(within(failedForm).getByRole('button', { name: '保存策略' }))
    expect(
      await within(region).findByText('保存脚本 AI 策略失败：registration `t1` not found'),
    ).toBeInTheDocument()
    expect(within(failedForm).getByLabelText(/^smart/)).toBeChecked()
  })
})

describe('AI 网关 · 外部调用方与授权矩阵', () => {
  it('外部调用方：一次性 Token、编辑、启停、轮换、吊销、删除与错误回显', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    let callers: ExternalCallerView[] = [callerView()]
    const listExternalCallers = vi.fn(async () => callers)
    const createExternalCaller = vi.fn(
      async (input: ExternalCallerInput): Promise<CreatedExternalCaller> => {
        const created = callerView({
          id: 'caller-new',
          name: input.name,
          enabled: input.enabled ?? true,
          controlRpmLimit: input.controlRpmLimit ?? 60,
          tokenPrefix: 'pmx_newtoken1',
          hasToken: true,
          defaultModel: input.defaultModel ?? null,
          allowedModels: input.allowedModels ?? [],
          maxConcurrentStreams: input.maxConcurrentStreams ?? 4,
          rpmLimit: input.rpmLimit ?? 0,
          dailyRequestLimit: input.dailyRequestLimit ?? 0,
          dailyTokenLimit: input.dailyTokenLimit ?? 0,
          maxTokensPerRequest: input.maxTokensPerRequest ?? 4096,
        })
        callers = [...callers, created]
        return { caller: created, token: 'pmx_one_time_secret_123' }
      },
    )
    const updateExternalCaller = vi.fn(
      async (callerId: string, input: ExternalCallerInput): Promise<ExternalCallerView> => {
        const existing = callers.find((item) => item.id === callerId)
        if (!existing) throw new Error('caller not found')
        const updated: ExternalCallerView = {
          ...existing,
          name: input.name,
          enabled: input.enabled ?? existing.enabled,
          controlRpmLimit: input.controlRpmLimit ?? existing.controlRpmLimit,
          defaultModel: input.defaultModel ?? null,
          allowedModels: input.allowedModels ?? [],
          maxConcurrentStreams: input.maxConcurrentStreams ?? existing.maxConcurrentStreams,
          rpmLimit: input.rpmLimit ?? existing.rpmLimit,
          dailyRequestLimit: input.dailyRequestLimit ?? existing.dailyRequestLimit,
          dailyTokenLimit: input.dailyTokenLimit ?? existing.dailyTokenLimit,
          maxTokensPerRequest: input.maxTokensPerRequest ?? existing.maxTokensPerRequest,
        }
        callers = callers.map((item) => (item.id === callerId ? updated : item))
        return updated
      },
    )
    const setExternalCallerEnabled = vi.fn(async (callerId: string, enabled: boolean) => {
      const existing = callers.find((item) => item.id === callerId)
      if (!existing) throw new Error('caller not found')
      const updated = { ...existing, enabled }
      callers = callers.map((item) => (item.id === callerId ? updated : item))
      return updated
    })
    const rotateExternalCallerToken = vi.fn(
      async (callerId: string): Promise<CreatedExternalCaller> => {
        const existing = callers.find((item) => item.id === callerId)
        if (!existing) throw new Error('caller not found')
        const updated = { ...existing, tokenPrefix: 'pmx_rotated11', hasToken: true }
        callers = callers.map((item) => (item.id === callerId ? updated : item))
        return { caller: updated, token: 'pmx_rotated_secret_456' }
      },
    )
    const revokeExternalCallerToken = vi.fn(async (callerId: string) => {
      const existing = callers.find((item) => item.id === callerId)
      if (!existing) throw new Error('caller not found')
      const updated = { ...existing, tokenPrefix: '', hasToken: false }
      callers = callers.map((item) => (item.id === callerId ? updated : item))
      return updated
    })
    const deleteExternalCaller = vi.fn(async (callerId: string) => {
      callers = callers.filter((item) => item.id !== callerId)
    })
    renderGateway(
      {
        listAiModelRoutes: vi.fn().mockResolvedValue([
          routeView({ id: 'route-fast', alias: 'fast' }),
          routeView({ id: 'route-smart', alias: 'smart' }),
        ]),
        listExternalCallers,
        createExternalCaller,
        updateExternalCaller,
        setExternalCallerEnabled,
        rotateExternalCallerToken,
        revokeExternalCallerToken,
        deleteExternalCaller,
      },
      { navItems: [navItem('task', 't1', '订单同步')] },
    )

    await openTab('接入凭证与权限')
    const region = await screen.findByRole('region', { name: '外部调用方' })
    expect(await within(region).findByText('QQ Bot')).toBeInTheDocument()
    let row = within(region).getByRole('article', { name: 'QQ Bot' })
    expect(within(row).getByText('已启用')).toBeInTheDocument()
    expect(row).toHaveTextContent('Token 前缀：pmx_abcdefgh')
    expect(row).toHaveTextContent('控制面限流：每分钟 60 次')
    expect(row).toHaveTextContent('最后活跃：从未')
    expect(row).toHaveTextContent('配额：模型 fast')
    expect(row).toHaveTextContent('并发 4')
    expect(row).toHaveTextContent('RPM 60')
    expect(row).toHaveTextContent('每日请求 100')
    expect(row).toHaveTextContent('每日 Token 50000')
    expect(row).toHaveTextContent('单次输出 2048')

    // 新建调用方：校验与提交，随后展示一次性 Token。
    fireEvent.click(within(region).getByRole('button', { name: '新建调用方' }))
    let form = within(region).getByRole('form', { name: '新建外部调用方' })
    fireEvent.click(within(form).getByRole('button', { name: '保存调用方' }))
    expect(await within(form).findByText('调用方名称需为 1–100 个字符。')).toBeInTheDocument()
    expect(createExternalCaller).not.toHaveBeenCalled()
    fireEvent.change(within(form).getByLabelText('调用方名称'), { target: { value: '新机器人' } })
    fireEvent.change(within(form).getByLabelText('控制面 RPM 限流'), { target: { value: '120' } })
    fireEvent.click(within(form).getByLabelText(/^fast/))
    fireEvent.change(within(form).getByLabelText('默认逻辑模型'), { target: { value: 'fast' } })
    fireEvent.change(within(form).getByLabelText('最大并发流数'), { target: { value: '2' } })
    fireEvent.change(within(form).getByLabelText('每分钟最大请求数'), { target: { value: '30' } })
    fireEvent.change(within(form).getByLabelText('每日最大请求数'), { target: { value: '200' } })
    fireEvent.change(within(form).getByLabelText('每日总 Token 预算上限'), {
      target: { value: '80000' },
    })
    fireEvent.change(within(form).getByLabelText('单次请求最大输出 Token'), {
      target: { value: '1024' },
    })
    fireEvent.click(within(form).getByRole('button', { name: '保存调用方' }))

    await waitFor(() => expect(createExternalCaller).toHaveBeenCalledTimes(1))
    expect(createExternalCaller).toHaveBeenCalledWith({
      name: '新机器人',
      enabled: true,
      controlRpmLimit: 120,
      defaultModel: 'fast',
      allowedModels: ['fast'],
      maxConcurrentStreams: 2,
      rpmLimit: 30,
      dailyRequestLimit: 200,
      dailyTokenLimit: 80000,
      maxTokensPerRequest: 1024,
    })
    await waitFor(() => expect(listExternalCallers).toHaveBeenCalledTimes(2))
    const dialog = await screen.findByRole('dialog', { name: '一次性 Bearer Token' })
    expect(dialog).toHaveTextContent('请立即复制并妥善保存以下 Token；关闭后将无法再次查看')
    expect(dialog).toHaveTextContent('pmx_one_time_secret_123')
    fireEvent.click(within(dialog).getByRole('button', { name: '复制 Token' }))
    await waitFor(() => expect(writeText).toHaveBeenCalledWith('pmx_one_time_secret_123'))
    fireEvent.click(within(dialog).getByRole('button', { name: '我已保存，关闭' }))
    expect(screen.queryByRole('dialog', { name: '一次性 Bearer Token' })).toBeNull()
    expect(document.body.innerHTML).not.toContain('pmx_one_time_secret_123')
    expect(await within(region).findByText('调用方已保存。')).toBeInTheDocument()
    expect(within(region).getByRole('article', { name: '新机器人' })).toBeInTheDocument()

    // 轮换 Token：展示新的一次性 Token，关闭后消失。
    row = within(region).getByRole('article', { name: 'QQ Bot' })
    fireEvent.click(within(row).getByRole('button', { name: '轮换 Token' }))
    await waitFor(() => expect(rotateExternalCallerToken).toHaveBeenCalledWith('caller-1'))
    const rotateDialog = await screen.findByRole('dialog', { name: '一次性 Bearer Token' })
    expect(rotateDialog).toHaveTextContent('pmx_rotated_secret_456')
    fireEvent.click(within(rotateDialog).getByRole('button', { name: '我已保存，关闭' }))
    expect(document.body.innerHTML).not.toContain('pmx_rotated_secret_456')
    expect(await within(region).findByText('调用方 Token 已轮换，请保存新 Token。')).toBeInTheDocument()

    // 吊销 Token。
    row = within(region).getByRole('article', { name: 'QQ Bot' })
    fireEvent.click(within(row).getByRole('button', { name: '吊销 Token' }))
    await waitFor(() => expect(revokeExternalCallerToken).toHaveBeenCalledWith('caller-1'))
    expect(await within(region).findByText('调用方 Token 已吊销。')).toBeInTheDocument()
    row = within(region).getByRole('article', { name: 'QQ Bot' })
    expect(row).toHaveTextContent('未签发 Token')

    // 编辑调用方。
    fireEvent.click(within(row).getByRole('button', { name: '编辑' }))
    form = within(region).getByRole('form', { name: '编辑外部调用方' })
    expect(within(form).getByLabelText('调用方名称')).toHaveValue('QQ Bot')
    expect(within(form).getByLabelText(/^fast/)).toBeChecked()
    fireEvent.change(within(form).getByLabelText('调用方名称'), {
      target: { value: 'QQ Bot 改' },
    })
    fireEvent.click(within(form).getByRole('button', { name: '保存调用方' }))
    await waitFor(() => expect(updateExternalCaller).toHaveBeenCalledTimes(1))
    expect(updateExternalCaller).toHaveBeenLastCalledWith('caller-1', {
      name: 'QQ Bot 改',
      enabled: true,
      controlRpmLimit: 60,
      defaultModel: 'fast',
      allowedModels: ['fast'],
      maxConcurrentStreams: 4,
      rpmLimit: 60,
      dailyRequestLimit: 100,
      dailyTokenLimit: 50000,
      maxTokensPerRequest: 2048,
    })
    expect(await within(region).findByRole('article', { name: 'QQ Bot 改' })).toBeInTheDocument()

    // 启停失败原样回显且不伪造状态，随后成功切换。
    setExternalCallerEnabled.mockRejectedValueOnce(
      Object.assign(new Error('external caller `caller-1` not found'), {
        code: 'not_found',
        detail: 'not_found',
        retryable: false,
      }),
    )
    row = within(region).getByRole('article', { name: 'QQ Bot 改' })
    fireEvent.click(within(row).getByRole('button', { name: '停用' }))
    expect(
      await within(region).findByText(
        '停用调用方失败：external caller `caller-1` not found',
      ),
    ).toBeInTheDocument()
    expect(within(row).getByText('已启用')).toBeInTheDocument()
    fireEvent.click(within(row).getByRole('button', { name: '停用' }))
    await waitFor(() => expect(setExternalCallerEnabled).toHaveBeenLastCalledWith('caller-1', false))
    expect(await within(region).findByText('调用方已停用。')).toBeInTheDocument()
    row = within(region).getByRole('article', { name: 'QQ Bot 改' })
    expect(within(row).getByText('已停用')).toBeInTheDocument()
    fireEvent.click(within(row).getByRole('button', { name: '启用' }))
    await waitFor(() => expect(setExternalCallerEnabled).toHaveBeenLastCalledWith('caller-1', true))
    expect(await within(region).findByText('调用方已启用。')).toBeInTheDocument()

    // 删除调用方。
    const newRow = within(region).getByRole('article', { name: '新机器人' })
    fireEvent.click(within(newRow).getByRole('button', { name: '删除调用方' }))
    await waitFor(() => expect(deleteExternalCaller).toHaveBeenCalledWith('caller-new'))
    expect(await within(region).findByText('调用方已删除。')).toBeInTheDocument()
    expect(within(region).queryByRole('article', { name: '新机器人' })).toBeNull()
  })

  it('登记项授权矩阵：加载主体权限、勾选即保存、失败回滚与移除授权', async () => {
    let permissions: CallerScriptPermission[] = [
      {
        principalType: 'external_caller',
        principalId: 'caller-1',
        registrationId: 't1',
        read: true,
        trigger: false,
        stop: false,
        updatedAt: SAMPLE_TIME,
      },
    ]
    const listCallerScriptPermissions = vi.fn(
      async (principalType: string, principalId: string) =>
        principalType === 'external_caller' && principalId === 'caller-1' ? permissions : [],
    )
    const setCallerScriptPermission = vi.fn(
      async (input: CallerScriptPermissionInput): Promise<CallerScriptPermission> => {
        const saved: CallerScriptPermission = {
          principalType: input.principalType,
          principalId: input.principalId,
          registrationId: input.registrationId,
          read: input.read === true,
          trigger: input.trigger === true,
          stop: input.stop === true,
          updatedAt: SAMPLE_TIME,
        }
        permissions = [
          ...permissions.filter((item) => item.registrationId !== input.registrationId),
          saved,
        ]
        return saved
      },
    )
    const deleteCallerScriptPermission = vi.fn(async () => {
      permissions = []
    })
    renderGateway(
      {
        listExternalCallers: vi.fn().mockResolvedValue([callerView()]),
        listCallerScriptPermissions,
        setCallerScriptPermission,
        deleteCallerScriptPermission,
      },
      {
        navItems: [
          navItem('task', 't1', '订单同步'),
          navItem('service', 's1', '后台服务', { summaryKind: 'running', activeCount: 1 }),
          navItem('plugin', 'p1', '扩展插件'),
        ],
      },
    )

    await openTab('接入凭证与权限')
    const region = await screen.findByRole('region', { name: '登记项授权矩阵' })
    await waitFor(() =>
      expect(listCallerScriptPermissions).toHaveBeenCalledWith('external_caller', 'caller-1'),
    )
    expect(within(region).getByLabelText('授权调用方')).toHaveValue('caller-1')
    const readT1 = await within(region).findByRole('checkbox', { name: '订单同步 只读' })
    expect(readT1).toBeChecked()
    expect(within(region).getByRole('checkbox', { name: '订单同步 可触发' })).not.toBeChecked()
    expect(within(region).getByRole('checkbox', { name: '订单同步 可停止' })).not.toBeChecked()
    expect(within(region).getByRole('checkbox', { name: '后台服务 只读' })).not.toBeChecked()
    expect(within(region).getByRole('checkbox', { name: '后台服务 可触发' })).not.toBeChecked()
    expect(within(region).getByRole('checkbox', { name: '后台服务 可停止' })).not.toBeChecked()
    expect(within(region).getByRole('checkbox', { name: '扩展插件 只读' })).not.toBeChecked()

    // 勾选即保存。
    fireEvent.click(within(region).getByRole('checkbox', { name: '订单同步 可触发' }))
    await waitFor(() => expect(setCallerScriptPermission).toHaveBeenCalledTimes(1))
    expect(setCallerScriptPermission).toHaveBeenCalledWith({
      principalType: 'external_caller',
      principalId: 'caller-1',
      registrationId: 't1',
      read: true,
      trigger: true,
      stop: false,
    })
    await waitFor(() => expect(listCallerScriptPermissions).toHaveBeenCalledTimes(2))
    expect(await within(region).findByText('登记项授权已更新。')).toBeInTheDocument()
    expect(within(region).getByRole('checkbox', { name: '订单同步 可触发' })).toBeChecked()

    // 服务勾选可停止。
    fireEvent.click(within(region).getByRole('checkbox', { name: '后台服务 可停止' }))
    await waitFor(() => expect(setCallerScriptPermission).toHaveBeenCalledTimes(2))
    expect(setCallerScriptPermission).toHaveBeenLastCalledWith({
      principalType: 'external_caller',
      principalId: 'caller-1',
      registrationId: 's1',
      read: false,
      trigger: false,
      stop: true,
    })
    await waitFor(() => expect(listCallerScriptPermissions).toHaveBeenCalledTimes(3))

    // 保存失败原样回显并回滚勾选状态。
    setCallerScriptPermission.mockRejectedValueOnce(
      Object.assign(new Error('registration `t1` not found'), {
        code: 'not_found',
        detail: 'not_found',
        retryable: false,
      }),
    )
    fireEvent.click(within(region).getByRole('checkbox', { name: '订单同步 可停止' }))
    expect(
      await within(region).findByText('保存登记项授权失败：registration `t1` not found'),
    ).toBeInTheDocument()
    expect(within(region).getByRole('checkbox', { name: '订单同步 可停止' })).not.toBeChecked()
    expect(within(region).getByRole('checkbox', { name: '订单同步 可触发' })).toBeChecked()
    expect(listCallerScriptPermissions).toHaveBeenCalledTimes(3)

    // 移除授权。
    const t1Row = within(region).getByRole('row', { name: /订单同步/ })
    fireEvent.click(within(t1Row).getByRole('button', { name: '移除授权' }))
    await waitFor(() =>
      expect(deleteCallerScriptPermission).toHaveBeenCalledWith(
        'external_caller',
        'caller-1',
        't1',
      ),
    )
    await waitFor(() => expect(listCallerScriptPermissions).toHaveBeenCalledTimes(4))
    expect(await within(region).findByText('登记项授权已移除。')).toBeInTheDocument()
    expect(within(region).getByRole('checkbox', { name: '订单同步 只读' })).not.toBeChecked()
    expect(within(region).getByRole('checkbox', { name: '订单同步 可触发' })).not.toBeChecked()
    expect(
      within(within(region).getByRole('row', { name: /订单同步/ })).queryByRole('button', {
        name: '移除授权',
      }),
    ).toBeNull()
  })
})

describe('AI 网关 · 调用审计台账', () => {
  const navItems = [navItem('task', 't1', '订单同步')]

  function dataset(): GatewayAuditRecord[] {
    const records: GatewayAuditRecord[] = []
    for (let id = 62; id >= 1; id -= 1) {
      const failed = id % 5 === 0
      const isHttp = id % 3 === 0
      records.push(
        auditRecord({
          id,
          createdAt: `2026-12-26T01:${String(id % 60).padStart(2, '0')}:03.000Z`,
          principalType: id % 2 === 0 ? 'external_caller' : 'run_scoped_script',
          principalId: id % 2 === 0 ? 'caller-1' : 't1',
          entryType: isHttp ? 'http_api' : id % 4 === 0 ? 'mcp' : 'ai_proxy',
          action: isHttp ? 'task.trigger' : 'chat.completions',
          targetModel: isHttp ? null : 'fast',
          targetRegistrationId: isHttp ? 't1' : null,
          upstreamProvider: isHttp ? null : 'Main',
          upstreamModel: isHttp ? null : 'gpt-4o-mini',
          durationMs: id,
          inputTokens: isHttp ? null : id * 2,
          outputTokens: isHttp ? null : id,
          statusCode: failed ? (id % 10 === 0 ? 500 : 429) : 200,
          errorCode: failed ? (id % 10 === 0 ? 'upstream_error' : 'rate_limited') : null,
        }),
      )
    }
    return records
  }

  function queryAudit(query: GatewayAuditQuery = {}): GatewayAuditRecord[] {
    let records = dataset()
    if (query.principalId) {
      records = records.filter((record) => record.principalId === query.principalId)
    }
    if (query.entryType) {
      records = records.filter((record) => record.entryType === query.entryType)
    }
    if (query.onlyErrors) records = records.filter((record) => record.statusCode >= 400)
    if (query.beforeId !== null && query.beforeId !== undefined) {
      records = records.filter((record) => record.id < (query.beforeId as number))
    }
    return records.slice(0, query.limit ?? 50)
  }

  it('加载、查看状态码/耗时/Token、游标分页、筛选与错误重试', async () => {
    const getGatewayAudit = vi.fn(async (query: GatewayAuditQuery = {}) => queryAudit(query))
    renderGateway(
      {
        listExternalCallers: vi.fn().mockResolvedValue([callerView()]),
        getGatewayAudit,
      },
      { navItems },
    )

    await openTab('调用审计台账')
    const region = await screen.findByRole('region', { name: '调用审计台账' })
    expect(await within(region).findByRole('row', { name: '审计记录 #62' })).toBeInTheDocument()
    expect(getGatewayAudit).toHaveBeenNthCalledWith(1, { limit: 50 })
    expect(within(region).getByText('已显示 50 条审计记录')).toBeInTheDocument()
    const table = within(region).getByRole('table', { name: '网关审计记录' })
    expect(within(table).getAllByRole('row')).toHaveLength(51)

    const row62 = within(region).getByRole('row', { name: '审计记录 #62' })
    expect(within(row62).getByText('外部调用方')).toBeInTheDocument()
    expect(row62).toHaveTextContent('QQ Bot（caller-1）')
    expect(row62).toHaveTextContent('AI 转发')
    expect(row62).toHaveTextContent('chat.completions')
    expect(row62).toHaveTextContent('fast')
    expect(row62).toHaveTextContent('Main / gpt-4o-mini')
    expect(row62).toHaveTextContent('62 ms')
    expect(row62).toHaveTextContent('124 / 62')
    expect(within(row62).getByText('200')).toBeInTheDocument()

    // 加载更多失败保留记录并可重试。
    getGatewayAudit.mockRejectedValueOnce(new Error('数据库忙'))
    fireEvent.click(within(region).getByRole('button', { name: '加载更多' }))
    expect(
      await within(region).findByText('加载更多审计记录失败：数据库忙'),
    ).toBeInTheDocument()
    expect(within(region).getByText('已显示 50 条审计记录')).toBeInTheDocument()

    fireEvent.click(within(region).getByRole('button', { name: '加载更多' }))
    await waitFor(() =>
      expect(getGatewayAudit).toHaveBeenLastCalledWith({ limit: 50, beforeId: 13 }),
    )
    expect(await within(region).findByRole('row', { name: '审计记录 #1' })).toBeInTheDocument()
    expect(within(region).getByText('已显示 62 条审计记录')).toBeInTheDocument()
    expect(within(region).queryByRole('button', { name: '加载更多' })).toBeNull()

    // 异常记录展示状态码、错误码与失败元数据。
    const failedRow = within(region).getByRole('row', { name: '审计记录 #60' })
    expect(within(failedRow).getByText('HTTP API')).toBeInTheDocument()
    expect(failedRow).toHaveTextContent('订单同步')
    expect(within(failedRow).getByText('500')).toBeInTheDocument()
    expect(failedRow).toHaveTextContent('错误码：upstream_error')
    expect(failedRow).toHaveTextContent('— / —')

    // 筛选：调用方 / 入口类型 / 仅异常。
    fireEvent.change(within(region).getByLabelText('调用方'), {
      target: { value: 'caller-1' },
    })
    await waitFor(() =>
      expect(getGatewayAudit).toHaveBeenLastCalledWith({ limit: 50, principalId: 'caller-1' }),
    )
    await waitFor(() =>
      expect(within(region).queryByRole('row', { name: '审计记录 #61' })).toBeNull(),
    )
    expect(await within(region).findByRole('row', { name: '审计记录 #60' })).toBeInTheDocument()

    fireEvent.change(within(region).getByLabelText('入口类型'), { target: { value: 'mcp' } })
    await waitFor(() =>
      expect(getGatewayAudit).toHaveBeenLastCalledWith({
        limit: 50,
        principalId: 'caller-1',
        entryType: 'mcp',
      }),
    )
    await waitFor(() =>
      expect(within(region).queryByRole('row', { name: '审计记录 #60' })).toBeNull(),
    )

    fireEvent.click(within(region).getByLabelText('仅异常状态（状态码 ≥ 400）'))
    await waitFor(() =>
      expect(getGatewayAudit).toHaveBeenLastCalledWith({
        limit: 50,
        principalId: 'caller-1',
        entryType: 'mcp',
        onlyErrors: true,
      }),
    )
    await waitFor(() =>
      expect(within(region).queryByRole('row', { name: '审计记录 #4' })).toBeNull(),
    )
    const filteredRow = within(region).getByRole('row', { name: '审计记录 #20' })
    expect(within(filteredRow).getByText('500')).toBeInTheDocument()
    expect(filteredRow).toHaveTextContent('错误码：upstream_error')
    expect(filteredRow).toHaveTextContent('40 / 20')

    // 刷新失败保留列表并回显，重试后恢复。
    getGatewayAudit.mockRejectedValueOnce(new Error('数据库忙'))
    fireEvent.click(within(region).getByRole('button', { name: '刷新审计' }))
    expect(await within(region).findByText('读取审计记录失败：数据库忙')).toBeInTheDocument()
    expect(within(region).getByRole('row', { name: '审计记录 #20' })).toBeInTheDocument()
    fireEvent.click(within(region).getByRole('button', { name: '刷新审计' }))
    await waitFor(() =>
      expect(within(region).queryByText('读取审计记录失败：数据库忙')).toBeNull(),
    )
  })

  it('空审计记录显示空态；初始失败可重试', async () => {
    const getGatewayAudit = vi
      .fn()
      .mockRejectedValueOnce(new Error('数据库忙'))
      .mockResolvedValueOnce([])
    renderGateway({ getGatewayAudit }, { navItems })
    await openTab('调用审计台账')
    const region = await screen.findByRole('region', { name: '调用审计台账' })
    expect(await within(region).findByText('读取审计记录失败：数据库忙')).toBeInTheDocument()
    fireEvent.click(within(region).getByRole('button', { name: '重试' }))
    expect(await within(region).findByText('暂无网关审计记录。')).toBeInTheDocument()
    expect(within(region).getByText('已显示 0 条审计记录')).toBeInTheDocument()
  })
})
