/**
 * AI 网关页面纯模型（doc/01 §6.11–6.12、doc/04 §4.10）。
 *
 * - 网关设置校验端口 1024..65535 且监听地址锁定 127.0.0.1；
 * - Provider / 模型路由 / 脚本 AI 策略 / 外部调用方草稿与校验镜像后端约束；
 * - API Key 永不回填；编辑时留空保持、填写替换、显式清除；
 * - 审计查询构造与展示标签。
 */
import type {
  AiProviderInput,
  AiProviderView,
  CallerScriptPermission,
  CallerScriptPermissionInput,
  ExternalCallerInput,
  ExternalCallerView,
  GatewayAuditQuery,
  GatewayAuditRecord,
  GatewayEntryType,
  GatewaySettings,
  GatewayStatus,
  ModelRouteInput,
  ModelRouteView,
  ModelTarget,
  ScriptAiPolicy,
} from '@/api/client'
import type { BadgeTone } from '@/components/pages/labels'
import { t } from '@/i18n'

export const AUDIT_PAGE_SIZE = 50
export const DEFAULT_GATEWAY_PORT = 17890
export const LOOPBACK_HOST = '127.0.0.1'
export const DEFAULT_PROVIDER_TIMEOUT = 60
export const DEFAULT_MAX_CONCURRENT_STREAMS = 4
export const DEFAULT_MAX_TOKENS_PER_REQUEST = 4096
export const DEFAULT_CONTROL_RPM_LIMIT = 60
const MAX_PROVIDER_NAME_CHARS = 100
const MAX_CALLER_NAME_CHARS = 100
const MODEL_ALIAS_PATTERN = /^[a-z][a-z0-9._-]{0,63}$/

export interface RegistrationOption {
  id: string
  name: string
  kind: 'task' | 'service' | 'plugin' | null
}

export interface ReloadOutcome<T> {
  ok: boolean
  message?: string
  data?: T
}

// ---------------------------------------------------------------------------
// 标签
// ---------------------------------------------------------------------------

export function auditEntryTypeLabel(entryType: GatewayEntryType | string): string {
  switch (entryType) {
    case 'ai_proxy':
      return t('gateway.entry.ai_proxy')
    case 'http_api':
      return t('gateway.entry.http_api')
    case 'mcp':
      return t('gateway.entry.mcp')
    case 'plugin_bridge':
      return t('gateway.entry.plugin_bridge')
    default:
      return entryType
  }
}

export function auditPrincipalTypeLabel(principalType: string): string {
  switch (principalType) {
    case 'run_scoped_script':
      return t('gateway.principal.run_scoped_script')
    case 'external_caller':
      return t('gateway.principal.external_caller')
    case 'plugin':
      return t('gateway.principal.plugin')
    case 'system':
      return t('gateway.principal.system')
    default:
      return principalType
  }
}

export function auditStatusTone(statusCode: number): BadgeTone {
  if (statusCode >= 200 && statusCode < 300) return 'success'
  if (statusCode === 401 || statusCode === 403) return 'error'
  if (statusCode === 429 || (statusCode >= 400 && statusCode < 500)) return 'warning'
  if (statusCode >= 500) return 'error'
  return 'neutral'
}

export function gatewayStateLabel(settings: GatewaySettings | null | undefined): string {
  return settings?.enabled === true ? t('gateway.status.listening') : t('gateway.status.stopped')
}

export interface GatewayStatusBadge {
  label: string
  tone: BadgeTone
  /** 后端报告的端口绑定失败原因；无则为 null。 */
  bindError: string | null
}

/**
 * 页头状态徽标以真实监听状态为准（GatewayStatus.listening / bindError）：
 * `savedSettings.enabled` 只表示配置开关，不等于端口已绑定。
 */
export function gatewayStatusBadge(
  settings: GatewaySettings | null | undefined,
  status: GatewayStatus | null | undefined,
): GatewayStatusBadge {
  if (status?.listening === true) {
    return { label: t('gateway.status.listening'), tone: 'success', bindError: null }
  }
  if (settings?.enabled !== true) {
    return { label: t('gateway.status.stopped'), tone: 'neutral', bindError: null }
  }
  const bindError =
    typeof status?.bindError === 'string' && status.bindError.trim().length > 0
      ? status.bindError
      : null
  if (bindError) {
    return { label: t('gateway.status.bindError'), tone: 'error', bindError }
  }
  return { label: t('gateway.status.enabledNotListening'), tone: 'warning', bindError: null }
}

export function gatewayBaseUrl(listenAddress: string): string {
  return `http://${listenAddress}/v1`
}

export interface GatewayQuotaProgress {
  /** 占用百分比（0–100，封顶 100）；null 表示无限制，不渲染进度条。 */
  percent: number | null
  /** ≥80% 警告、≥100% 错误、其余普通；无限制为普通。 */
  tone: 'neutral' | 'warning' | 'error'
  /** 单元格文本：有限额 `{current} / {limit}`，无限制 `{current} · 无限制`。 */
  label: string
}

/** 当日配额占用进度（doc/04 §4.10）：限额 null 表示无限制。 */
export function quotaProgress(current: number, limit: number | null): GatewayQuotaProgress {
  if (limit === null || !Number.isFinite(limit) || limit <= 0) {
    return { percent: null, tone: 'neutral', label: `${current} · ${t('gateway.usage.unlimited')}` }
  }
  const percent = Math.min(100, Math.max(0, Math.round((current / limit) * 100)))
  const tone: GatewayQuotaProgress['tone'] =
    percent >= 100 ? 'error' : percent >= 80 ? 'warning' : 'neutral'
  return { percent, tone, label: `${current} / ${limit}` }
}

export function gatewayMcpUrl(listenAddress: string): string {
  return `http://${listenAddress}/mcp`
}

export function formatRouteTargets(
  targets: readonly ModelTarget[],
  providers: readonly AiProviderView[],
): string {
  if (targets.length === 0) return t('gateway.routes.noTargets')
  const names = new Map(providers.map((provider) => [provider.id, provider.name]))
  return targets
    .map((target, index) => {
      const provider =
        names.get(target.providerId) ??
        t('gateway.routes.targetMissingProvider', { id: target.providerId })
      const label = index === 0 ? t('gateway.routes.targetPrimary') : t('gateway.routes.targetBackup')
      return `${label}：${provider} / ${target.model}`
    })
    .join(' → ')
}

export function circuitPrincipalsText(
  principals: readonly string[],
  callers: readonly ExternalCallerView[],
  registrations: readonly RegistrationOption[],
): string {
  return principals
    .map((key) => {
      if (key.startsWith('caller:')) {
        const id = key.slice('caller:'.length)
        const caller = callers.find((item) => item.id === id)
        return caller ? `${caller.name}（${key}）` : key
      }
      if (key.startsWith('registration:')) {
        const id = key.slice('registration:'.length)
        const registration = registrations.find((item) => item.id === id)
        return registration ? `${registration.name}（${key}）` : key
      }
      return key
    })
    .join('、')
}

export function auditTargetText(record: GatewayAuditRecord): string {
  if (record.targetModel && record.targetModel.trim().length > 0) return record.targetModel
  if (record.targetRegistrationId && record.targetRegistrationId.trim().length > 0) {
    return t('gateway.audit.targetRegistration', { id: record.targetRegistrationId })
  }
  return t('common.dash')
}

export function auditUpstreamText(record: GatewayAuditRecord): string {
  const provider = record.upstreamProvider?.trim() ?? ''
  const model = record.upstreamModel?.trim() ?? ''
  if (provider && model) return `${provider} / ${model}`
  if (provider) return provider
  if (model) return model
  return t('common.dash')
}

export function auditTokensText(record: GatewayAuditRecord): string {
  const input = record.inputTokens === null ? t('common.dash') : String(record.inputTokens)
  const output = record.outputTokens === null ? t('common.dash') : String(record.outputTokens)
  return `${input} / ${output}`
}

// ---------------------------------------------------------------------------
// 网关设置
// ---------------------------------------------------------------------------

export interface GatewaySettingsFormState {
  port: string
  autoStart: boolean
}

export type GatewaySettingsErrors = Partial<Record<'port', string>>

export type GatewaySettingsBuildResult =
  | { ok: true; settings: GatewaySettings }
  | { ok: false; errors: GatewaySettingsErrors }

export function gatewaySettingsToForm(
  settings: GatewaySettings | null | undefined,
): GatewaySettingsFormState {
  return {
    port:
      typeof settings?.port === 'number' && Number.isFinite(settings.port)
        ? String(settings.port)
        : String(DEFAULT_GATEWAY_PORT),
    autoStart: settings?.autoStart === true,
  }
}

function parseInteger(raw: string): number | null {
  const text = raw.trim()
  if (!/^-?\d+$/.test(text)) return null
  const value = Number(text)
  return Number.isSafeInteger(value) ? value : null
}

export function validateGatewaySettingsForm(
  form: GatewaySettingsFormState,
  enabled: boolean,
): GatewaySettingsBuildResult {
  const port = parseInteger(form.port)
  if (port === null || port < 1024 || port > 65535) {
    return { ok: false, errors: { port: t('gateway.settings.error.port') } }
  }
  return {
    ok: true,
    settings: {
      enabled,
      autoStart: form.autoStart,
      port,
      listenHost: LOOPBACK_HOST,
    },
  }
}

export function gatewayToggleSettings(
  settings: GatewaySettings | null | undefined,
  enabled: boolean,
): GatewaySettings {
  return {
    enabled,
    autoStart: settings?.autoStart === true,
    port:
      typeof settings?.port === 'number' && Number.isFinite(settings.port)
        ? settings.port
        : DEFAULT_GATEWAY_PORT,
    listenHost: LOOPBACK_HOST,
  }
}

// ---------------------------------------------------------------------------
// Provider
// ---------------------------------------------------------------------------

export interface ProviderFormState {
  name: string
  baseUrl: string
  timeoutSeconds: string
  enabled: boolean
  modelsText: string
  apiKey: string
  clearApiKey: boolean
}

export type ProviderFieldErrors = Record<string, string>

export type ProviderBuildResult =
  | { ok: true; input: AiProviderInput }
  | { ok: false; errors: ProviderFieldErrors }

export function emptyProviderDraft(): ProviderFormState {
  return {
    name: '',
    baseUrl: '',
    timeoutSeconds: String(DEFAULT_PROVIDER_TIMEOUT),
    enabled: true,
    modelsText: '',
    apiKey: '',
    clearApiKey: false,
  }
}

export function providerToDraft(provider: AiProviderView): ProviderFormState {
  return {
    name: provider.name,
    baseUrl: provider.baseUrl,
    timeoutSeconds: String(provider.timeoutSeconds),
    enabled: provider.enabled,
    modelsText: provider.models.join('\n'),
    // API Key 永不回填；编辑留空由后端保持已存密文。
    apiKey: '',
    clearApiKey: false,
  }
}

export function parseModelIds(raw: string): string[] {
  const seen = new Set<string>()
  const models: string[] = []
  for (const token of raw.split(/[\s,，]+/)) {
    const model = token.trim()
    if (model.length === 0 || seen.has(model)) continue
    seen.add(model)
    models.push(model)
  }
  return models
}

function validateHttpBaseUrl(raw: string): 'ok' | 'required' | 'invalid' {
  const trimmed = raw.trim()
  if (trimmed.length === 0) return 'required'
  const normalized = trimmed.replace(/\/+$/, '')
  try {
    const url = new URL(normalized)
    if (
      (url.protocol !== 'http:' && url.protocol !== 'https:') ||
      url.hostname.length === 0 ||
      url.username.length > 0 ||
      url.password.length > 0
    ) {
      return 'invalid'
    }
    return 'ok'
  } catch {
    return 'invalid'
  }
}

export function validateProviderDraft(
  draft: ProviderFormState,
  existing?: AiProviderView | null,
): ProviderBuildResult {
  const errors: ProviderFieldErrors = {}
  const name = draft.name.trim()
  if (name.length === 0 || Array.from(name).length > MAX_PROVIDER_NAME_CHARS) {
    errors.name = t('gateway.provider.error.name')
  }
  const urlCheck = validateHttpBaseUrl(draft.baseUrl)
  if (urlCheck === 'required') errors.baseUrl = t('gateway.provider.error.baseUrlRequired')
  else if (urlCheck === 'invalid') errors.baseUrl = t('gateway.provider.error.baseUrlInvalid')
  const baseUrl = draft.baseUrl.trim().replace(/\/+$/, '')

  const timeoutSeconds = parseInteger(draft.timeoutSeconds)
  if (timeoutSeconds === null || timeoutSeconds < 1 || timeoutSeconds > 300) {
    errors.timeoutSeconds = t('gateway.provider.error.timeout')
  }

  const models = parseModelIds(draft.modelsText)
  if (models.some((model) => Array.from(model).length > 200)) {
    errors.models = t('gateway.provider.error.models')
  }

  const apiKey = draft.apiKey.trim()
  const hasKey = apiKey.length > 0
  let includeKey = false
  let clearApiKey = false
  if (existing) {
    if (draft.clearApiKey) {
      if (hasKey) errors.apiKey = t('gateway.provider.error.apiKeyConflict')
      else clearApiKey = true
    } else if (hasKey) {
      includeKey = true
    }
  } else if (hasKey) {
    includeKey = true
  }

  if (Object.keys(errors).length > 0) return { ok: false, errors }
  const input: AiProviderInput = {
    name,
    baseUrl,
    timeoutSeconds: timeoutSeconds as number,
    enabled: draft.enabled,
    models,
  }
  if (includeKey) input.apiKey = apiKey
  if (clearApiKey) input.clearApiKey = true
  return { ok: true, input }
}

export function providerToggleInput(provider: AiProviderView, enabled: boolean): AiProviderInput {
  return {
    name: provider.name,
    baseUrl: provider.baseUrl,
    timeoutSeconds: provider.timeoutSeconds,
    enabled,
    models: [...provider.models],
  }
}

// ---------------------------------------------------------------------------
// 模型路由
// ---------------------------------------------------------------------------

export interface ModelTargetDraft {
  providerId: string
  model: string
}

export interface ModelRouteFormState {
  alias: string
  enabled: boolean
  targets: ModelTargetDraft[]
}

export type ModelRouteFieldErrors = Record<string, string>

export type ModelRouteBuildResult =
  | { ok: true; input: ModelRouteInput }
  | { ok: false; errors: ModelRouteFieldErrors }

export function isValidModelAlias(raw: string): boolean {
  return MODEL_ALIAS_PATTERN.test(raw)
}

export function emptyModelRouteDraft(): ModelRouteFormState {
  return { alias: '', enabled: true, targets: [{ providerId: '', model: '' }] }
}

export function modelRouteToDraft(route: ModelRouteView): ModelRouteFormState {
  return {
    alias: route.alias,
    enabled: route.enabled,
    targets: route.targets.map((target) => ({ ...target })),
  }
}

export function validateModelRouteDraft(
  form: ModelRouteFormState,
  providers: readonly AiProviderView[],
): ModelRouteBuildResult {
  const errors: ModelRouteFieldErrors = {}
  const alias = form.alias.trim()
  if (!isValidModelAlias(alias)) errors.alias = t('gateway.route.error.alias')

  const targets: ModelTarget[] = []
  if (form.targets.length === 0) {
    errors.targets = t('gateway.route.error.targets')
  }
  const seen = new Set<string>()
  form.targets.forEach((target, index) => {
    const providerId = target.providerId.trim()
    const model = target.model.trim()
    if (providerId.length === 0) {
      errors[`targets.${index}.providerId`] = t('gateway.route.error.targetProvider')
    } else if (providers.length > 0 && !providers.some((provider) => provider.id === providerId)) {
      errors[`targets.${index}.providerId`] = t('gateway.route.error.targetProviderMissing')
    }
    if (model.length === 0) {
      errors[`targets.${index}.model`] = t('gateway.route.error.targetModel')
    } else if (Array.from(model).length > 200) {
      errors[`targets.${index}.model`] = t('gateway.route.error.targetModelLength')
    }
    if (providerId.length > 0 && model.length > 0) {
      const key = `${providerId}\u0000${model}`
      if (seen.has(key)) {
        errors[`targets.${index}.model`] = t('gateway.route.error.targetDuplicate')
      }
      seen.add(key)
    }
    targets.push({ providerId, model })
  })

  if (Object.keys(errors).length > 0) return { ok: false, errors }
  return { ok: true, input: { alias, enabled: form.enabled, targets } }
}

export function routeToggleInput(route: ModelRouteView, enabled: boolean): ModelRouteInput {
  return {
    alias: route.alias,
    enabled,
    targets: route.targets.map((target) => ({ ...target })),
  }
}

// ---------------------------------------------------------------------------
// 配额（脚本 AI 策略与外部调用方共用）
// ---------------------------------------------------------------------------

export interface QuotaFormState {
  allowedModels: string[]
  defaultModel: string
  maxConcurrentStreams: string
  rpmLimit: string
  dailyRequestLimit: string
  dailyTokenLimit: string
  maxTokensPerRequest: string
}

export interface QuotaFormErrors {
  allowedModels?: string
  defaultModel?: string
  maxConcurrentStreams?: string
  rpmLimit?: string
  dailyRequestLimit?: string
  dailyTokenLimit?: string
  maxTokensPerRequest?: string
}

export interface QuotaConfig {
  defaultModel: string | null
  allowedModels: string[]
  maxConcurrentStreams: number
  rpmLimit: number
  dailyRequestLimit: number
  dailyTokenLimit: number
  maxTokensPerRequest: number
}

export type QuotaBuildResult =
  | { ok: true; quota: QuotaConfig }
  | { ok: false; errors: QuotaFormErrors }

export function emptyQuotaForm(): QuotaFormState {
  return {
    allowedModels: [],
    defaultModel: '',
    maxConcurrentStreams: String(DEFAULT_MAX_CONCURRENT_STREAMS),
    rpmLimit: '0',
    dailyRequestLimit: '0',
    dailyTokenLimit: '0',
    maxTokensPerRequest: String(DEFAULT_MAX_TOKENS_PER_REQUEST),
  }
}

function quotaFormFrom(
  allowedModels: readonly string[],
  defaultModel: string | null | undefined,
  values: {
    maxConcurrentStreams?: number
    rpmLimit?: number
    dailyRequestLimit?: number
    dailyTokenLimit?: number
    maxTokensPerRequest?: number
  },
): QuotaFormState {
  return {
    allowedModels: [...allowedModels],
    defaultModel: defaultModel ?? '',
    maxConcurrentStreams: String(
      values.maxConcurrentStreams ?? DEFAULT_MAX_CONCURRENT_STREAMS,
    ),
    rpmLimit: String(values.rpmLimit ?? 0),
    dailyRequestLimit: String(values.dailyRequestLimit ?? 0),
    dailyTokenLimit: String(values.dailyTokenLimit ?? 0),
    maxTokensPerRequest: String(values.maxTokensPerRequest ?? DEFAULT_MAX_TOKENS_PER_REQUEST),
  }
}

export function quotaFromScriptPolicy(policy: ScriptAiPolicy | null): QuotaFormState {
  if (!policy) return emptyQuotaForm()
  return quotaFormFrom(policy.allowedModels ?? [], policy.defaultModel, {
    maxConcurrentStreams: policy.maxConcurrentStreams,
    rpmLimit: policy.rpmLimit,
    dailyRequestLimit: policy.dailyRequestLimit,
    dailyTokenLimit: policy.dailyTokenLimit,
    maxTokensPerRequest: policy.maxTokensPerRequest,
  })
}

export function validateQuotaForm(
  form: QuotaFormState,
  options: { requireAllowedWhenEnabled: boolean; enabled: boolean },
): QuotaBuildResult {
  const errors: QuotaFormErrors = {}
  const allowedModels: string[] = []
  let invalidAlias = false
  for (const raw of form.allowedModels) {
    const model = raw.trim()
    if (model.length === 0) continue
    if (!isValidModelAlias(model)) {
      invalidAlias = true
      continue
    }
    if (!allowedModels.includes(model)) allowedModels.push(model)
  }
  if (invalidAlias) {
    errors.allowedModels = t('gateway.quota.error.allowedModels')
  } else if (options.enabled && options.requireAllowedWhenEnabled && allowedModels.length === 0) {
    errors.allowedModels = t('gateway.quota.error.allowedRequired')
  }

  const defaultModel = form.defaultModel.trim()
  if (
    defaultModel.length > 0 &&
    (!isValidModelAlias(defaultModel) || !allowedModels.includes(defaultModel))
  ) {
    errors.defaultModel = t('gateway.quota.error.defaultModel')
  }

  const maxConcurrentStreams = parseInteger(form.maxConcurrentStreams)
  if (
    maxConcurrentStreams === null ||
    maxConcurrentStreams < 1 ||
    maxConcurrentStreams > 64
  ) {
    errors.maxConcurrentStreams = t('gateway.quota.error.maxConcurrent')
  }
  const rpmLimit = parseInteger(form.rpmLimit)
  if (rpmLimit === null || rpmLimit < 0 || rpmLimit > 1_000_000) {
    errors.rpmLimit = t('gateway.quota.error.rpmLimit')
  }
  const dailyRequestLimit = parseInteger(form.dailyRequestLimit)
  if (
    dailyRequestLimit === null ||
    dailyRequestLimit < 0 ||
    dailyRequestLimit > Number.MAX_SAFE_INTEGER
  ) {
    errors.dailyRequestLimit = t('gateway.quota.error.dailyRequest')
  }
  const dailyTokenLimit = parseInteger(form.dailyTokenLimit)
  if (
    dailyTokenLimit === null ||
    dailyTokenLimit < 0 ||
    dailyTokenLimit > Number.MAX_SAFE_INTEGER
  ) {
    errors.dailyTokenLimit = t('gateway.quota.error.dailyToken')
  }
  const maxTokensPerRequest = parseInteger(form.maxTokensPerRequest)
  if (
    maxTokensPerRequest === null ||
    maxTokensPerRequest < 1 ||
    maxTokensPerRequest > 1_000_000
  ) {
    errors.maxTokensPerRequest = t('gateway.quota.error.maxTokensPerRequest')
  }

  if (Object.keys(errors).length > 0) return { ok: false, errors }
  return {
    ok: true,
    quota: {
      defaultModel: defaultModel.length > 0 ? defaultModel : null,
      allowedModels,
      maxConcurrentStreams: maxConcurrentStreams as number,
      rpmLimit: rpmLimit as number,
      dailyRequestLimit: dailyRequestLimit as number,
      dailyTokenLimit: dailyTokenLimit as number,
      maxTokensPerRequest: maxTokensPerRequest as number,
    },
  }
}

// ---------------------------------------------------------------------------
// 脚本 AI 策略
// ---------------------------------------------------------------------------

export interface ScriptAiPolicyFormState {
  enabled: boolean
  quota: QuotaFormState
}

export interface ScriptAiPolicyFieldErrors extends QuotaFormErrors {}

export type ScriptAiPolicyBuildResult =
  | { ok: true; policy: ScriptAiPolicy }
  | { ok: false; errors: ScriptAiPolicyFieldErrors }

export function emptyScriptPolicyForm(): ScriptAiPolicyFormState {
  return { enabled: false, quota: emptyQuotaForm() }
}

export function scriptPolicyToForm(policy: ScriptAiPolicy | null): ScriptAiPolicyFormState {
  if (!policy) return emptyScriptPolicyForm()
  return { enabled: policy.enabled === true, quota: quotaFromScriptPolicy(policy) }
}

export function buildScriptAiPolicy(
  registrationId: string,
  form: ScriptAiPolicyFormState,
): ScriptAiPolicyBuildResult {
  const result = validateQuotaForm(form.quota, {
    requireAllowedWhenEnabled: true,
    enabled: form.enabled,
  })
  if (!result.ok) return { ok: false, errors: result.errors }
  const { quota } = result
  return {
    ok: true,
    policy: {
      registrationId,
      enabled: form.enabled,
      defaultModel: quota.defaultModel,
      allowedModels: quota.allowedModels,
      maxConcurrentStreams: quota.maxConcurrentStreams,
      rpmLimit: quota.rpmLimit,
      dailyRequestLimit: quota.dailyRequestLimit,
      dailyTokenLimit: quota.dailyTokenLimit,
      maxTokensPerRequest: quota.maxTokensPerRequest,
    },
  }
}

// ---------------------------------------------------------------------------
// 外部调用方
// ---------------------------------------------------------------------------

export interface ExternalCallerFormState {
  name: string
  enabled: boolean
  controlRpmLimit: string
  quota: QuotaFormState
}

export type ExternalCallerFieldErrors = QuotaFormErrors & {
  name?: string
  controlRpmLimit?: string
}

export type ExternalCallerBuildResult =
  | { ok: true; input: ExternalCallerInput }
  | { ok: false; errors: ExternalCallerFieldErrors }

export function emptyExternalCallerDraft(): ExternalCallerFormState {
  return {
    name: '',
    enabled: true,
    controlRpmLimit: String(DEFAULT_CONTROL_RPM_LIMIT),
    quota: emptyQuotaForm(),
  }
}

export function externalCallerToDraft(caller: ExternalCallerView): ExternalCallerFormState {
  return {
    name: caller.name,
    enabled: caller.enabled,
    controlRpmLimit: String(caller.controlRpmLimit),
    quota: quotaFormFrom(caller.allowedModels, caller.defaultModel, {
      maxConcurrentStreams: caller.maxConcurrentStreams,
      rpmLimit: caller.rpmLimit,
      dailyRequestLimit: caller.dailyRequestLimit,
      dailyTokenLimit: caller.dailyTokenLimit,
      maxTokensPerRequest: caller.maxTokensPerRequest,
    }),
  }
}

export function validateExternalCallerDraft(
  draft: ExternalCallerFormState,
): ExternalCallerBuildResult {
  const errors: ExternalCallerFieldErrors = {}
  const name = draft.name.trim()
  if (name.length === 0 || Array.from(name).length > MAX_CALLER_NAME_CHARS) {
    errors.name = t('gateway.caller.error.name')
  }
  const controlRpmLimit = parseInteger(draft.controlRpmLimit)
  if (
    controlRpmLimit === null ||
    controlRpmLimit < 1 ||
    controlRpmLimit > 1_000_000
  ) {
    errors.controlRpmLimit = t('gateway.caller.error.controlRpm')
  }
  const quotaResult = validateQuotaForm(draft.quota, {
    requireAllowedWhenEnabled: false,
    enabled: draft.enabled,
  })
  if (!quotaResult.ok) Object.assign(errors, quotaResult.errors)
  if (Object.keys(errors).length > 0) return { ok: false, errors }
  const quota = (quotaResult as { ok: true; quota: QuotaConfig }).quota
  return {
    ok: true,
    input: {
      name,
      enabled: draft.enabled,
      controlRpmLimit: controlRpmLimit as number,
      defaultModel: quota.defaultModel,
      allowedModels: quota.allowedModels,
      maxConcurrentStreams: quota.maxConcurrentStreams,
      rpmLimit: quota.rpmLimit,
      dailyRequestLimit: quota.dailyRequestLimit,
      dailyTokenLimit: quota.dailyTokenLimit,
      maxTokensPerRequest: quota.maxTokensPerRequest,
    },
  }
}

// ---------------------------------------------------------------------------
// 权限矩阵
// ---------------------------------------------------------------------------

export interface PermissionFlags {
  read: boolean
  trigger: boolean
  stop: boolean
}

export function permissionFlags(permission: CallerScriptPermission | undefined): PermissionFlags {
  return {
    read: permission?.read === true,
    trigger: permission?.trigger === true,
    stop: permission?.stop === true,
  }
}

export function buildCallerPermissionInput(
  principalId: string,
  registrationId: string,
  flags: PermissionFlags,
): CallerScriptPermissionInput {
  return {
    principalType: 'external_caller',
    principalId,
    registrationId,
    read: flags.read,
    trigger: flags.trigger,
    stop: flags.stop,
  }
}

export function mergePermissionRows(
  registrations: readonly RegistrationOption[],
  permissions: readonly CallerScriptPermission[],
): RegistrationOption[] {
  const rows: RegistrationOption[] = []
  const seen = new Set<string>()
  for (const registration of registrations) {
    if (seen.has(registration.id)) continue
    seen.add(registration.id)
    rows.push(registration)
  }
  for (const permission of permissions) {
    if (seen.has(permission.registrationId)) continue
    seen.add(permission.registrationId)
    rows.push({ id: permission.registrationId, name: permission.registrationId, kind: null })
  }
  return rows
}

// ---------------------------------------------------------------------------
// 审计查询
// ---------------------------------------------------------------------------

export interface AuditFilterState {
  principalId: string
  entryType: '' | GatewayEntryType
  onlyErrors: boolean
}

export function emptyAuditFilter(): AuditFilterState {
  return { principalId: '', entryType: '', onlyErrors: false }
}

export function buildGatewayAuditQuery(
  filter: AuditFilterState,
  limit: number,
  beforeId: number | null,
): GatewayAuditQuery {
  const query: GatewayAuditQuery = { limit }
  if (filter.principalId) query.principalId = filter.principalId
  if (filter.entryType) query.entryType = filter.entryType
  if (filter.onlyErrors) query.onlyErrors = true
  if (beforeId !== null) query.beforeId = beforeId
  return query
}
