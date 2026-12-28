import { describe, expect, it } from 'vitest'

import type {
  AiProviderView,
  CallerScriptPermission,
  ExternalCallerView,
  GatewayAuditRecord,
  ModelRouteView,
  ScriptAiPolicy,
} from '@/api/client'
import {
  AUDIT_PAGE_SIZE,
  auditEntryTypeLabel,
  auditPrincipalTypeLabel,
  auditStatusTone,
  auditTargetText,
  auditTokensText,
  auditUpstreamText,
  buildCallerPermissionInput,
  buildGatewayAuditQuery,
  buildScriptAiPolicy,
  circuitPrincipalsText,
  emptyAuditFilter,
  emptyExternalCallerDraft,
  emptyModelRouteDraft,
  emptyProviderDraft,
  emptyQuotaForm,
  emptyScriptPolicyForm,
  externalCallerToDraft,
  formatRouteTargets,
  gatewayBaseUrl,
  gatewayMcpUrl,
  gatewaySettingsToForm,
  gatewayStateLabel,
  gatewayToggleSettings,
  isValidModelAlias,
  mergePermissionRows,
  modelRouteToDraft,
  parseModelIds,
  permissionFlags,
  providerToDraft,
  providerToggleInput,
  quotaProgress,
  routeToggleInput,
  scriptPolicyToForm,
  validateExternalCallerDraft,
  validateGatewaySettingsForm,
  validateModelRouteDraft,
  validateProviderDraft,
  validateQuotaForm,
} from '@/components/pages/gatewayModel'

function provider(overrides: Partial<AiProviderView> = {}): AiProviderView {
  return {
    id: 'prov-1',
    name: 'Main',
    baseUrl: 'https://api.example.test/v1',
    timeoutSeconds: 60,
    enabled: true,
    models: ['gpt-4o', 'gpt-4o-mini'],
    hasApiKey: true,
    credentialsRedacted: true,
    createdAt: '2026-12-26T01:02:03.000Z',
    updatedAt: '2026-12-26T01:02:03.000Z',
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
    createdAt: '2026-12-26T01:02:03.000Z',
    updatedAt: '2026-12-26T01:02:03.000Z',
    ...overrides,
  }
}

function caller(overrides: Partial<ExternalCallerView> = {}): ExternalCallerView {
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
    createdAt: '2026-12-26T01:02:03.000Z',
    updatedAt: '2026-12-26T01:02:03.000Z',
    ...overrides,
  }
}

function policy(overrides: Partial<ScriptAiPolicy> = {}): ScriptAiPolicy {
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
    updatedAt: '2026-12-26T01:02:03.000Z',
    ...overrides,
  }
}

function auditRecord(overrides: Partial<GatewayAuditRecord> = {}): GatewayAuditRecord {
  return {
    id: 10,
    createdAt: '2026-12-26T01:02:03.000Z',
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

describe('网关模型 · 标签与地址', () => {
  it('入口类型、调用方类型、状态码色调与熔断主体展示', () => {
    expect(auditEntryTypeLabel('ai_proxy')).toBe('AI 转发')
    expect(auditEntryTypeLabel('http_api')).toBe('HTTP API')
    expect(auditEntryTypeLabel('mcp')).toBe('MCP')
    expect(auditEntryTypeLabel('plugin_bridge')).toBe('插件桥接')
    expect(auditEntryTypeLabel('future')).toBe('future')
    expect(auditPrincipalTypeLabel('run_scoped_script')).toBe('运行期脚本')
    expect(auditPrincipalTypeLabel('external_caller')).toBe('外部调用方')
    expect(auditPrincipalTypeLabel('plugin')).toBe('插件')
    expect(auditPrincipalTypeLabel('system')).toBe('系统')
    expect(auditStatusTone(200)).toBe('success')
    expect(auditStatusTone(204)).toBe('success')
    expect(auditStatusTone(400)).toBe('warning')
    expect(auditStatusTone(401)).toBe('error')
    expect(auditStatusTone(403)).toBe('error')
    expect(auditStatusTone(429)).toBe('warning')
    expect(auditStatusTone(503)).toBe('error')

    expect(gatewayStateLabel({ enabled: true })).toBe('监听中')
    expect(gatewayStateLabel({ enabled: false })).toBe('已停止')
    expect(gatewayStateLabel({})).toBe('已停止')
    expect(gatewayBaseUrl('127.0.0.1:17890')).toBe('http://127.0.0.1:17890/v1')
    expect(gatewayMcpUrl('127.0.0.1:17890')).toBe('http://127.0.0.1:17890/mcp')

    // 今日用量配额占用：≥80% 警告、100% 错误、无限制不渲染进度
    expect(quotaProgress(90, 100)).toEqual({ percent: 90, tone: 'warning', label: '90 / 100' })
    expect(quotaProgress(80, 100)).toEqual({ percent: 80, tone: 'warning', label: '80 / 100' })
    expect(quotaProgress(79, 100)).toEqual({ percent: 79, tone: 'neutral', label: '79 / 100' })
    expect(quotaProgress(50, 50)).toEqual({ percent: 100, tone: 'error', label: '50 / 50' })
    expect(quotaProgress(120, 100)).toEqual({ percent: 100, tone: 'error', label: '120 / 100' })
    expect(quotaProgress(3800, null)).toEqual({
      percent: null,
      tone: 'neutral',
      label: '3800 · 无限制',
    })

    expect(
      formatRouteTargets(
        [
          { providerId: 'prov-1', model: 'gpt-4o' },
          { providerId: 'prov-2', model: 'gpt-4o-mini' },
          { providerId: 'gone', model: 'x' },
        ],
        [provider(), provider({ id: 'prov-2', name: 'Backup' })],
      ),
    ).toBe('主：Main / gpt-4o → 备：Backup / gpt-4o-mini → 备：未知 Provider（gone） / x')
    expect(formatRouteTargets([], [])).toBe('无目标')

    expect(
      circuitPrincipalsText(
        ['caller:caller-1', 'registration:t1', 'raw:x'],
        [caller()],
        [{ id: 't1', name: '订单同步', kind: 'task' }],
      ),
    ).toBe('QQ Bot（caller:caller-1）、订单同步（registration:t1）、raw:x')
  })

  it('审计记录派生文本：目标、上游与 Token', () => {
    expect(auditTargetText(auditRecord())).toBe('fast')
    expect(auditTargetText(auditRecord({ targetModel: null, targetRegistrationId: 't1' }))).toBe(
      '登记项 t1',
    )
    expect(auditTargetText(auditRecord({ targetModel: null, targetRegistrationId: null }))).toBe(
      '—',
    )
    expect(auditUpstreamText(auditRecord())).toBe('Main / gpt-4o-mini')
    expect(
      auditUpstreamText(auditRecord({ upstreamProvider: null, upstreamModel: 'm' })),
    ).toBe('m')
    expect(
      auditUpstreamText(auditRecord({ upstreamProvider: null, upstreamModel: null })),
    ).toBe('—')
    expect(auditTokensText(auditRecord())).toBe('120 / 45')
    expect(
      auditTokensText(auditRecord({ inputTokens: null, outputTokens: 45 })),
    ).toBe('— / 45')
    expect(
      auditTokensText(auditRecord({ inputTokens: null, outputTokens: null })),
    ).toBe('— / —')
  })
})

describe('网关模型 · 网关设置', () => {
  it('表单默认值、端口边界校验与回环地址锁定', () => {
    expect(gatewaySettingsToForm(null)).toEqual({ port: '17890', autoStart: false })
    expect(
      gatewaySettingsToForm({
        enabled: true,
        autoStart: true,
        port: 18080,
        listenHost: '127.0.0.1',
      }),
    ).toEqual({ port: '18080', autoStart: true })

    for (const bad of ['1023', '65536', 'abc', '1.5', '']) {
      const result = validateGatewaySettingsForm({ port: bad, autoStart: false }, true)
      expect(result).toEqual({
        ok: false,
        errors: { port: '本地端口必须为 1024–65535 之间的整数。' },
      })
    }
    expect(
      validateGatewaySettingsForm({ port: '18080', autoStart: true }, true),
    ).toEqual({
      ok: true,
      settings: {
        enabled: true,
        autoStart: true,
        port: 18080,
        listenHost: '127.0.0.1',
      },
    })
    expect(
      gatewayToggleSettings(
        { enabled: false, autoStart: true, port: 18080, listenHost: '127.0.0.1' },
        true,
      ),
    ).toEqual({ enabled: true, autoStart: true, port: 18080, listenHost: '127.0.0.1' })
    expect(gatewayToggleSettings({}, true)).toEqual({
      enabled: true,
      autoStart: false,
      port: 17890,
      listenHost: '127.0.0.1',
    })
  })
})

describe('网关模型 · Provider 表单', () => {
  it('草稿回填不回填 API Key；解析模型列表去重', () => {
    expect(emptyProviderDraft()).toEqual({
      name: '',
      baseUrl: '',
      timeoutSeconds: '60',
      enabled: true,
      modelsText: '',
      apiKey: '',
      clearApiKey: false,
    })
    expect(providerToDraft(provider({ timeoutSeconds: 45, enabled: false }))).toEqual({
      name: 'Main',
      baseUrl: 'https://api.example.test/v1',
      timeoutSeconds: '45',
      enabled: false,
      modelsText: 'gpt-4o\ngpt-4o-mini',
      apiKey: '',
      clearApiKey: false,
    })
    expect(parseModelIds('gpt-4o, gpt-4o-mini\ngpt-4o ,， claude-3 ')).toEqual([
      'gpt-4o',
      'gpt-4o-mini',
      'claude-3',
    ])
  })

  it('校验名称、基础地址、超时、模型与 API Key 冲突', () => {
    const bad = validateProviderDraft({
      ...emptyProviderDraft(),
      name: ' ',
      baseUrl: 'https://user:pass@api.example.test/v1',
      timeoutSeconds: '0',
      modelsText: 'x'.repeat(201),
    })
    expect(bad).toEqual({
      ok: false,
      errors: {
        name: 'Provider 名称需为 1–100 个字符。',
        baseUrl: '基础地址（Base URL）必须是有效的 http(s) URL，且不能包含用户名或密码。',
        timeoutSeconds: '请求超时必须为 1–300 之间的整数秒。',
        models: '模型 ID 需为 1–200 个字符。',
      },
    })
    expect(
      validateProviderDraft({ ...emptyProviderDraft(), name: 'x', baseUrl: ' ' }),
    ).toMatchObject({ ok: false, errors: { baseUrl: '请填写基础地址（Base URL）。' } })
    expect(
      validateProviderDraft({
        ...emptyProviderDraft(),
        name: 'x',
        baseUrl: 'ftp://api.example.test/v1',
      }),
    ).toMatchObject({ ok: false, errors: { baseUrl: '基础地址（Base URL）必须是有效的 http(s) URL，且不能包含用户名或密码。' } })
    expect(
      validateProviderDraft({
        ...emptyProviderDraft(),
        name: 'x',
        baseUrl: 'https://api.example.test/v1',
        timeoutSeconds: '301',
      }),
    ).toMatchObject({ ok: false, errors: { timeoutSeconds: '请求超时必须为 1–300 之间的整数秒。' } })
  })

  it('新建/编辑载荷：API Key 留空保持、填写替换、显式清除，启停不发送密钥', () => {
    const valid = validateProviderDraft({
      name: ' Main ',
      baseUrl: ' https://api.example.test/v1/// ',
      timeoutSeconds: '45',
      enabled: true,
      modelsText: 'gpt-4o, gpt-4o-mini\ngpt-4o',
      apiKey: ' sk-secret ',
      clearApiKey: false,
    })
    expect(valid).toEqual({
      ok: true,
      input: {
        name: 'Main',
        baseUrl: 'https://api.example.test/v1',
        timeoutSeconds: 45,
        enabled: true,
        models: ['gpt-4o', 'gpt-4o-mini'],
        apiKey: 'sk-secret',
      },
    })

    const noKey = validateProviderDraft({
      ...emptyProviderDraft(),
      name: '本机 Ollama',
      baseUrl: 'http://127.0.0.1:11434/v1',
    })
    expect(noKey.ok).toBe(true)
    if (noKey.ok) {
      expect(noKey.input).not.toHaveProperty('apiKey')
      expect(noKey.input).not.toHaveProperty('clearApiKey')
    }

    const existing = provider()
    const baseDraft = providerToDraft(existing)
    const kept = validateProviderDraft({ ...baseDraft, name: 'Main 2' }, existing)
    expect(kept.ok).toBe(true)
    if (kept.ok) {
      expect(kept.input).not.toHaveProperty('apiKey')
      expect(kept.input).not.toHaveProperty('clearApiKey')
    }
    const replaced = validateProviderDraft({ ...baseDraft, apiKey: 'new-key' }, existing)
    expect(replaced.ok).toBe(true)
    if (replaced.ok) expect(replaced.input.apiKey).toBe('new-key')

    const cleared = validateProviderDraft({ ...baseDraft, clearApiKey: true }, existing)
    expect(cleared.ok).toBe(true)
    if (cleared.ok) {
      expect(cleared.input.clearApiKey).toBe(true)
      expect(cleared.input).not.toHaveProperty('apiKey')
    }
    expect(
      validateProviderDraft(
        { ...baseDraft, clearApiKey: true, apiKey: 'new-key' },
        existing,
      ),
    ).toMatchObject({
      ok: false,
      errors: { apiKey: '不能同时清除已保存的 API Key 并填写新 API Key。' },
    })

    expect(providerToggleInput(existing, false)).toEqual({
      name: 'Main',
      baseUrl: 'https://api.example.test/v1',
      timeoutSeconds: 60,
      enabled: false,
      models: ['gpt-4o', 'gpt-4o-mini'],
    })
    expect(providerToggleInput(existing, true)).not.toHaveProperty('apiKey')
  })
})

describe('网关模型 · 模型路由表单', () => {
  it('别名规则、目标链增删与主备回退校验', () => {
    expect(isValidModelAlias('fast')).toBe(true)
    expect(isValidModelAlias('qq-chat_1.0')).toBe(true)
    for (const bad of ['', 'Fast', '1fast', '-fast', 'a'.repeat(65), '中文']) {
      expect(isValidModelAlias(bad)).toBe(false)
    }
    expect(emptyModelRouteDraft()).toEqual({
      alias: '',
      enabled: true,
      targets: [{ providerId: '', model: '' }],
    })
    const draft = modelRouteToDraft(routeView())
    expect(draft).toEqual({
      alias: 'fast',
      enabled: true,
      targets: [
        { providerId: 'prov-1', model: 'gpt-4o-mini' },
        { providerId: 'prov-2', model: 'gpt-4o' },
      ],
    })

    const empty = validateModelRouteDraft(
      { alias: 'Bad Alias', enabled: true, targets: [{ providerId: '', model: '' }] },
      [provider()],
    )
    expect(empty).toEqual({
      ok: false,
      errors: {
        alias:
          '逻辑模型别名需以小写字母开头，仅含小写字母、数字、点、下划线和连字符，最长 64 个字符。',
        'targets.0.providerId': '请选择 Provider。',
        'targets.0.model': '请填写模型 ID。',
      },
    })
    expect(
      validateModelRouteDraft({ alias: 'fast', enabled: true, targets: [] }, [provider()]),
    ).toEqual({ ok: false, errors: { targets: '模型路由至少需要一个上游目标。' } })
    expect(
      validateModelRouteDraft(
        {
          alias: 'fast',
          enabled: true,
          targets: [{ providerId: 'gone', model: 'm'.repeat(201) }],
        },
        [provider()],
      ),
    ).toMatchObject({
      ok: false,
      errors: {
        'targets.0.providerId': 'Provider 不存在，请重新选择。',
        'targets.0.model': '模型 ID 不得超过 200 个字符。',
      },
    })
    expect(
      validateModelRouteDraft(
        {
          alias: 'fast',
          enabled: true,
          targets: [
            { providerId: 'prov-1', model: 'gpt-4o' },
            { providerId: 'prov-1', model: 'gpt-4o' },
          ],
        },
        [provider()],
      ),
    ).toMatchObject({
      ok: false,
      errors: {
        'targets.1.model': '主备目标链中不能出现重复的 Provider 与模型组合。',
      },
    })

    const valid = validateModelRouteDraft(
      {
        alias: ' fast ',
        enabled: false,
        targets: [
          { providerId: 'prov-1', model: ' gpt-4o ' },
          { providerId: 'prov-2', model: 'gpt-4o-mini' },
        ],
      },
      [provider(), provider({ id: 'prov-2', name: 'Backup' })],
    )
    expect(valid).toEqual({
      ok: true,
      input: {
        alias: 'fast',
        enabled: false,
        targets: [
          { providerId: 'prov-1', model: 'gpt-4o' },
          { providerId: 'prov-2', model: 'gpt-4o-mini' },
        ],
      },
    })
    expect(routeToggleInput(routeView(), false)).toEqual({
      alias: 'fast',
      enabled: false,
      targets: [
        { providerId: 'prov-1', model: 'gpt-4o-mini' },
        { providerId: 'prov-2', model: 'gpt-4o' },
      ],
    })
  })
})

describe('网关模型 · 配额与策略', () => {
  it('配额默认值与边界校验', () => {
    expect(emptyQuotaForm()).toEqual({
      allowedModels: [],
      defaultModel: '',
      maxConcurrentStreams: '4',
      rpmLimit: '0',
      dailyRequestLimit: '0',
      dailyTokenLimit: '0',
      maxTokensPerRequest: '4096',
    })
    expect(validateQuotaForm({ ...emptyQuotaForm(), maxConcurrentStreams: '64' }, {
      requireAllowedWhenEnabled: true,
      enabled: false,
    })).toEqual({
      ok: true,
      quota: {
        defaultModel: null,
        allowedModels: [],
        maxConcurrentStreams: 64,
        rpmLimit: 0,
        dailyRequestLimit: 0,
        dailyTokenLimit: 0,
        maxTokensPerRequest: 4096,
      },
    })
    const bad = validateQuotaForm(
      {
        allowedModels: ['Bad'],
        defaultModel: 'other',
        maxConcurrentStreams: '65',
        rpmLimit: '1000001',
        dailyRequestLimit: '-1',
        dailyTokenLimit: '1.5',
        maxTokensPerRequest: '0',
      },
      { requireAllowedWhenEnabled: true, enabled: true },
    )
    expect(bad).toEqual({
      ok: false,
      errors: {
        allowedModels: '允许的逻辑模型只能使用小写字母开头的别名（^[a-z][a-z0-9._-]{0,63}$）。',
        defaultModel: '默认逻辑模型必须在允许列表内。',
        maxConcurrentStreams: '最大并发流数必须为 1–64 之间的整数。',
        rpmLimit: '每分钟最大请求数必须为 0–1000000 之间的整数。',
        dailyRequestLimit: '每日最大请求数必须为不小于 0 的整数。',
        dailyTokenLimit: '每日 Token 预算上限必须为不小于 0 的整数。',
        maxTokensPerRequest: '单次请求最大输出 Token 必须为 1–1000000 之间的整数。',
      },
    })
    expect(
      validateQuotaForm(
        { ...emptyQuotaForm(), allowedModels: [] },
        { requireAllowedWhenEnabled: true, enabled: true },
      ),
    ).toMatchObject({
      ok: false,
      errors: { allowedModels: '启用策略时至少需要允许一个逻辑模型。' },
    })
    expect(
      validateQuotaForm(
        { ...emptyQuotaForm(), allowedModels: ['fast', 'fast'], defaultModel: 'fast' },
        { requireAllowedWhenEnabled: true, enabled: true },
      ),
    ).toEqual({
      ok: true,
      quota: {
        defaultModel: 'fast',
        allowedModels: ['fast'],
        maxConcurrentStreams: 4,
        rpmLimit: 0,
        dailyRequestLimit: 0,
        dailyTokenLimit: 0,
        maxTokensPerRequest: 4096,
      },
    })
  })

  it('脚本 AI 策略表单：回填、保存载荷与删除默认值', () => {
    expect(emptyScriptPolicyForm()).toEqual({
      enabled: false,
      quota: emptyQuotaForm(),
    })
    expect(scriptPolicyToForm(policy())).toEqual({
      enabled: true,
      quota: {
        allowedModels: ['fast', 'smart'],
        defaultModel: 'fast',
        maxConcurrentStreams: '4',
        rpmLimit: '60',
        dailyRequestLimit: '100',
        dailyTokenLimit: '50000',
        maxTokensPerRequest: '2048',
      },
    })
    expect(scriptPolicyToForm(null)).toEqual({ enabled: false, quota: emptyQuotaForm() })

    expect(
      buildScriptAiPolicy('t1', {
        enabled: true,
        quota: { ...emptyQuotaForm(), allowedModels: ['fast'], defaultModel: 'fast' },
      }),
    ).toEqual({
      ok: true,
      policy: {
        registrationId: 't1',
        enabled: true,
        defaultModel: 'fast',
        allowedModels: ['fast'],
        maxConcurrentStreams: 4,
        rpmLimit: 0,
        dailyRequestLimit: 0,
        dailyTokenLimit: 0,
        maxTokensPerRequest: 4096,
      },
    })
    expect(
      buildScriptAiPolicy('t1', { enabled: false, quota: emptyQuotaForm() }),
    ).toEqual({
      ok: true,
      policy: {
        registrationId: 't1',
        enabled: false,
        defaultModel: null,
        allowedModels: [],
        maxConcurrentStreams: 4,
        rpmLimit: 0,
        dailyRequestLimit: 0,
        dailyTokenLimit: 0,
        maxTokensPerRequest: 4096,
      },
    })
    expect(
      buildScriptAiPolicy('t1', {
        enabled: true,
        quota: emptyQuotaForm(),
      }),
    ).toMatchObject({
      ok: false,
      errors: { allowedModels: '启用策略时至少需要允许一个逻辑模型。' },
    })
  })

  it('外部调用方表单：回填、配额校验与创建载荷', () => {
    expect(emptyExternalCallerDraft()).toEqual({
      name: '',
      enabled: true,
      controlRpmLimit: '60',
      quota: emptyQuotaForm(),
    })
    expect(externalCallerToDraft(caller())).toEqual({
      name: 'QQ Bot',
      enabled: true,
      controlRpmLimit: '60',
      quota: {
        allowedModels: ['fast'],
        defaultModel: 'fast',
        maxConcurrentStreams: '4',
        rpmLimit: '60',
        dailyRequestLimit: '100',
        dailyTokenLimit: '50000',
        maxTokensPerRequest: '2048',
      },
    })
    expect(
      validateExternalCallerDraft({
        name: ' ',
        enabled: true,
        controlRpmLimit: '0',
        quota: emptyQuotaForm(),
      }),
    ).toEqual({
      ok: false,
      errors: {
        name: '调用方名称需为 1–100 个字符。',
        controlRpmLimit: '控制面 RPM 限流必须为 1–1000000 之间的整数。',
      },
    })
    // 调用方允许启用时模型列表为空（与后端 require_models_when_enabled = false 一致）。
    expect(
      validateExternalCallerDraft({
        name: ' QQ Bot ',
        enabled: true,
        controlRpmLimit: '60',
        quota: { ...emptyQuotaForm(), rpmLimit: '60' },
      }),
    ).toEqual({
      ok: true,
      input: {
        name: 'QQ Bot',
        enabled: true,
        controlRpmLimit: 60,
        defaultModel: null,
        allowedModels: [],
        maxConcurrentStreams: 4,
        rpmLimit: 60,
        dailyRequestLimit: 0,
        dailyTokenLimit: 0,
        maxTokensPerRequest: 4096,
      },
    })
    expect(
      validateExternalCallerDraft({
        name: 'QQ Bot',
        enabled: true,
        controlRpmLimit: '60',
        quota: {
          ...emptyQuotaForm(),
          allowedModels: ['fast'],
          defaultModel: 'smart',
        },
      }),
    ).toMatchObject({ ok: false, errors: { defaultModel: '默认逻辑模型必须在允许列表内。' } })
  })
})

describe('网关模型 · 权限矩阵与审计查询', () => {
  it('权限行合并、标志读取与授权输入构造', () => {
    const permission: CallerScriptPermission = {
      principalType: 'external_caller',
      principalId: 'caller-1',
      registrationId: 't1',
      read: true,
      trigger: false,
      stop: false,
      updatedAt: '2026-12-26T01:02:03.000Z',
    }
    const rows = mergePermissionRows(
      [{ id: 't1', name: '订单同步', kind: 'task' }],
      [permission, { ...permission, registrationId: 'ghost', read: false }],
    )
    expect(rows).toEqual([
      { id: 't1', name: '订单同步', kind: 'task' },
      { id: 'ghost', name: 'ghost', kind: null },
    ])
    expect(permissionFlags(permission)).toEqual({ read: true, trigger: false, stop: false })
    expect(permissionFlags(undefined)).toEqual({ read: false, trigger: false, stop: false })
    expect(
      buildCallerPermissionInput('caller-1', 't1', { read: true, trigger: true, stop: true }),
    ).toEqual({
      principalType: 'external_caller',
      principalId: 'caller-1',
      registrationId: 't1',
      read: true,
      trigger: true,
      stop: true,
    })
  })

  it('审计筛选查询与分页游标', () => {
    expect(AUDIT_PAGE_SIZE).toBe(50)
    expect(emptyAuditFilter()).toEqual({ principalId: '', entryType: '', onlyErrors: false })
    expect(buildGatewayAuditQuery(emptyAuditFilter(), 50, null)).toEqual({ limit: 50 })
    expect(
      buildGatewayAuditQuery(
        { principalId: 'caller-1', entryType: 'mcp', onlyErrors: true },
        50,
        120,
      ),
    ).toEqual({
      limit: 50,
      principalId: 'caller-1',
      entryType: 'mcp',
      onlyErrors: true,
      beforeId: 120,
    })
  })
})
