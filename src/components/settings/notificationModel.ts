/**
 * 设置页 · 通知与多渠道路由的纯模型（doc/04 §4.7、doc/01 §6.6.1）。
 *
 * - 渠道草稿按类型映射到后端 `NotificationChannelInput`：凭据永不从视图回填，
 *   编辑时留空不发送 `credentials`（由后端保持已存密文），填写新值才整组替换；
 * - 路由草稿校验来源范围、最低级别、目标渠道与指定登记项列表；
 * - 免打扰时段严格使用 `HH:MM` 且起止不同；投递查询只携带非空筛选与 limit。
 */
import type {
  NotificationChannelCredentials,
  NotificationChannelInput,
  NotificationChannelType,
  NotificationChannelView,
  NotificationDeliveryQuery,
  NotificationDeliveryRecord,
  NotificationDeliveryStatus,
  NotificationLevel,
  NotificationRoute,
  NotificationRouteInput,
  NotificationRouteSourceScope,
  QuietHours,
} from '@/api/client'
import type { BadgeTone } from '@/components/pages/labels'
import { t } from '@/i18n'

export const CHANNEL_TYPES: readonly NotificationChannelType[] = [
  'windows_native',
  'webhook',
  'onebot_v11',
  'bark',
  'feishu_bot',
  'dingtalk_bot',
]

export const ROUTE_SCOPES: readonly NotificationRouteSourceScope[] = [
  'all',
  'tasks',
  'services',
  'gateway_system',
  'registrations',
]

export const NOTIFICATION_LEVELS: readonly NotificationLevel[] = ['info', 'warning', 'error']

export const DELIVERY_STATUSES: readonly NotificationDeliveryStatus[] = [
  'delivered',
  'failed',
  'rate_limited',
  'suppressed_quiet_hours',
  'skipped',
]

export const DELIVERY_PAGE_SIZE = 50
export const DELIVERY_MAX_LIMIT = 200
export const QUIET_HOURS_DEFAULT_START = '22:00'
export const QUIET_HOURS_DEFAULT_END = '07:00'

/** 页面资源重新读取的结果：失败时保留原始错误信息供提示，不伪造成功。 */
export interface ReloadOutcome<T> {
  ok: boolean
  message?: string
  data?: T
}

// ---------------------------------------------------------------------------
// 标签
// ---------------------------------------------------------------------------

export function channelTypeLabel(type: NotificationChannelType | string): string {
  switch (type) {
    case 'windows_native':
      return t('notify.type.windows_native')
    case 'webhook':
      return t('notify.type.webhook')
    case 'onebot_v11':
      return t('notify.type.onebot_v11')
    case 'bark':
      return t('notify.type.bark')
    case 'feishu_bot':
      return t('notify.type.feishu_bot')
    case 'dingtalk_bot':
      return t('notify.type.dingtalk_bot')
    default:
      return type
  }
}

export function routeScopeLabel(scope: NotificationRouteSourceScope | string): string {
  switch (scope) {
    case 'all':
      return t('notify.scope.all')
    case 'tasks':
      return t('notify.scope.tasks')
    case 'services':
      return t('notify.scope.services')
    case 'gateway_system':
      return t('notify.scope.gateway_system')
    case 'registrations':
      return t('notify.scope.registrations')
    default:
      return scope
  }
}

export function notificationLevelLabel(level: NotificationLevel | string): string {
  switch (level) {
    case 'info':
      return t('notify.level.info')
    case 'warning':
      return t('notify.level.warning')
    case 'error':
      return t('notify.level.error')
    default:
      return level
  }
}

export function deliveryStatusLabel(status: NotificationDeliveryStatus | string): string {
  switch (status) {
    case 'delivered':
      return t('notify.deliveryStatus.delivered')
    case 'failed':
      return t('notify.deliveryStatus.failed')
    case 'rate_limited':
      return t('notify.deliveryStatus.rate_limited')
    case 'suppressed_quiet_hours':
      return t('notify.deliveryStatus.suppressed_quiet_hours')
    case 'skipped':
      return t('notify.deliveryStatus.skipped')
    default:
      return status
  }
}

export function deliveryStatusTone(status: NotificationDeliveryStatus | string): BadgeTone {
  switch (status) {
    case 'delivered':
      return 'success'
    case 'failed':
      return 'error'
    case 'rate_limited':
      return 'warning'
    case 'suppressed_quiet_hours':
      return 'info'
    default:
      return 'neutral'
  }
}

// ---------------------------------------------------------------------------
// 渠道字段描述
// ---------------------------------------------------------------------------

export interface ChannelParamOption {
  value: string
  label: string
}

export interface ChannelParamField {
  key: string
  label: string
  kind: 'url' | 'text' | 'select'
  required: boolean
  placeholder?: string
  options?: readonly ChannelParamOption[]
}

export type CredentialFieldKey = 'token' | 'secret' | 'deviceKey'

export interface ChannelCredentialField {
  key: CredentialFieldKey
  label: string
  requiredOnCreate: boolean
  placeholder?: string
}

export function channelParamFields(type: NotificationChannelType): ChannelParamField[] {
  switch (type) {
    case 'windows_native':
      return []
    case 'webhook':
      return [
        {
          key: 'url',
          label: t('notify.field.channel.url'),
          kind: 'url',
          required: true,
          placeholder: 'https://example.test/webhook',
        },
      ]
    case 'onebot_v11':
      return [
        {
          key: 'baseUrl',
          label: t('notify.field.channel.baseUrl'),
          kind: 'url',
          required: true,
          placeholder: 'http://127.0.0.1:3000',
        },
        {
          key: 'targetType',
          label: t('notify.field.channel.targetType'),
          kind: 'select',
          required: true,
          options: [
            { value: 'private', label: t('notify.target.private') },
            { value: 'group', label: t('notify.target.group') },
          ],
        },
        {
          key: 'targetId',
          label: t('notify.field.channel.targetId'),
          kind: 'text',
          required: true,
          placeholder: t('notify.placeholder.targetId'),
        },
      ]
    case 'bark':
      return [
        {
          key: 'serverUrl',
          label: t('notify.field.channel.serverUrl'),
          kind: 'url',
          required: false,
          placeholder: 'https://api.day.app',
        },
      ]
    case 'feishu_bot':
      return [
        {
          key: 'baseUrl',
          label: t('notify.field.channel.baseUrl'),
          kind: 'url',
          required: false,
          placeholder: 'https://open.feishu.cn',
        },
      ]
    case 'dingtalk_bot':
      return [
        {
          key: 'baseUrl',
          label: t('notify.field.channel.baseUrl'),
          kind: 'url',
          required: false,
          placeholder: 'https://oapi.dingtalk.com',
        },
      ]
    default:
      return []
  }
}

export function channelCredentialFields(type: NotificationChannelType): ChannelCredentialField[] {
  switch (type) {
    case 'windows_native':
      return []
    case 'webhook':
      return [
        {
          key: 'token',
          label: t('notify.field.credentials.tokenOptional'),
          requiredOnCreate: false,
          placeholder: t('notify.placeholder.optionalSecret'),
        },
        {
          key: 'secret',
          label: t('notify.field.credentials.secretOptional'),
          requiredOnCreate: false,
          placeholder: t('notify.placeholder.optionalSecret'),
        },
      ]
    case 'onebot_v11':
      return [
        {
          key: 'token',
          label: t('notify.field.credentials.onebotToken'),
          requiredOnCreate: false,
          placeholder: t('notify.placeholder.optionalSecret'),
        },
      ]
    case 'bark':
      return [
        {
          key: 'deviceKey',
          label: t('notify.field.credentials.deviceKey'),
          requiredOnCreate: true,
          placeholder: t('notify.placeholder.deviceKey'),
        },
      ]
    case 'feishu_bot':
      return [
        {
          key: 'token',
          label: t('notify.field.credentials.feishuToken'),
          requiredOnCreate: true,
          placeholder: t('notify.placeholder.requiredSecret'),
        },
        {
          key: 'secret',
          label: t('notify.field.credentials.secretOptional'),
          requiredOnCreate: false,
          placeholder: t('notify.placeholder.optionalSecret'),
        },
      ]
    case 'dingtalk_bot':
      return [
        {
          key: 'token',
          label: t('notify.field.credentials.dingtalkToken'),
          requiredOnCreate: true,
          placeholder: t('notify.placeholder.requiredSecret'),
        },
        {
          key: 'secret',
          label: t('notify.field.credentials.dingtalkSecret'),
          requiredOnCreate: false,
          placeholder: t('notify.placeholder.optionalSecret'),
        },
      ]
    default:
      return []
  }
}

// ---------------------------------------------------------------------------
// 渠道草稿与校验
// ---------------------------------------------------------------------------

export interface ChannelCredentialsDraft {
  token: string
  secret: string
  deviceKey: string
}

export interface ChannelFormState {
  name: string
  type: NotificationChannelType
  enabled: boolean
  params: Record<string, string>
  timeoutSeconds: string
  rateLimitPerMinute: string
  followQuietHours: boolean
  credentials: ChannelCredentialsDraft
  clearCredentials: boolean
  /** 编辑时保留未识别但非敏感的后端参数，避免无意丢弃。 */
  extraParams: Record<string, unknown>
}

export type ChannelFieldErrors = Record<string, string>

export type ChannelBuildResult =
  | { ok: true; input: NotificationChannelInput }
  | { ok: false; errors: ChannelFieldErrors }

function emptyCredentials(): ChannelCredentialsDraft {
  return { token: '', secret: '', deviceKey: '' }
}

function defaultChannelParams(type: NotificationChannelType): Record<string, string> {
  switch (type) {
    case 'webhook':
      return { url: '' }
    case 'onebot_v11':
      return { baseUrl: '', targetType: 'private', targetId: '' }
    case 'bark':
      return { serverUrl: '' }
    case 'feishu_bot':
    case 'dingtalk_bot':
      return { baseUrl: '' }
    default:
      return {}
  }
}

export function emptyChannelDraft(type: NotificationChannelType = 'webhook'): ChannelFormState {
  return {
    name: '',
    type,
    enabled: true,
    params: defaultChannelParams(type),
    timeoutSeconds: '10',
    rateLimitPerMinute: '20',
    followQuietHours: true,
    credentials: emptyCredentials(),
    clearCredentials: false,
    extraParams: {},
  }
}

function asRecord(value: unknown): Record<string, unknown> | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null
  return value as Record<string, unknown>
}

export function channelToDraft(channel: NotificationChannelView): ChannelFormState {
  const fields = channelParamFields(channel.type)
  const knownKeys = new Set(fields.map((field) => field.key))
  const rawParams = asRecord(channel.params) ?? {}
  const params: Record<string, string> = {}
  const extraParams: Record<string, unknown> = {}
  for (const [key, value] of Object.entries(rawParams)) {
    if (!knownKeys.has(key)) extraParams[key] = value
  }
  for (const field of fields) {
    const value = rawParams[field.key]
    if (field.kind === 'select') {
      const allowed = field.options?.some((option) => option.value === value)
      params[field.key] = allowed
        ? String(value)
        : field.options?.[0]?.value ?? ''
      continue
    }
    params[field.key] =
      typeof value === 'string' ? value : typeof value === 'number' ? String(value) : ''
  }
  return {
    name: channel.name,
    type: channel.type,
    enabled: channel.enabled,
    params,
    timeoutSeconds: String(channel.timeoutSeconds),
    rateLimitPerMinute: String(channel.rateLimitPerMinute),
    followQuietHours: channel.followQuietHours,
    // 敏感凭据永不回填；编辑时留空由后端保持已存密文。
    credentials: emptyCredentials(),
    clearCredentials: false,
    extraParams,
  }
}

export function changeChannelType(
  draft: ChannelFormState,
  type: NotificationChannelType,
): ChannelFormState {
  return {
    ...draft,
    type,
    params: defaultChannelParams(type),
    credentials: emptyCredentials(),
    clearCredentials: false,
    extraParams: {},
  }
}

function parseInteger(raw: string): number | null {
  const text = raw.trim()
  if (!/^-?\d+$/.test(text)) return null
  const value = Number(text)
  return Number.isSafeInteger(value) ? value : null
}

function isHttpUrl(raw: string): boolean {
  try {
    const url = new URL(raw)
    return (url.protocol === 'http:' || url.protocol === 'https:') && url.hostname.length > 0
  } catch {
    return false
  }
}

function buildCredentialsPayload(
  fields: readonly ChannelCredentialField[],
  values: Record<CredentialFieldKey, string>,
): NotificationChannelCredentials | null {
  const credentials: NotificationChannelCredentials = {}
  let any = false
  for (const field of fields) {
    const value = values[field.key]
    if (value === '') continue
    any = true
    if (field.key === 'token') credentials.token = value
    else if (field.key === 'secret') credentials.secret = value
    else credentials.deviceKey = value
  }
  return any ? credentials : null
}

export function validateChannelDraft(
  draft: ChannelFormState,
  existing?: NotificationChannelView | null,
): ChannelBuildResult {
  const errors: ChannelFieldErrors = {}
  const name = draft.name.trim()
  if (name.length === 0 || Array.from(name).length > 100) {
    errors.name = t('notify.channel.error.name')
  }
  if (!CHANNEL_TYPES.includes(draft.type)) {
    errors.type = t('notify.channel.error.type')
  }

  const params: Record<string, unknown> = existing ? { ...draft.extraParams } : {}
  for (const field of channelParamFields(draft.type)) {
    const raw = (draft.params[field.key] ?? '').trim()
    if (field.kind === 'select') {
      const value =
        raw === '' && field.options && field.options.length > 0
          ? field.options[0].value
          : raw
      if (!field.options?.some((option) => option.value === value)) {
        errors[`params.${field.key}`] = t('notify.channel.error.select', {
          label: field.label,
        })
        continue
      }
      params[field.key] = value
      continue
    }
    if (raw === '') {
      if (field.required) {
        errors[`params.${field.key}`] = t('notify.channel.error.paramRequired', {
          label: field.label,
        })
      }
      continue
    }
    if (field.kind === 'url' && !isHttpUrl(raw)) {
      errors[`params.${field.key}`] = t('notify.channel.error.url', { label: field.label })
      continue
    }
    params[field.key] = raw
  }

  const timeoutSeconds = parseInteger(draft.timeoutSeconds)
  if (timeoutSeconds === null || timeoutSeconds < 1 || timeoutSeconds > 300) {
    errors.timeoutSeconds = t('notify.channel.error.timeout')
  }
  const rateLimitPerMinute = parseInteger(draft.rateLimitPerMinute)
  if (
    rateLimitPerMinute === null ||
    rateLimitPerMinute < 1 ||
    rateLimitPerMinute > 1000
  ) {
    errors.rateLimitPerMinute = t('notify.channel.error.rateLimit')
  }

  let credentialsPayload: NotificationChannelCredentials | null = null
  let clearCredentials = false
  if (draft.type !== 'windows_native') {
    const credFields = channelCredentialFields(draft.type)
    const values: Record<CredentialFieldKey, string> = {
      token: draft.credentials.token.trim(),
      secret: draft.credentials.secret.trim(),
      deviceKey: draft.credentials.deviceKey.trim(),
    }
    const anyEntered = credFields.some((field) => values[field.key] !== '')
    const hasStored = existing?.hasCredentials === true
    if (existing && draft.clearCredentials) {
      if (anyEntered) {
        errors.credentials = t('notify.channel.error.clearConflict')
      } else {
        clearCredentials = true
      }
    } else if (anyEntered || !hasStored) {
      for (const field of credFields) {
        if (field.requiredOnCreate && values[field.key] === '') {
          errors[`credentials.${field.key}`] = t('notify.channel.error.credentialRequired', {
            label: field.label,
          })
        }
      }
      if (!errors[`credentials.token`] && !errors[`credentials.secret`] && !errors[`credentials.deviceKey`]) {
        credentialsPayload = anyEntered ? buildCredentialsPayload(credFields, values) : null
      }
    }
  }

  if (Object.keys(errors).length > 0) return { ok: false, errors }

  const input: NotificationChannelInput = {
    name,
    type: draft.type,
    enabled: draft.enabled,
    params,
    timeoutSeconds: timeoutSeconds as number,
    rateLimitPerMinute: rateLimitPerMinute as number,
    followQuietHours: draft.followQuietHours,
  }
  if (credentialsPayload) input.credentials = credentialsPayload
  if (clearCredentials) input.clearCredentials = true
  return { ok: true, input }
}

/** 启停只翻转 enabled，保留其他设置与参数；不发送凭据字段以保持后端已存密文。 */
export function channelToggleInput(
  channel: NotificationChannelView,
  enabled: boolean,
): NotificationChannelInput {
  return {
    name: channel.name,
    type: channel.type,
    enabled,
    params: asRecord(channel.params) ?? {},
    timeoutSeconds: channel.timeoutSeconds,
    rateLimitPerMinute: channel.rateLimitPerMinute,
    followQuietHours: channel.followQuietHours,
  }
}

// ---------------------------------------------------------------------------
// 路由草稿与校验
// ---------------------------------------------------------------------------

export interface RouteFormState {
  name: string
  enabled: boolean
  sortOrder: string
  sourceScope: NotificationRouteSourceScope
  sourceRegistrationIds: string
  minLevel: NotificationLevel
  targetChannelIds: string[]
}

export type RouteFieldErrors = Record<string, string>

export type RouteBuildResult =
  | { ok: true; input: NotificationRouteInput }
  | { ok: false; errors: RouteFieldErrors }

export function emptyRouteDraft(): RouteFormState {
  return {
    name: '',
    enabled: true,
    sortOrder: '0',
    sourceScope: 'all',
    sourceRegistrationIds: '',
    minLevel: 'info',
    targetChannelIds: [],
  }
}

export function routeToDraft(route: NotificationRoute): RouteFormState {
  return {
    name: route.name,
    enabled: route.enabled,
    sortOrder: String(route.sortOrder),
    sourceScope: route.sourceScope,
    sourceRegistrationIds: route.sourceRegistrationIds.join('\n'),
    minLevel: route.minLevel,
    targetChannelIds: [...route.targetChannelIds],
  }
}

export function parseRegistrationIds(raw: string): string[] {
  const seen = new Set<string>()
  const ids: string[] = []
  for (const token of raw.split(/[\s,，]+/)) {
    const id = token.trim()
    if (id.length === 0 || seen.has(id)) continue
    seen.add(id)
    ids.push(id)
  }
  return ids
}

export function validateRouteDraft(form: RouteFormState): RouteBuildResult {
  const errors: RouteFieldErrors = {}
  const name = form.name.trim()
  if (name.length === 0 || Array.from(name).length > 100) {
    errors.name = t('notify.route.error.name')
  }
  const sortOrder = parseInteger(form.sortOrder)
  if (sortOrder === null) errors.sortOrder = t('notify.route.error.sortOrder')

  if (!ROUTE_SCOPES.includes(form.sourceScope)) {
    errors.sourceScope = t('notify.route.error.scope')
  }
  if (!NOTIFICATION_LEVELS.includes(form.minLevel)) {
    errors.minLevel = t('notify.route.error.level')
  }

  const sourceRegistrationIds =
    form.sourceScope === 'registrations' ? parseRegistrationIds(form.sourceRegistrationIds) : []
  if (form.sourceScope === 'registrations' && sourceRegistrationIds.length === 0) {
    errors.sourceRegistrationIds = t('notify.route.error.registrations')
  }

  const seenTargets = new Set<string>()
  const targetChannelIds: string[] = []
  for (const candidate of form.targetChannelIds) {
    const id = candidate.trim()
    if (id.length === 0 || seenTargets.has(id)) continue
    seenTargets.add(id)
    targetChannelIds.push(id)
  }
  if (targetChannelIds.length === 0) {
    errors.targetChannelIds = t('notify.route.error.targets')
  }

  if (Object.keys(errors).length > 0) return { ok: false, errors }
  return {
    ok: true,
    input: {
      name,
      enabled: form.enabled,
      sortOrder: sortOrder as number,
      sourceScope: form.sourceScope,
      sourceRegistrationIds,
      minLevel: form.minLevel,
      targetChannelIds,
    },
  }
}

export function routeToggleInput(route: NotificationRoute, enabled: boolean): NotificationRouteInput {
  return {
    name: route.name,
    enabled,
    sortOrder: route.sortOrder,
    sourceScope: route.sourceScope,
    sourceRegistrationIds: [...route.sourceRegistrationIds],
    minLevel: route.minLevel,
    targetChannelIds: [...route.targetChannelIds],
  }
}

// ---------------------------------------------------------------------------
// 免打扰
// ---------------------------------------------------------------------------

export interface QuietHoursFormState {
  enabled: boolean
  start: string
  end: string
  allowError: boolean
}

export type QuietHoursFieldErrors = Partial<Record<'start' | 'end', string>>

export type QuietHoursBuildResult =
  | { ok: true; quietHours: QuietHours }
  | { ok: false; errors: QuietHoursFieldErrors }

export function quietHoursToForm(quiet: QuietHours | null | undefined): QuietHoursFormState {
  return {
    enabled: quiet?.enabled === true,
    start:
      typeof quiet?.start === 'string' && quiet.start.length > 0
        ? quiet.start
        : QUIET_HOURS_DEFAULT_START,
    end:
      typeof quiet?.end === 'string' && quiet.end.length > 0
        ? quiet.end
        : QUIET_HOURS_DEFAULT_END,
    allowError: quiet?.allowError === true,
  }
}

const QUIET_TIME_PATTERN = /^([01]\d|2[0-3]):[0-5]\d$/

export function buildQuietHours(form: QuietHoursFormState): QuietHoursBuildResult {
  const errors: QuietHoursFieldErrors = {}
  const start = form.start.trim()
  const end = form.end.trim()
  if (!QUIET_TIME_PATTERN.test(start)) {
    errors.start = t('notify.quiet.error.start')
  }
  if (!QUIET_TIME_PATTERN.test(end)) {
    errors.end = t('notify.quiet.error.end')
  }
  if (!errors.start && !errors.end && start === end) {
    errors.end = t('notify.quiet.error.same')
  }
  if (Object.keys(errors).length > 0) return { ok: false, errors }
  return {
    ok: true,
    quietHours: { enabled: form.enabled, start, end, allowError: form.allowError },
  }
}

// ---------------------------------------------------------------------------
// 投递记录
// ---------------------------------------------------------------------------

export interface DeliveryFilterState {
  channelId: string
  status: '' | NotificationDeliveryStatus
}

export function emptyDeliveryFilter(): DeliveryFilterState {
  return { channelId: '', status: '' }
}

export function buildDeliveryQuery(
  filter: DeliveryFilterState,
  limit: number,
): NotificationDeliveryQuery {
  const query: NotificationDeliveryQuery = { limit }
  if (filter.channelId) query.channelId = filter.channelId
  if (filter.status) query.status = filter.status
  return query
}

/** 把返回记录并入各渠道最近一次投递缓存（同一渠道保留 id 更大的记录）。 */
export function mergeRecentDeliveries(
  current: Record<string, NotificationDeliveryRecord>,
  records: readonly NotificationDeliveryRecord[],
): Record<string, NotificationDeliveryRecord> {
  let next: Record<string, NotificationDeliveryRecord> | null = null
  for (const record of records) {
    const existing = (next ?? current)[record.channelId]
    if (existing && existing.id >= record.id) continue
    if (!next) next = { ...current }
    next[record.channelId] = record
  }
  return next ?? current
}
