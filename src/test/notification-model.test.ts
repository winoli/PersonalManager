import { describe, expect, it } from 'vitest'

import type {
  NotificationChannelView,
  NotificationDeliveryRecord,
  NotificationRoute,
} from '@/api/client'
import {
  CHANNEL_TYPES,
  DELIVERY_MAX_LIMIT,
  DELIVERY_PAGE_SIZE,
  NOTIFICATION_LEVELS,
  ROUTE_SCOPES,
  buildDeliveryQuery,
  buildQuietHours,
  channelCredentialFields,
  channelParamFields,
  channelToDraft,
  channelToggleInput,
  channelTypeLabel,
  changeChannelType,
  deliveryStatusLabel,
  deliveryStatusTone,
  emptyChannelDraft,
  emptyDeliveryFilter,
  emptyRouteDraft,
  mergeRecentDeliveries,
  notificationLevelLabel,
  parseRegistrationIds,
  quietHoursToForm,
  routeScopeLabel,
  routeToDraft,
  routeToggleInput,
  validateChannelDraft,
  validateRouteDraft,
} from '@/components/settings/notificationModel'

function existingWebhook(overrides: Partial<NotificationChannelView> = {}): NotificationChannelView {
  return {
    id: 'ch-web',
    name: '运维 Webhook',
    type: 'webhook',
    enabled: true,
    params: { url: 'https://hooks.example.test/ops' },
    timeoutSeconds: 10,
    rateLimitPerMinute: 20,
    followQuietHours: true,
    builtIn: false,
    hasCredentials: true,
    credentialsRedacted: true,
    createdAt: '2026-12-26T01:02:03.000Z',
    updatedAt: '2026-12-26T01:02:03.000Z',
    ...overrides,
  }
}

function existingRoute(overrides: Partial<NotificationRoute> = {}): NotificationRoute {
  return {
    id: 'route-1',
    name: '告警转发',
    enabled: true,
    sortOrder: 10,
    sourceScope: 'tasks',
    sourceRegistrationIds: [],
    minLevel: 'warning',
    targetChannelIds: ['ch-web'],
    builtIn: false,
    createdAt: '2026-12-26T01:02:03.000Z',
    updatedAt: '2026-12-26T01:02:03.000Z',
    ...overrides,
  }
}

function record(overrides: Partial<NotificationDeliveryRecord> = {}): NotificationDeliveryRecord {
  return {
    id: 1,
    channelId: 'ch-web',
    channelType: 'webhook',
    sourceKey: 'task:t1',
    level: 'error',
    title: '任务失败',
    status: 'failed',
    attempts: 1,
    httpStatus: 500,
    errorSummary: 'HTTP 500',
    startedAt: '2026-12-26T01:02:03.000Z',
    finishedAt: '2026-12-26T01:02:04.000Z',
    durationMs: 1000,
    ...overrides,
  }
}

describe('通知模型 · 标签与常量', () => {
  it('覆盖六种渠道类型、五种路由来源、三种级别与五种投递状态', () => {
    expect(CHANNEL_TYPES).toEqual([
      'windows_native',
      'webhook',
      'onebot_v11',
      'bark',
      'feishu_bot',
      'dingtalk_bot',
    ])
    expect(CHANNEL_TYPES.map(channelTypeLabel)).toEqual([
      'Windows 桌面通知',
      '通用 Webhook（HTTP POST JSON）',
      'OneBot v11 QQ',
      'Bark',
      '飞书自定义机器人',
      '钉钉自定义机器人',
    ])
    expect(ROUTE_SCOPES).toEqual(['all', 'tasks', 'services', 'gateway_system', 'registrations'])
    expect(ROUTE_SCOPES.map(routeScopeLabel)).toEqual([
      '全部来源',
      '全部任务',
      '全部服务',
      '网关与系统告警',
      '指定登记项',
    ])
    expect(NOTIFICATION_LEVELS).toEqual(['info', 'warning', 'error'])
    expect(NOTIFICATION_LEVELS.map(notificationLevelLabel)).toEqual([
      '信息（info）',
      '警告及以上（warning）',
      '仅错误（error）',
    ])
    expect(deliveryStatusLabel('delivered')).toBe('已送达')
    expect(deliveryStatusLabel('failed')).toBe('失败')
    expect(deliveryStatusLabel('rate_limited')).toBe('已限流')
    expect(deliveryStatusLabel('suppressed_quiet_hours')).toBe('免打扰静默')
    expect(deliveryStatusLabel('skipped')).toBe('已跳过')
    expect(deliveryStatusLabel('future_status')).toBe('future_status')
    expect(deliveryStatusTone('delivered')).toBe('success')
    expect(deliveryStatusTone('failed')).toBe('error')
    expect(deliveryStatusTone('rate_limited')).toBe('warning')
    expect(deliveryStatusTone('suppressed_quiet_hours')).toBe('info')
    expect(deliveryStatusTone('skipped')).toBe('neutral')
    expect(DELIVERY_PAGE_SIZE).toBe(50)
    expect(DELIVERY_MAX_LIMIT).toBe(200)
  })

  it('各渠道类型的参数与凭据字段严格匹配后端校验', () => {
    expect(channelParamFields('windows_native')).toEqual([])
    expect(channelParamFields('webhook').map((field) => [field.key, field.required])).toEqual([
      ['url', true],
    ])
    expect(channelParamFields('onebot_v11').map((field) => [field.key, field.required])).toEqual([
      ['baseUrl', true],
      ['targetType', true],
      ['targetId', true],
    ])
    expect(channelParamFields('bark').map((field) => [field.key, field.required])).toEqual([
      ['serverUrl', false],
    ])
    expect(channelParamFields('feishu_bot').map((field) => [field.key, field.required])).toEqual([
      ['baseUrl', false],
    ])
    expect(channelParamFields('dingtalk_bot').map((field) => [field.key, field.required])).toEqual([
      ['baseUrl', false],
    ])
    const targetType = channelParamFields('onebot_v11').find((field) => field.key === 'targetType')
    expect(targetType?.kind).toBe('select')
    expect(targetType?.options?.map((option) => option.value)).toEqual(['private', 'group'])

    expect(channelCredentialFields('windows_native')).toEqual([])
    expect(
      channelCredentialFields('webhook').map((field) => [field.key, field.requiredOnCreate]),
    ).toEqual([
      ['token', false],
      ['secret', false],
    ])
    expect(
      channelCredentialFields('onebot_v11').map((field) => [field.key, field.requiredOnCreate]),
    ).toEqual([['token', false]])
    expect(
      channelCredentialFields('bark').map((field) => [field.key, field.requiredOnCreate]),
    ).toEqual([['deviceKey', true]])
    expect(
      channelCredentialFields('feishu_bot').map((field) => [field.key, field.requiredOnCreate]),
    ).toEqual([
      ['token', true],
      ['secret', false],
    ])
    expect(
      channelCredentialFields('dingtalk_bot').map((field) => [field.key, field.requiredOnCreate]),
    ).toEqual([
      ['token', true],
      ['secret', false],
    ])
  })
})

describe('通知模型 · 渠道表单', () => {
  it('空草稿与回填：参数回填、敏感凭据永不回填、保留未知非敏感参数', () => {
    expect(emptyChannelDraft('webhook')).toEqual({
      name: '',
      type: 'webhook',
      enabled: true,
      params: { url: '' },
      timeoutSeconds: '10',
      rateLimitPerMinute: '20',
      followQuietHours: true,
      credentials: { token: '', secret: '', deviceKey: '' },
      clearCredentials: false,
      extraParams: {},
    })
    expect(emptyChannelDraft('onebot_v11').params).toEqual({
      baseUrl: '',
      targetType: 'private',
      targetId: '',
    })

    const draft = channelToDraft(
      existingWebhook({
        params: {
          url: 'https://hooks.example.test/ops',
          customHeader: 'x-trace',
          nested: { keep: true },
        },
      }),
    )
    expect(draft).toMatchObject({
      name: '运维 Webhook',
      type: 'webhook',
      enabled: true,
      params: { url: 'https://hooks.example.test/ops' },
      timeoutSeconds: '10',
      rateLimitPerMinute: '20',
      followQuietHours: true,
      credentials: { token: '', secret: '', deviceKey: '' },
      clearCredentials: false,
    })
    expect(draft.extraParams).toEqual({
      customHeader: 'x-trace',
      nested: { keep: true },
    })

    const switched = changeChannelType(draft, 'onebot_v11')
    expect(switched).toMatchObject({
      name: '运维 Webhook',
      type: 'onebot_v11',
      params: { baseUrl: '', targetType: 'private', targetId: '' },
      credentials: { token: '', secret: '', deviceKey: '' },
      clearCredentials: false,
      extraParams: {},
    })
  })

  it('Webhook：校验名称、URL、超时、限流并构造只含已声明参数的输入', () => {
    const base = {
      ...emptyChannelDraft('webhook'),
      name: '  ',
      params: { url: 'not-a-url' },
      timeoutSeconds: '0',
      rateLimitPerMinute: '1001',
    }
    const bad = validateChannelDraft(base)
    expect(bad.ok).toBe(false)
    if (!bad.ok) {
      expect(bad.errors.name).toBe('渠道名称需为 1–100 个字符。')
      expect(bad.errors['params.url']).toBe('请求地址（URL）必须是有效的 http(s) URL。')
      expect(bad.errors.timeoutSeconds).toBe('请求超时必须为 1–300 之间的整数秒。')
      expect(bad.errors.rateLimitPerMinute).toBe(
        '每分钟最大发送条数必须为 1–1000 之间的整数。',
      )
    }

    expect(
      validateChannelDraft({ ...emptyChannelDraft('webhook'), name: 'x', params: { url: '' } }),
    ).toMatchObject({ ok: false, errors: { 'params.url': '请填写请求地址（URL）。' } })
    expect(
      validateChannelDraft({
        ...emptyChannelDraft('webhook'),
        name: 'x',
        params: { url: 'ftp://hooks.example.test/x' },
      }).ok,
    ).toBe(false)

    const valid = validateChannelDraft({
      ...emptyChannelDraft('webhook'),
      name: ' 运维告警 ',
      enabled: true,
      params: { url: ' https://hooks.example.test/alert ' },
      timeoutSeconds: '15',
      rateLimitPerMinute: '40',
      followQuietHours: false,
      credentials: { token: ' tok ', secret: '', deviceKey: '' },
    })
    expect(valid).toEqual({
      ok: true,
      input: {
        name: '运维告警',
        type: 'webhook',
        enabled: true,
        params: { url: 'https://hooks.example.test/alert' },
        credentials: { token: 'tok' },
        timeoutSeconds: 15,
        rateLimitPerMinute: 40,
        followQuietHours: false,
      },
    })

    // Webhook 的 token/secret 都是选填；都留空时不携带 credentials。
    const noCreds = validateChannelDraft({
      ...emptyChannelDraft('webhook'),
      name: '只发通知',
      params: { url: 'http://127.0.0.1:8080/hook' },
    })
    expect(noCreds.ok).toBe(true)
    if (noCreds.ok) {
      expect(noCreds.input).not.toHaveProperty('credentials')
      expect(noCreds.input).not.toHaveProperty('clearCredentials')
    }
  })

  it('OneBot / Bark / 飞书 / 钉钉：参数缺省与必填凭据按类型校验', () => {
    const onebot = validateChannelDraft({
      ...emptyChannelDraft('onebot_v11'),
      name: 'QQ 群机器人',
      params: {
        baseUrl: 'http://127.0.0.1:3000',
        targetType: 'group',
        targetId: ' 123456 ',
      },
      credentials: { token: ' access-token ', secret: '', deviceKey: '' },
    })
    expect(onebot).toEqual({
      ok: true,
      input: {
        name: 'QQ 群机器人',
        type: 'onebot_v11',
        enabled: true,
        params: { baseUrl: 'http://127.0.0.1:3000', targetType: 'group', targetId: '123456' },
        credentials: { token: 'access-token' },
        timeoutSeconds: 10,
        rateLimitPerMinute: 20,
        followQuietHours: true,
      },
    })
    expect(
      validateChannelDraft({
        ...emptyChannelDraft('onebot_v11'),
        name: 'QQ',
        params: { baseUrl: 'http://127.0.0.1:3000', targetType: 'private', targetId: '' },
      }),
    ).toMatchObject({ ok: false, errors: { 'params.targetId': '请填写目标 ID。' } })
    expect(
      validateChannelDraft({
        ...emptyChannelDraft('onebot_v11'),
        name: 'QQ',
        params: { baseUrl: 'http://127.0.0.1:3000', targetType: 'channel', targetId: '1' },
      }),
    ).toMatchObject({ ok: false, errors: { 'params.targetType': '请选择有效的目标类型。' } })

    // Bark 必须提供 deviceKey（创建时）；serverUrl 留空则省略以使用后端默认值。
    expect(
      validateChannelDraft({ ...emptyChannelDraft('bark'), name: '我的手机' }),
    ).toMatchObject({
      ok: false,
      errors: { 'credentials.deviceKey': '请填写设备 Key（Device Key）。' },
    })
    const bark = validateChannelDraft({
      ...emptyChannelDraft('bark'),
      name: '我的手机',
      params: { serverUrl: ' https://bark.example.test ' },
      credentials: { token: '', secret: '', deviceKey: ' device-key-1 ' },
    })
    expect(bark).toEqual({
      ok: true,
      input: {
        name: '我的手机',
        type: 'bark',
        enabled: true,
        params: { serverUrl: 'https://bark.example.test' },
        credentials: { deviceKey: 'device-key-1' },
        timeoutSeconds: 10,
        rateLimitPerMinute: 20,
        followQuietHours: true,
      },
    })
    const barkDefault = validateChannelDraft({
      ...emptyChannelDraft('bark'),
      name: '我的手机',
      params: { serverUrl: '' },
      credentials: { token: '', secret: '', deviceKey: 'dk' },
    })
    expect(barkDefault.ok).toBe(true)
    if (barkDefault.ok) expect(barkDefault.input.params).toEqual({})

    expect(
      validateChannelDraft({ ...emptyChannelDraft('feishu_bot'), name: '飞书' }),
    ).toMatchObject({
      ok: false,
      errors: { 'credentials.token': '请填写Webhook Token。' },
    })
    const feishu = validateChannelDraft({
      ...emptyChannelDraft('feishu_bot'),
      name: '飞书',
      params: { baseUrl: '' },
      credentials: { token: 'hook-token', secret: 'sign-secret', deviceKey: '' },
    })
    expect(feishu).toEqual({
      ok: true,
      input: {
        name: '飞书',
        type: 'feishu_bot',
        enabled: true,
        params: {},
        credentials: { token: 'hook-token', secret: 'sign-secret' },
        timeoutSeconds: 10,
        rateLimitPerMinute: 20,
        followQuietHours: true,
      },
    })
    expect(
      validateChannelDraft({ ...emptyChannelDraft('dingtalk_bot'), name: '钉钉' }),
    ).toMatchObject({
      ok: false,
      errors: { 'credentials.token': '请填写机器人 Access Token。' },
    })
    const ding = validateChannelDraft({
      ...emptyChannelDraft('dingtalk_bot'),
      name: '钉钉',
      params: { baseUrl: 'https://oapi.dingtalk.com' },
      credentials: { token: 'access', secret: '', deviceKey: '' },
    })
    expect(ding.ok).toBe(true)
    if (ding.ok) {
      expect(ding.input.params).toEqual({ baseUrl: 'https://oapi.dingtalk.com' })
      expect(ding.input.credentials).toEqual({ token: 'access' })
    }
  })

  it('Windows 内置渠道：不渲染参数与凭据，构造输入时不夹带任何凭据', () => {
    const draft = {
      ...emptyChannelDraft('windows_native'),
      name: '桌面通知',
      enabled: false,
      followQuietHours: true,
      credentials: { token: 'ignored', secret: '', deviceKey: '' },
      clearCredentials: true,
    }
    const result = validateChannelDraft(draft)
    expect(result).toEqual({
      ok: true,
      input: {
        name: '桌面通知',
        type: 'windows_native',
        enabled: false,
        params: {},
        timeoutSeconds: 10,
        rateLimitPerMinute: 20,
        followQuietHours: true,
      },
    })
    expect(result.ok && result.input).not.toHaveProperty('credentials')
    expect(result.ok && result.input).not.toHaveProperty('clearCredentials')
    expect(
      validateChannelDraft({ ...emptyChannelDraft('windows_native'), name: '桌面通知' }).ok,
    ).toBe(true)

    expect(
      validateChannelDraft({
        ...emptyChannelDraft('windows_native'),
        name: 'x'.repeat(101),
      }),
    ).toMatchObject({ ok: false, errors: { name: '渠道名称需为 1–100 个字符。' } })
    expect(
      validateChannelDraft({
        ...emptyChannelDraft('windows_native'),
        name: '桌面通知',
        timeoutSeconds: '301',
        rateLimitPerMinute: '1.5',
      }),
    ).toMatchObject({
      ok: false,
      errors: {
        timeoutSeconds: '请求超时必须为 1–300 之间的整数秒。',
        rateLimitPerMinute: '每分钟最大发送条数必须为 1–1000 之间的整数。',
      },
    })
  })

  it('编辑外部渠道：凭据留空保持原值；填写新凭据才提交；清除与填写互斥', () => {
    const existing = existingWebhook({
      params: { url: 'https://hooks.example.test/ops', custom: 'keep' },
      timeoutSeconds: 12,
      rateLimitPerMinute: 25,
      followQuietHours: false,
    })
    const draft = channelToDraft(existing)
    const kept = validateChannelDraft({ ...draft, name: '新名称' }, existing)
    expect(kept).toEqual({
      ok: true,
      input: {
        name: '新名称',
        type: 'webhook',
        enabled: true,
        params: { url: 'https://hooks.example.test/ops', custom: 'keep' },
        timeoutSeconds: 12,
        rateLimitPerMinute: 25,
        followQuietHours: false,
      },
    })
    expect(kept.ok && kept.input).not.toHaveProperty('credentials')
    expect(kept.ok && kept.input).not.toHaveProperty('clearCredentials')

    const updated = validateChannelDraft(
      {
        ...draft,
        credentials: { token: 'new-token', secret: '', deviceKey: '' },
      },
      existing,
    )
    expect(updated.ok).toBe(true)
    if (updated.ok) {
      expect(updated.input.credentials).toEqual({ token: 'new-token' })
      expect(updated.input).not.toHaveProperty('clearCredentials')
    }

    const cleared = validateChannelDraft({ ...draft, clearCredentials: true }, existing)
    expect(cleared.ok).toBe(true)
    if (cleared.ok) {
      expect(cleared.input.clearCredentials).toBe(true)
      expect(cleared.input).not.toHaveProperty('credentials')
    }

    expect(
      validateChannelDraft(
        {
          ...draft,
          clearCredentials: true,
          credentials: { token: 'new-token', secret: '', deviceKey: '' },
        },
        existing,
      ),
    ).toMatchObject({
      ok: false,
      errors: { credentials: '不能同时清除已存凭据并填写新凭据。' },
    })

    // 飞书替换凭据时，必填 token 不能被留空，否则后端会整组替换丢失 token。
    const feishuExisting = existingWebhook({
      id: 'ch-fs',
      type: 'feishu_bot',
      params: { baseUrl: 'https://open.feishu.cn' },
      hasCredentials: true,
    })
    const feishuDraft = channelToDraft(feishuExisting)
    expect(validateChannelDraft(feishuDraft, feishuExisting).ok).toBe(true)
    expect(
      validateChannelDraft(
        { ...feishuDraft, credentials: { token: '', secret: 'new-secret', deviceKey: '' } },
        feishuExisting,
      ),
    ).toMatchObject({ ok: false, errors: { 'credentials.token': '请填写Webhook Token。' } })
  })

  it('启停输入只翻转 enabled，保留参数与设置且不发送凭据', () => {
    const existing = existingWebhook({ enabled: true, hasCredentials: true })
    expect(channelToggleInput(existing, false)).toEqual({
      name: '运维 Webhook',
      type: 'webhook',
      enabled: false,
      params: { url: 'https://hooks.example.test/ops' },
      timeoutSeconds: 10,
      rateLimitPerMinute: 20,
      followQuietHours: true,
    })
    expect(channelToggleInput(existing, true)).not.toHaveProperty('credentials')
    expect(channelToggleInput(existing, true)).not.toHaveProperty('clearCredentials')
  })
})

describe('通知模型 · 路由规则', () => {
  it('草稿回填、登记项解析与校验', () => {
    expect(emptyRouteDraft()).toEqual({
      name: '',
      enabled: true,
      sortOrder: '0',
      sourceScope: 'all',
      sourceRegistrationIds: '',
      minLevel: 'info',
      targetChannelIds: [],
    })
    expect(parseRegistrationIds(' t1, svc-1\n\nt1，p-1\tp-2 ')).toEqual(['t1', 'svc-1', 'p-1', 'p-2'])

    const draft = routeToDraft(
      existingRoute({
        sourceScope: 'registrations',
        sourceRegistrationIds: ['t1', 'svc-1'],
        sortOrder: 10,
        minLevel: 'warning',
        targetChannelIds: ['ch-web', 'windows_native'],
      }),
    )
    expect(draft).toEqual({
      name: '告警转发',
      enabled: true,
      sortOrder: '10',
      sourceScope: 'registrations',
      sourceRegistrationIds: 't1\nsvc-1',
      minLevel: 'warning',
      targetChannelIds: ['ch-web', 'windows_native'],
    })

    const bad = validateRouteDraft({
      name: ' ',
      enabled: true,
      sortOrder: '1.5',
      sourceScope: 'registrations',
      sourceRegistrationIds: ' , \n ',
      minLevel: 'warning',
      targetChannelIds: [],
    })
    expect(bad.ok).toBe(false)
    if (!bad.ok) {
      expect(bad.errors.name).toBe('规则名称需为 1–100 个字符。')
      expect(bad.errors.sortOrder).toBe('排序权重必须为整数。')
      expect(bad.errors.sourceRegistrationIds).toBe(
        '指定登记项来源时，至少填写一个登记项 ID。',
      )
      expect(bad.errors.targetChannelIds).toBe('请至少选择一个目标渠道。')
    }
    expect(
      validateRouteDraft({
        ...emptyRouteDraft(),
        name: 'x',
        targetChannelIds: ['ch-web'],
        sourceScope: 'nope' as never,
      }),
    ).toMatchObject({ ok: false, errors: { sourceScope: '请选择有效的事件来源范围。' } })
    expect(
      validateRouteDraft({
        ...emptyRouteDraft(),
        name: 'x',
        targetChannelIds: ['ch-web'],
        minLevel: 'debug' as never,
      }),
    ).toMatchObject({ ok: false, errors: { minLevel: '请选择有效的最低通知级别。' } })
  })

  it('合法路由输入：去重、trim、非 registrations 时清空登记项列表', () => {
    const valid = validateRouteDraft({
      name: ' 告警转发 ',
      enabled: false,
      sortOrder: '10',
      sourceScope: 'registrations',
      sourceRegistrationIds: 't1, svc-1\nt1',
      minLevel: 'error',
      targetChannelIds: ['ch-web', ' ch-web ', 'windows_native'],
    })
    expect(valid).toEqual({
      ok: true,
      input: {
        name: '告警转发',
        enabled: false,
        sortOrder: 10,
        sourceScope: 'registrations',
        sourceRegistrationIds: ['t1', 'svc-1'],
        minLevel: 'error',
        targetChannelIds: ['ch-web', 'windows_native'],
      },
    })
    const tasks = validateRouteDraft({
      name: '任务',
      enabled: true,
      sortOrder: '-5',
      sourceScope: 'tasks',
      sourceRegistrationIds: 'stale-id',
      minLevel: 'info',
      targetChannelIds: ['ch-web'],
    })
    expect(tasks).toEqual({
      ok: true,
      input: {
        name: '任务',
        enabled: true,
        sortOrder: -5,
        sourceScope: 'tasks',
        sourceRegistrationIds: [],
        minLevel: 'info',
        targetChannelIds: ['ch-web'],
      },
    })
  })

  it('启停输入完整保留路由字段', () => {
    const existing = existingRoute({ sourceScope: 'registrations', sourceRegistrationIds: ['t1'] })
    expect(routeToggleInput(existing, false)).toEqual({
      name: '告警转发',
      enabled: false,
      sortOrder: 10,
      sourceScope: 'registrations',
      sourceRegistrationIds: ['t1'],
      minLevel: 'warning',
      targetChannelIds: ['ch-web'],
    })
  })
})

describe('通知模型 · 免打扰与投递查询', () => {
  it('免打扰表单：默认值、HH:MM 与相同时间校验、保存载荷', () => {
    expect(quietHoursToForm(null)).toEqual({
      enabled: false,
      start: '22:00',
      end: '07:00',
      allowError: false,
    })
    expect(
      quietHoursToForm({ enabled: true, start: '23:15', end: '06:45', allowError: true }),
    ).toEqual({
      enabled: true,
      start: '23:15',
      end: '06:45',
      allowError: true,
    })

    for (const bad of ['', '7:00', '24:00', '22:60', '22:00:00', 'abc']) {
      const result = buildQuietHours({ enabled: true, start: bad, end: '07:00', allowError: false })
      expect(result.ok).toBe(false)
      if (!result.ok) expect(result.errors.start).toBe('开始时间格式应为 HH:MM（00:00–23:59）。')
    }
    expect(
      buildQuietHours({ enabled: false, start: '22:00', end: '25:00', allowError: false }),
    ).toMatchObject({
      ok: false,
      errors: { end: '结束时间格式应为 HH:MM（00:00–23:59）。' },
    })
    expect(
      buildQuietHours({ enabled: true, start: '07:00', end: '07:00', allowError: false }),
    ).toMatchObject({
      ok: false,
      errors: { end: '开始时间与结束时间不能相同。' },
    })
    expect(
      buildQuietHours({ enabled: true, start: '22:00', end: '07:00', allowError: true }),
    ).toEqual({
      ok: true,
      quietHours: { enabled: true, start: '22:00', end: '07:00', allowError: true },
    })
    expect(
      buildQuietHours({ enabled: false, start: '22:00', end: '07:00', allowError: false }),
    ).toEqual({
      ok: true,
      quietHours: { enabled: false, start: '22:00', end: '07:00', allowError: false },
    })
  })

  it('投递查询构造与最近投递合并', () => {
    expect(emptyDeliveryFilter()).toEqual({ channelId: '', status: '' })
    expect(buildDeliveryQuery(emptyDeliveryFilter(), 50)).toEqual({ limit: 50 })
    expect(
      buildDeliveryQuery({ channelId: 'ch-web', status: 'failed' }, 100),
    ).toEqual({ channelId: 'ch-web', status: 'failed', limit: 100 })

    const current: Record<string, NotificationDeliveryRecord> = {
      'ch-web': record({ id: 5, channelId: 'ch-web' }),
    }
    const merged = mergeRecentDeliveries(current, [
      record({ id: 4, channelId: 'ch-web' }),
      record({ id: 7, channelId: 'ch-native', channelType: 'windows_native', status: 'delivered' }),
      record({ id: 6, channelId: 'ch-web', status: 'delivered' }),
    ])
    expect(merged['ch-web'].id).toBe(6)
    expect(merged['ch-native'].id).toBe(7)
    expect(current['ch-web'].id).toBe(5)
  })
})
