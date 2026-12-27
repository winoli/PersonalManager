import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type {
  NotificationChannelInput,
  NotificationChannelView,
  NotificationDeliveryQuery,
  NotificationDeliveryRecord,
  NotificationRoute,
  NotificationRouteInput,
  NotificationTestResult,
  QuietHours,
} from '@/api/client'
import type { PagesPort } from '@/components/pages/port'
import type { ShellPort } from '@/components/shell/contracts'
import { SAMPLE_TIME, navSnapshot, pagesPort, renderApp } from './helpers'

function quiet(overrides: Partial<QuietHours> = {}): QuietHours {
  return { enabled: false, start: '22:00', end: '07:00', allowError: false, ...overrides }
}

function channelView(
  overrides: Partial<NotificationChannelView> = {},
): NotificationChannelView {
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
    hasCredentials: false,
    credentialsRedacted: true,
    createdAt: SAMPLE_TIME,
    updatedAt: SAMPLE_TIME,
    ...overrides,
  }
}

function windowsChannel(
  overrides: Partial<NotificationChannelView> = {},
): NotificationChannelView {
  return channelView({
    id: 'windows_native',
    name: '桌面通知',
    type: 'windows_native',
    params: {},
    builtIn: true,
    hasCredentials: false,
    followQuietHours: true,
    ...overrides,
  })
}

function routeView(overrides: Partial<NotificationRoute> = {}): NotificationRoute {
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
    createdAt: SAMPLE_TIME,
    updatedAt: SAMPLE_TIME,
    ...overrides,
  }
}

function deliveryRecord(
  overrides: Partial<NotificationDeliveryRecord> = {},
): NotificationDeliveryRecord {
  return {
    id: 1,
    channelId: 'ch-web',
    channelType: 'webhook',
    sourceKey: 'task:t1',
    level: 'error',
    title: '任务失败通知',
    status: 'failed',
    attempts: 2,
    httpStatus: 503,
    errorSummary: 'HTTP 503 upstream unavailable',
    startedAt: SAMPLE_TIME,
    finishedAt: '2026-12-26T01:02:04.000Z',
    durationMs: 1200,
    ...overrides,
  }
}

function testResult(overrides: Partial<NotificationTestResult> = {}): NotificationTestResult {
  return {
    ok: true,
    status: 'delivered',
    attempts: 1,
    httpStatus: 200,
    errorSummary: null,
    deliveryId: 9,
    channelId: 'ch-web',
    ...overrides,
  }
}

function renderNotifications(overrides: Partial<PagesPort> = {}) {
  const port = pagesPort({
    listNotificationChannels: vi.fn().mockResolvedValue([]),
    listNotificationRoutes: vi.fn().mockResolvedValue([]),
    getNotificationDeliveries: vi.fn().mockResolvedValue([]),
    getQuietHours: vi.fn().mockResolvedValue(quiet()),
    ...overrides,
  })
  renderApp(
    { loadNavigation: vi.fn().mockResolvedValue(navSnapshot()) } as ShellPort,
    '/settings',
    { pagesPort: port },
  )
  return port
}

describe('设置页 · 通知渠道', () => {
  it('未接入数据端口时说明暂时不可用，不显示任何渠道控件', async () => {
    renderApp(
      { loadNavigation: vi.fn().mockResolvedValue(navSnapshot()) } as ShellPort,
      '/settings',
      { pagesPort: null },
    )
    expect(await screen.findByRole('heading', { level: 2, name: '通知' })).toBeInTheDocument()
    expect(
      screen.getByText('未接入后端，暂时无法读取或修改通知设置。'),
    ).toBeInTheDocument()
    expect(screen.queryByRole('region', { name: '通知渠道' })).toBeNull()
  })

  it('展示渠道类型、启停、凭据脱敏、免打扰与最近投递徽标；内置渠道不可删除', async () => {
    const channels = [
      windowsChannel(),
      channelView({
        id: 'ch-web',
        name: '运维 Webhook',
        hasCredentials: true,
        followQuietHours: false,
        timeoutSeconds: 12,
        rateLimitPerMinute: 30,
      }),
    ]
    const deliveries = [
      deliveryRecord({ id: 2, channelId: 'ch-web', status: 'failed' }),
      deliveryRecord({
        id: 1,
        channelId: 'windows_native',
        channelType: 'windows_native',
        title: '桌面通知',
        status: 'delivered',
        attempts: 0,
        httpStatus: null,
        errorSummary: null,
      }),
    ]
    const listNotificationChannels = vi.fn().mockResolvedValue(channels)
    const getNotificationDeliveries = vi.fn().mockResolvedValue(deliveries)
    renderNotifications({ listNotificationChannels, getNotificationDeliveries })

    const region = await screen.findByRole('region', { name: '通知渠道' })
    expect(await within(region).findByText('运维 Webhook')).toBeInTheDocument()
    expect(listNotificationChannels).toHaveBeenCalledTimes(1)
    expect(getNotificationDeliveries).toHaveBeenCalledWith({ limit: 50 })

    const webhook = within(region).getByRole('article', { name: '运维 Webhook' })
    expect(within(webhook).getByText('通用 Webhook（HTTP POST JSON）')).toBeInTheDocument()
    expect(within(webhook).getByText('已启用')).toBeInTheDocument()
    expect(within(webhook).getByText('凭据已配置')).toBeInTheDocument()
    expect(within(webhook).getByText('不遵循免打扰')).toBeInTheDocument()
    expect(webhook).toHaveTextContent('超时 12 秒')
    expect(webhook).toHaveTextContent('每分钟最多 30 条')
    await waitFor(() =>
      expect(within(webhook).getByText('最近投递：失败')).toBeInTheDocument(),
    )
    expect(within(webhook).getByRole('button', { name: '删除' })).toBeEnabled()

    const native = within(region).getByRole('article', { name: '桌面通知' })
    expect(within(native).getByText('Windows 桌面通知')).toBeInTheDocument()
    expect(within(native).getByText('内置')).toBeInTheDocument()
    expect(within(native).getByText('未配置凭据')).toBeInTheDocument()
    expect(within(native).getByText('遵循免打扰')).toBeInTheDocument()
    expect(within(native).getByText('最近投递：已送达')).toBeInTheDocument()
    expect(within(native).getByText(/系统权限/)).toBeInTheDocument()
    const nativeDelete = within(native).getByRole('button', { name: '删除' })
    expect(nativeDelete).toBeDisabled()
    expect(nativeDelete).toHaveAccessibleDescription('内置渠道不可删除')
  })

  it('新建渠道：按类型渲染参数与凭据；本地校验不通过不提交；成功后真实创建并回读列表', async () => {
    const initial = [windowsChannel()]
    let channels = initial
    const listNotificationChannels = vi.fn(async () => channels)
    const createNotificationChannel = vi.fn(
      async (input: NotificationChannelInput): Promise<NotificationChannelView> => {
        const created = channelView({
          id: 'ch-new',
          name: input.name,
          type: input.type,
          enabled: input.enabled ?? true,
          params: input.params ?? {},
          timeoutSeconds: input.timeoutSeconds ?? 10,
          rateLimitPerMinute: input.rateLimitPerMinute ?? 20,
          followQuietHours: input.followQuietHours ?? true,
          hasCredentials: Boolean(
            input.credentials && Object.keys(input.credentials).length > 0,
          ),
        })
        channels = [...channels, created]
        return created
      },
    )
    renderNotifications({ listNotificationChannels, createNotificationChannel })

    const region = await screen.findByRole('region', { name: '通知渠道' })
    await within(region).findByText('桌面通知')
    fireEvent.click(within(region).getByRole('button', { name: '新建渠道' }))
    const form = within(region).getByRole('form', { name: '新建通知渠道' })
    const typeSelect = within(form).getByLabelText('渠道类型') as HTMLSelectElement
    expect(Array.from(typeSelect.options).map((option) => option.textContent)).toEqual([
      'Windows 桌面通知',
      '通用 Webhook（HTTP POST JSON）',
      'OneBot v11 QQ',
      'Bark',
      '飞书自定义机器人',
      '钉钉自定义机器人',
    ])
    expect(typeSelect.value).toBe('webhook')
    expect(within(form).getByLabelText('请求地址（URL）')).toBeInTheDocument()
    expect(within(form).getByLabelText('Token（Bearer，可选）')).toHaveAttribute(
      'type',
      'password',
    )

    fireEvent.click(within(form).getByRole('button', { name: '保存渠道' }))
    expect(await within(form).findByText('渠道名称需为 1–100 个字符。')).toBeInTheDocument()
    expect(within(form).getByText('请填写请求地址（URL）。')).toBeInTheDocument()
    expect(createNotificationChannel).not.toHaveBeenCalled()

    fireEvent.change(within(form).getByLabelText('渠道名称'), { target: { value: '运维告警' } })
    fireEvent.change(within(form).getByLabelText('请求地址（URL）'), {
      target: { value: 'https://hooks.example.test/alert' },
    })
    fireEvent.change(within(form).getByLabelText('Token（Bearer，可选）'), {
      target: { value: 'tok-secret-value' },
    })
    fireEvent.change(within(form).getByLabelText('签名 Secret（可选）'), {
      target: { value: 'sec-secret-value' },
    })
    fireEvent.change(within(form).getByLabelText('请求超时（秒）'), { target: { value: '15' } })
    fireEvent.change(within(form).getByLabelText('每分钟最大发送条数'), {
      target: { value: '40' },
    })
    fireEvent.click(within(form).getByLabelText('遵循全局免打扰'))
    fireEvent.click(within(form).getByRole('button', { name: '保存渠道' }))

    await waitFor(() => expect(createNotificationChannel).toHaveBeenCalledTimes(1))
    expect(createNotificationChannel).toHaveBeenCalledWith({
      name: '运维告警',
      type: 'webhook',
      enabled: true,
      params: { url: 'https://hooks.example.test/alert' },
      credentials: { token: 'tok-secret-value', secret: 'sec-secret-value' },
      timeoutSeconds: 15,
      rateLimitPerMinute: 40,
      followQuietHours: false,
    })
    await waitFor(() => expect(listNotificationChannels).toHaveBeenCalledTimes(2))
    expect(await within(region).findByText('通知渠道已保存。')).toBeInTheDocument()
    expect(within(region).getByRole('article', { name: '运维告警' })).toBeInTheDocument()
    expect(within(region).queryByRole('form', { name: '新建通知渠道' })).toBeNull()
    expect(document.body.innerHTML).not.toContain('tok-secret-value')
    expect(document.body.innerHTML).not.toContain('sec-secret-value')
  })

  it('切换渠道类型时渲染对应的参数与凭据字段', async () => {
    renderNotifications()
    const region = await screen.findByRole('region', { name: '通知渠道' })
    await waitFor(() =>
      expect(screen.getByRole('button', { name: '新建渠道' })).toBeEnabled(),
    )
    fireEvent.click(within(region).getByRole('button', { name: '新建渠道' }))
    const form = within(region).getByRole('form', { name: '新建通知渠道' })
    const type = within(form).getByLabelText('渠道类型')

    fireEvent.change(type, { target: { value: 'onebot_v11' } })
    expect(within(form).getByLabelText('服务地址（Base URL）')).toBeInTheDocument()
    expect(within(form).getByLabelText('目标类型')).toBeInTheDocument()
    expect(within(form).getByLabelText('目标 ID')).toBeInTheDocument()
    expect(within(form).getByLabelText('Access Token（可选）')).toBeInTheDocument()

    fireEvent.change(type, { target: { value: 'bark' } })
    expect(within(form).getByLabelText('服务器地址（Server URL）')).toBeInTheDocument()
    expect(within(form).getByLabelText('设备 Key（Device Key）')).toBeInTheDocument()

    fireEvent.change(type, { target: { value: 'feishu_bot' } })
    expect(within(form).getByLabelText('Webhook Token')).toBeInTheDocument()
    expect(within(form).getByLabelText('签名 Secret（可选）')).toBeInTheDocument()

    fireEvent.change(type, { target: { value: 'dingtalk_bot' } })
    expect(within(form).getByLabelText('机器人 Access Token')).toBeInTheDocument()
    expect(within(form).getByLabelText('加签 Secret（可选）')).toBeInTheDocument()

    fireEvent.change(type, { target: { value: 'windows_native' } })
    expect(within(form).queryByLabelText('请求地址（URL）')).toBeNull()
    expect(within(form).queryByLabelText('Token（Bearer，可选）')).toBeNull()
    expect(within(form).getByText('Windows 桌面通知为内置渠道，无需配置凭据。')).toBeInTheDocument()
  })

  it('编辑渠道：凭据输入为空且不回显；留空保持已存凭据；填写新值才提交；可显式清除', async () => {
    const existing = channelView({
      id: 'ch-web',
      name: '运维 Webhook',
      params: { url: 'https://hooks.example.test/ops', custom: 'keep' },
      timeoutSeconds: 12,
      rateLimitPerMinute: 25,
      followQuietHours: false,
      hasCredentials: true,
    })
    let channels = [windowsChannel(), existing]
    const listNotificationChannels = vi.fn(async () => channels)
    const updateNotificationChannel = vi.fn(
      async (id: string, input: NotificationChannelInput): Promise<NotificationChannelView> => {
        const current = channels.find((candidate) => candidate.id === id)
        if (!current) throw new Error('channel not found')
        const updated: NotificationChannelView = {
          ...current,
          name: input.name,
          enabled: input.enabled ?? current.enabled,
          params: input.params ?? current.params,
          timeoutSeconds: input.timeoutSeconds ?? current.timeoutSeconds,
          rateLimitPerMinute: input.rateLimitPerMinute ?? current.rateLimitPerMinute,
          followQuietHours: input.followQuietHours ?? current.followQuietHours,
        }
        channels = channels.map((candidate) => (candidate.id === id ? updated : candidate))
        return updated
      },
    )
    renderNotifications({ listNotificationChannels, updateNotificationChannel })

    const region = await screen.findByRole('region', { name: '通知渠道' })
    await within(region).findByText('运维 Webhook')

    // 第一次编辑：凭据留空，保持已存凭据；非敏感参数与未知非敏感参数保留。
    fireEvent.click(
      within(within(region).getByRole('article', { name: '运维 Webhook' })).getByRole(
        'button',
        { name: '编辑' },
      ),
    )
    let form = within(region).getByRole('form', { name: '编辑通知渠道' })
    const typeSelect = within(form).getByLabelText('渠道类型') as HTMLSelectElement
    expect(typeSelect).toBeDisabled()
    const token = within(form).getByLabelText('Token（Bearer，可选）') as HTMLInputElement
    expect(token).toHaveAttribute('type', 'password')
    expect(token.value).toBe('')
    expect((within(form).getByLabelText('签名 Secret（可选）') as HTMLInputElement).value).toBe('')
    expect(within(form).getByText('已保存凭据（不回显）')).toBeInTheDocument()
    expect(within(form).getByText('渠道类型创建后不可更改。')).toBeInTheDocument()
    expect(within(form).getByLabelText('渠道名称')).toHaveValue('运维 Webhook')
    expect(within(form).getByLabelText('请求地址（URL）')).toHaveValue(
      'https://hooks.example.test/ops',
    )

    fireEvent.change(within(form).getByLabelText('渠道名称'), {
      target: { value: '运维 Webhook 改' },
    })
    fireEvent.change(within(form).getByLabelText('请求地址（URL）'), {
      target: { value: 'https://hooks.example.test/new' },
    })
    fireEvent.click(within(form).getByRole('button', { name: '保存渠道' }))
    await waitFor(() => expect(updateNotificationChannel).toHaveBeenCalledTimes(1))
    expect(updateNotificationChannel).toHaveBeenLastCalledWith('ch-web', {
      name: '运维 Webhook 改',
      type: 'webhook',
      enabled: true,
      params: { url: 'https://hooks.example.test/new', custom: 'keep' },
      timeoutSeconds: 12,
      rateLimitPerMinute: 25,
      followQuietHours: false,
    })
    const firstInput = updateNotificationChannel.mock.calls[0][1]
    expect(firstInput).not.toHaveProperty('credentials')
    expect(firstInput).not.toHaveProperty('clearCredentials')
    await waitFor(() => expect(listNotificationChannels).toHaveBeenCalledTimes(2))
    expect(await within(region).findByText('通知渠道已保存。')).toBeInTheDocument()
    expect(within(region).queryByRole('form', { name: '编辑通知渠道' })).toBeNull()

    // 第二次编辑：填写新 token 才提交 credentials，其它留空字段不提交。
    fireEvent.click(
      within(within(region).getByRole('article', { name: '运维 Webhook 改' })).getByRole(
        'button',
        { name: '编辑' },
      ),
    )
    form = within(region).getByRole('form', { name: '编辑通知渠道' })
    expect((within(form).getByLabelText('Token（Bearer，可选）') as HTMLInputElement).value).toBe(
      '',
    )
    fireEvent.change(within(form).getByLabelText('Token（Bearer，可选）'), {
      target: { value: 'new-token-value' },
    })
    fireEvent.click(within(form).getByRole('button', { name: '保存渠道' }))
    await waitFor(() => expect(updateNotificationChannel).toHaveBeenCalledTimes(2))
    expect(updateNotificationChannel.mock.calls[1][1].credentials).toEqual({
      token: 'new-token-value',
    })
    await waitFor(() => expect(listNotificationChannels).toHaveBeenCalledTimes(3))
    expect(document.body.innerHTML).not.toContain('new-token-value')
    expect(within(region).queryByRole('form', { name: '编辑通知渠道' })).toBeNull()

    // 第三次编辑：显式清除已存凭据。
    fireEvent.click(
      within(within(region).getByRole('article', { name: '运维 Webhook 改' })).getByRole(
        'button',
        { name: '编辑' },
      ),
    )
    form = within(region).getByRole('form', { name: '编辑通知渠道' })
    fireEvent.click(within(form).getByLabelText('清除已保存的凭据'))
    expect(within(form).getByLabelText('Token（Bearer，可选）')).toBeDisabled()
    fireEvent.click(within(form).getByRole('button', { name: '保存渠道' }))
    await waitFor(() => expect(updateNotificationChannel).toHaveBeenCalledTimes(3))
    const thirdInput = updateNotificationChannel.mock.calls[2][1]
    expect(thirdInput.clearCredentials).toBe(true)
    expect(thirdInput).not.toHaveProperty('credentials')
  })

  it('启停、删除与失败回显：真实 IPC，不伪造状态；内置渠道删除按钮禁用', async () => {
    const webhook = channelView({ id: 'ch-web', name: '运维 Webhook', hasCredentials: true })
    let channels = [windowsChannel(), webhook]
    const listNotificationChannels = vi.fn(async () => channels)
    const listNotificationRoutes = vi.fn().mockResolvedValue([])
    const updateNotificationChannel = vi.fn(
      async (id: string, input: NotificationChannelInput): Promise<NotificationChannelView> => {
        const current = channels.find((candidate) => candidate.id === id)
        if (!current) throw new Error('channel not found')
        const updated = {
          ...current,
          enabled: input.enabled ?? current.enabled,
        }
        channels = channels.map((candidate) => (candidate.id === id ? updated : candidate))
        return updated
      },
    )
    const deleteNotificationChannel = vi.fn(async (id: string) => {
      channels = channels.filter((candidate) => candidate.id !== id)
    })
    renderNotifications({
      listNotificationChannels,
      listNotificationRoutes,
      updateNotificationChannel,
      deleteNotificationChannel,
    })

    const region = await screen.findByRole('region', { name: '通知渠道' })
    await within(region).findByText('运维 Webhook')
    let card = within(region).getByRole('article', { name: '运维 Webhook' })
    fireEvent.click(within(card).getByRole('button', { name: '停用' }))
    await waitFor(() => expect(updateNotificationChannel).toHaveBeenCalledTimes(1))
    expect(updateNotificationChannel).toHaveBeenLastCalledWith('ch-web', {
      name: '运维 Webhook',
      type: 'webhook',
      enabled: false,
      params: { url: 'https://hooks.example.test/ops' },
      timeoutSeconds: 10,
      rateLimitPerMinute: 20,
      followQuietHours: true,
    })
    expect(updateNotificationChannel.mock.calls[0][1]).not.toHaveProperty('credentials')
    await waitFor(() => expect(listNotificationChannels).toHaveBeenCalledTimes(2))
    expect(await within(region).findByText('通知渠道已停用。')).toBeInTheDocument()
    card = within(region).getByRole('article', { name: '运维 Webhook' })
    expect(within(card).getByText('已停用')).toBeInTheDocument()
    fireEvent.click(within(card).getByRole('button', { name: '启用' }))
    await waitFor(() => expect(updateNotificationChannel).toHaveBeenCalledTimes(2))
    expect(updateNotificationChannel.mock.calls[1][1].enabled).toBe(true)
    await waitFor(() => expect(listNotificationChannels).toHaveBeenCalledTimes(3))
    expect(await within(region).findByText('通知渠道已启用。')).toBeInTheDocument()
    card = within(region).getByRole('article', { name: '运维 Webhook' })
    expect(within(card).getByText('已启用')).toBeInTheDocument()

    // 失败不伪造状态，保留原已启用状态并回显原因。
    updateNotificationChannel.mockRejectedValueOnce(
      Object.assign(new Error('channel is locked by storage'), {
        code: 'storage',
        detail: 'storage',
        retryable: false,
      }),
    )
    fireEvent.click(within(card).getByRole('button', { name: '停用' }))
    expect(
      await within(region).findByText('停用通知渠道失败：channel is locked by storage'),
    ).toBeInTheDocument()
    expect(within(card).getByText('已启用')).toBeInTheDocument()
    expect(within(card).getByRole('button', { name: '停用' })).toBeInTheDocument()
    expect(listNotificationChannels).toHaveBeenCalledTimes(3)

    // 删除失败同样回显并保留行。
    deleteNotificationChannel.mockRejectedValueOnce(new Error('database is locked'))
    fireEvent.click(within(card).getByRole('button', { name: '删除' }))
    expect(
      await within(region).findByText('删除通知渠道失败：database is locked'),
    ).toBeInTheDocument()
    expect(within(region).getByRole('article', { name: '运维 Webhook' })).toBeInTheDocument()
    expect(listNotificationRoutes).toHaveBeenCalledTimes(1)

    // 删除成功：真实删除并重新读取渠道与路由（后端会同步裁剪路由目标）。
    fireEvent.click(within(card).getByRole('button', { name: '删除' }))
    await waitFor(() => expect(deleteNotificationChannel).toHaveBeenLastCalledWith('ch-web'))
    await waitFor(() => expect(listNotificationChannels).toHaveBeenCalledTimes(4))
    await waitFor(() => expect(listNotificationRoutes).toHaveBeenCalledTimes(2))
    expect(await within(region).findByText('通知渠道已删除。')).toBeInTheDocument()
    expect(within(region).queryByRole('article', { name: '运维 Webhook' })).toBeNull()

    const native = within(region).getByRole('article', { name: '桌面通知' })
    const deleteNative = within(native).getByRole('button', { name: '删除' })
    expect(deleteNative).toBeDisabled()
    expect(deleteNative).toHaveAccessibleDescription('内置渠道不可删除')
    fireEvent.click(deleteNative)
    // 一次失败删除 + 一次成功删除；内置渠道被禁用的点击不触发 IPC。
    expect(deleteNotificationChannel).toHaveBeenCalledTimes(2)
  })

  it('保存渠道失败：原样回显后端错误并保留表单草稿，不刷新列表', async () => {
    const updateNotificationChannel = vi.fn().mockRejectedValueOnce(
      Object.assign(new Error('credentials.token must not be empty'), {
        code: 'validation',
        detail: 'validation',
        retryable: false,
      }),
    )
    const listNotificationChannels = vi.fn().mockResolvedValue([
      channelView({ id: 'ch-web', name: '运维 Webhook', hasCredentials: true }),
    ])
    renderNotifications({ listNotificationChannels, updateNotificationChannel })
    const region = await screen.findByRole('region', { name: '通知渠道' })
    await within(region).findByText('运维 Webhook')
    fireEvent.click(
      within(within(region).getByRole('article', { name: '运维 Webhook' })).getByRole(
        'button',
        { name: '编辑' },
      ),
    )
    const form = within(region).getByRole('form', { name: '编辑通知渠道' })
    fireEvent.change(within(form).getByLabelText('渠道名称'), { target: { value: '保留草稿' } })
    fireEvent.click(within(form).getByRole('button', { name: '保存渠道' }))
    expect(
      await within(region).findByText('保存通知渠道失败：credentials.token must not be empty'),
    ).toBeInTheDocument()
    expect(within(region).getByRole('form', { name: '编辑通知渠道' })).toBeInTheDocument()
    expect(within(form).getByLabelText('渠道名称')).toHaveValue('保留草稿')
    expect(listNotificationChannels).toHaveBeenCalledTimes(1)
  })
})

describe('设置页 · 发送测试通知', () => {
  it('展示成功、失败原因与异常回显；测试后刷新投递记录；进行中忽略重复点击', async () => {
    const webhook = channelView({ id: 'ch-web', name: '运维 Webhook', hasCredentials: true })
    const getNotificationDeliveries = vi.fn().mockResolvedValue([])
    let resolveFirst: ((result: NotificationTestResult) => void) | null = null
    const testNotificationChannel = vi
      .fn()
      .mockImplementationOnce(
        () =>
          new Promise<NotificationTestResult>((resolve) => {
            resolveFirst = resolve
          }),
      )
      .mockResolvedValueOnce(
        testResult({
          ok: false,
          status: 'failed',
          attempts: 2,
          httpStatus: 503,
          errorSummary: 'HTTP 503 upstream unavailable',
          deliveryId: 10,
        }),
      )
      .mockRejectedValueOnce(
        Object.assign(new Error('channel `ch-web` not found'), {
          code: 'not_found',
          detail: 'not_found',
          retryable: false,
        }),
      )
      .mockResolvedValueOnce(
        testResult({
          ok: false,
          status: 'rate_limited',
          attempts: 1,
          httpStatus: 429,
          errorSummary: null,
          deliveryId: 11,
        }),
      )
    renderNotifications({
      listNotificationChannels: vi.fn().mockResolvedValue([webhook]),
      getNotificationDeliveries,
      testNotificationChannel,
    })

    const region = await screen.findByRole('region', { name: '通知渠道' })
    await within(region).findByText('运维 Webhook')
    const card = within(region).getByRole('article', { name: '运维 Webhook' })
    const button = within(card).getByRole('button', { name: '发送测试通知' })
    fireEvent.click(button)
    fireEvent.click(button)
    expect(testNotificationChannel).toHaveBeenCalledTimes(1)
    expect(testNotificationChannel).toHaveBeenCalledWith('ch-web')
    const pending = within(card).getByRole('button', { name: '正在发送测试通知…' })
    expect(pending).toBeDisabled()
    expect(getNotificationDeliveries).toHaveBeenCalledTimes(1)

    await act(async () => {
      resolveFirst?.(
        testResult({ ok: true, status: 'delivered', attempts: 1, httpStatus: 200, deliveryId: 9 }),
      )
    })
    await waitFor(() =>
      expect(within(card).getByText(/测试通知已送达/)).toBeInTheDocument(),
    )
    expect(card).toHaveTextContent('状态：已送达')
    expect(card).toHaveTextContent('尝试 1 次')
    expect(card).toHaveTextContent('HTTP 200')
    expect(card).toHaveTextContent('投递记录：#9')
    await waitFor(() => expect(getNotificationDeliveries).toHaveBeenCalledTimes(2))

    fireEvent.click(within(card).getByRole('button', { name: '发送测试通知' }))
    await waitFor(() =>
      expect(within(card).getByText(/测试通知发送失败：HTTP 503 upstream unavailable/)).toBeInTheDocument(),
    )
    expect(card).toHaveTextContent('状态：失败')
    expect(card).toHaveTextContent('尝试 2 次')
    expect(card).toHaveTextContent('HTTP 503')
    expect(card).toHaveTextContent('投递记录：#10')
    expect(within(card).queryByText(/测试通知已送达/)).toBeNull()
    await waitFor(() => expect(getNotificationDeliveries).toHaveBeenCalledTimes(3))

    fireEvent.click(within(card).getByRole('button', { name: '发送测试通知' }))
    expect(
      await within(card).findByText('测试通知失败：channel `ch-web` not found'),
    ).toBeInTheDocument()
    expect(within(card).queryByText(/测试通知已送达/)).toBeNull()

    fireEvent.click(within(card).getByRole('button', { name: '发送测试通知' }))
    expect(await within(card).findByText(/测试通知发送失败：已限流/)).toBeInTheDocument()
    expect(card).toHaveTextContent('状态：已限流')
    expect(card).toHaveTextContent('HTTP 429')
    expect(card).toHaveTextContent('投递记录：#11')
  })
})

describe('设置页 · 路由规则', () => {
  it('展示预置规则；新建/编辑/启停/删除均经真实 IPC 并回读权威列表', async () => {
    const channels = [
      windowsChannel({ name: '桌面通知' }),
      channelView({ id: 'ch-web', name: '运维 Webhook' }),
    ]
    let routes: NotificationRoute[] = [
      routeView({
        id: 'default_desktop_route',
        name: '默认桌面通知',
        sortOrder: 0,
        sourceScope: 'all',
        minLevel: 'info',
        targetChannelIds: ['windows_native'],
        builtIn: true,
      }),
    ]
    const listNotificationChannels = vi.fn().mockResolvedValue(channels)
    const listNotificationRoutes = vi.fn(async () => routes)
    const createNotificationRoute = vi.fn(
      async (input: NotificationRouteInput): Promise<NotificationRoute> => {
        const created = routeView({
          id: 'route-new',
          name: input.name,
          enabled: input.enabled ?? true,
          sortOrder: input.sortOrder ?? 0,
          sourceScope: input.sourceScope ?? 'all',
          sourceRegistrationIds: input.sourceRegistrationIds ?? [],
          minLevel: input.minLevel ?? 'info',
          targetChannelIds: input.targetChannelIds,
          builtIn: false,
        })
        routes = [...routes, created]
        return created
      },
    )
    const updateNotificationRoute = vi.fn(
      async (routeId: string, input: NotificationRouteInput): Promise<NotificationRoute> => {
        const existing = routes.find((candidate) => candidate.id === routeId)
        if (!existing) throw new Error('route not found')
        const updated: NotificationRoute = {
          ...existing,
          name: input.name,
          enabled: input.enabled ?? existing.enabled,
          sortOrder: input.sortOrder ?? existing.sortOrder,
          sourceScope: input.sourceScope ?? existing.sourceScope,
          sourceRegistrationIds: input.sourceRegistrationIds ?? [],
          minLevel: input.minLevel ?? existing.minLevel,
          targetChannelIds: input.targetChannelIds,
        }
        routes = routes.map((candidate) => (candidate.id === routeId ? updated : candidate))
        return updated
      },
    )
    const deleteNotificationRoute = vi.fn(async (routeId: string) => {
      routes = routes.filter((candidate) => candidate.id !== routeId)
    })
    renderNotifications({
      listNotificationChannels,
      listNotificationRoutes,
      createNotificationRoute,
      updateNotificationRoute,
      deleteNotificationRoute,
    })

    const region = await screen.findByRole('region', { name: '路由规则' })
    expect(await within(region).findByText('默认桌面通知')).toBeInTheDocument()
    const builtIn = within(region).getByRole('article', { name: '默认桌面通知' })
    expect(within(builtIn).getByText('内置')).toBeInTheDocument()
    expect(within(builtIn).getByText('已启用')).toBeInTheDocument()
    expect(builtIn).toHaveTextContent('来源：全部来源')
    expect(builtIn).toHaveTextContent('最低级别：信息（info）')
    expect(builtIn).toHaveTextContent('目标渠道：桌面通知')
    const deleteBuiltIn = within(builtIn).getByRole('button', { name: '删除' })
    expect(deleteBuiltIn).toBeDisabled()
    expect(deleteBuiltIn).toHaveAccessibleDescription('内置兜底路由不可删除')

    // 新建：本地校验阻止提交。
    fireEvent.click(within(region).getByRole('button', { name: '新建路由规则' }))
    let form = within(region).getByRole('form', { name: '新建路由规则' })
    fireEvent.click(within(form).getByRole('button', { name: '保存路由规则' }))
    expect(await within(form).findByText('规则名称需为 1–100 个字符。')).toBeInTheDocument()
    expect(within(form).getByText('请至少选择一个目标渠道。')).toBeInTheDocument()
    expect(createNotificationRoute).not.toHaveBeenCalled()

    fireEvent.change(within(form).getByLabelText('规则名称'), { target: { value: '告警转发' } })
    fireEvent.change(within(form).getByLabelText('事件来源范围'), {
      target: { value: 'registrations' },
    })
    fireEvent.change(within(form).getByLabelText('登记项 ID 列表'), {
      target: { value: 't1, svc-1\nt1' },
    })
    expect(within(form).queryByText('指定登记项来源时，至少填写一个登记项 ID。')).toBeNull()
    fireEvent.change(within(form).getByLabelText('最低通知级别'), {
      target: { value: 'warning' },
    })
    fireEvent.change(within(form).getByLabelText('排序权重'), { target: { value: '10' } })
    fireEvent.click(within(form).getByLabelText(/运维 Webhook/))
    fireEvent.click(within(form).getByRole('button', { name: '保存路由规则' }))

    await waitFor(() => expect(createNotificationRoute).toHaveBeenCalledTimes(1))
    expect(createNotificationRoute).toHaveBeenCalledWith({
      name: '告警转发',
      enabled: true,
      sortOrder: 10,
      sourceScope: 'registrations',
      sourceRegistrationIds: ['t1', 'svc-1'],
      minLevel: 'warning',
      targetChannelIds: ['ch-web'],
    })
    await waitFor(() => expect(listNotificationRoutes).toHaveBeenCalledTimes(2))
    expect(await within(region).findByText('路由规则已保存。')).toBeInTheDocument()
    let created = within(region).getByRole('article', { name: '告警转发' })
    expect(created).toHaveTextContent('来源：指定登记项')
    expect(created).toHaveTextContent('最低级别：警告及以上（warning）')
    expect(created).toHaveTextContent('目标渠道：运维 Webhook')
    expect(within(region).queryByRole('form', { name: '新建路由规则' })).toBeNull()

    // 编辑：回填草稿并调用 update。
    fireEvent.click(within(created).getByRole('button', { name: '编辑' }))
    form = within(region).getByRole('form', { name: '编辑路由规则' })
    expect(within(form).getByLabelText('规则名称')).toHaveValue('告警转发')
    expect(within(form).getByLabelText('事件来源范围')).toHaveValue('registrations')
    expect(within(form).getByLabelText('登记项 ID 列表')).toHaveValue('t1\nsvc-1')
    expect(within(form).getByLabelText(/运维 Webhook/)).toBeChecked()
    fireEvent.change(within(form).getByLabelText('规则名称'), { target: { value: '仅桌面' } })
    fireEvent.change(within(form).getByLabelText('事件来源范围'), {
      target: { value: 'tasks' },
    })
    expect(within(form).queryByLabelText('登记项 ID 列表')).toBeNull()
    fireEvent.change(within(form).getByLabelText('最低通知级别'), {
      target: { value: 'error' },
    })
    fireEvent.click(within(form).getByLabelText(/运维 Webhook/))
    fireEvent.click(within(form).getByLabelText(/桌面通知/))
    fireEvent.click(within(form).getByRole('button', { name: '保存路由规则' }))

    await waitFor(() => expect(updateNotificationRoute).toHaveBeenCalledTimes(1))
    expect(updateNotificationRoute).toHaveBeenLastCalledWith('route-new', {
      name: '仅桌面',
      enabled: true,
      sortOrder: 10,
      sourceScope: 'tasks',
      sourceRegistrationIds: [],
      minLevel: 'error',
      targetChannelIds: ['windows_native'],
    })
    await waitFor(() => expect(listNotificationRoutes).toHaveBeenCalledTimes(3))
    created = within(region).getByRole('article', { name: '仅桌面' })
    expect(created).toHaveTextContent('最低级别：仅错误（error）')
    expect(created).toHaveTextContent('目标渠道：桌面通知')

    // 启停。
    fireEvent.click(within(created).getByRole('button', { name: '停用' }))
    await waitFor(() => expect(updateNotificationRoute).toHaveBeenCalledTimes(2))
    expect(updateNotificationRoute).toHaveBeenLastCalledWith('route-new', {
      name: '仅桌面',
      enabled: false,
      sortOrder: 10,
      sourceScope: 'tasks',
      sourceRegistrationIds: [],
      minLevel: 'error',
      targetChannelIds: ['windows_native'],
    })
    await waitFor(() => expect(listNotificationRoutes).toHaveBeenCalledTimes(4))
    expect(await within(region).findByText('路由规则已停用。')).toBeInTheDocument()
    created = within(region).getByRole('article', { name: '仅桌面' })
    expect(within(created).getByText('已停用')).toBeInTheDocument()
    fireEvent.click(within(created).getByRole('button', { name: '启用' }))
    await waitFor(() => expect(updateNotificationRoute).toHaveBeenCalledTimes(3))
    expect(updateNotificationRoute.mock.calls[2][1].enabled).toBe(true)
    await waitFor(() => expect(listNotificationRoutes).toHaveBeenCalledTimes(5))
    expect(await within(region).findByText('路由规则已启用。')).toBeInTheDocument()
    created = within(region).getByRole('article', { name: '仅桌面' })

    // 删除。
    fireEvent.click(within(created).getByRole('button', { name: '删除' }))
    await waitFor(() => expect(deleteNotificationRoute).toHaveBeenCalledWith('route-new'))
    await waitFor(() => expect(listNotificationRoutes).toHaveBeenCalledTimes(6))
    expect(await within(region).findByText('路由规则已删除。')).toBeInTheDocument()
    expect(within(region).queryByRole('article', { name: '仅桌面' })).toBeNull()
  })

  it('保存路由失败原样回显并保留表单；启停失败不伪造状态', async () => {
    const channels = [windowsChannel({ name: '桌面通知' })]
    const builtInRoute = routeView({
      id: 'default_desktop_route',
      name: '默认桌面通知',
      sortOrder: 0,
      sourceScope: 'all',
      minLevel: 'info',
      targetChannelIds: ['windows_native'],
      builtIn: true,
    })
    const listNotificationRoutes = vi.fn().mockResolvedValue([builtInRoute])
    const createNotificationRoute = vi.fn().mockRejectedValueOnce(
      Object.assign(new Error('target channel `ghost` does not exist'), {
        code: 'validation',
        detail: 'validation',
        retryable: false,
      }),
    )
    const updateNotificationRoute = vi.fn().mockRejectedValueOnce(
      Object.assign(new Error('the built-in fallback route cannot be disabled'), {
        code: 'validation',
        detail: 'validation',
        retryable: false,
      }),
    )
    renderNotifications({
      listNotificationChannels: vi.fn().mockResolvedValue(channels),
      listNotificationRoutes,
      createNotificationRoute,
      updateNotificationRoute,
    })

    const region = await screen.findByRole('region', { name: '路由规则' })
    await within(region).findByText('默认桌面通知')
    fireEvent.click(within(region).getByRole('button', { name: '新建路由规则' }))
    const form = within(region).getByRole('form', { name: '新建路由规则' })
    fireEvent.change(within(form).getByLabelText('规则名称'), { target: { value: '保留草稿' } })
    fireEvent.click(within(form).getByLabelText(/桌面通知/))
    fireEvent.click(within(form).getByRole('button', { name: '保存路由规则' }))
    expect(
      await within(region).findByText(
        '保存路由规则失败：target channel `ghost` does not exist',
      ),
    ).toBeInTheDocument()
    expect(within(region).getByRole('form', { name: '新建路由规则' })).toBeInTheDocument()
    expect(within(form).getByLabelText('规则名称')).toHaveValue('保留草稿')
    expect(listNotificationRoutes).toHaveBeenCalledTimes(1)

    fireEvent.click(within(form).getByRole('button', { name: '取消' }))
    const builtIn = within(region).getByRole('article', { name: '默认桌面通知' })
    fireEvent.click(within(builtIn).getByRole('button', { name: '停用' }))
    expect(
      await within(region).findByText(
        '停用路由规则失败：the built-in fallback route cannot be disabled',
      ),
    ).toBeInTheDocument()
    expect(within(builtIn).getByText('已启用')).toBeInTheDocument()
    expect(within(builtIn).getByRole('button', { name: '停用' })).toBeInTheDocument()
    expect(listNotificationRoutes).toHaveBeenCalledTimes(1)
  })
})

describe('设置页 · 免打扰静默时段', () => {
  it('展示当前设置与 error 穿透说明；本地校验 HH:MM 与相同时间；保存后回读权威值', async () => {
    let current: Required<QuietHours> = {
      enabled: true,
      start: '22:00',
      end: '07:00',
      allowError: true,
    }
    const getQuietHours = vi.fn(async () => current)
    const updateQuietHours = vi.fn(async (next: QuietHours) => {
      current = {
        enabled: Boolean(next.enabled),
        start: next.start ?? current.start,
        end: next.end ?? current.end,
        allowError: Boolean(next.allowError),
      }
      return current
    })
    renderNotifications({ getQuietHours, updateQuietHours })

    const region = await screen.findByRole('region', { name: '免打扰静默时段' })
    const enabled = (await within(region).findByLabelText(
      '启用免打扰静默时段',
    )) as HTMLInputElement
    expect(enabled).toBeChecked()
    expect(within(region).getByLabelText('开始时间')).toHaveValue('22:00')
    expect(within(region).getByLabelText('结束时间')).toHaveValue('07:00')
    expect(within(region).getByLabelText('允许 error 级别穿透免打扰')).toBeChecked()
    expect(region).toHaveTextContent('error')
    expect(region).toHaveTextContent('免打扰静默')
    expect(getQuietHours).toHaveBeenCalledTimes(1)

    // 相同时间被本地校验拦截。
    fireEvent.change(within(region).getByLabelText('开始时间'), { target: { value: '07:00' } })
    fireEvent.click(within(region).getByRole('button', { name: '保存免打扰设置' }))
    expect(await within(region).findByText('开始时间与结束时间不能相同。')).toBeInTheDocument()
    expect(updateQuietHours).not.toHaveBeenCalled()

    // 格式错误被本地校验拦截。
    fireEvent.change(within(region).getByLabelText('开始时间'), { target: { value: '' } })
    fireEvent.click(within(region).getByRole('button', { name: '保存免打扰设置' }))
    expect(
      await within(region).findByText('开始时间格式应为 HH:MM（00:00–23:59）。'),
    ).toBeInTheDocument()
    expect(updateQuietHours).not.toHaveBeenCalled()

    fireEvent.change(within(region).getByLabelText('开始时间'), { target: { value: '23:30' } })
    fireEvent.change(within(region).getByLabelText('结束时间'), { target: { value: '06:30' } })
    fireEvent.click(within(region).getByLabelText('允许 error 级别穿透免打扰'))
    fireEvent.click(within(region).getByLabelText('启用免打扰静默时段'))
    fireEvent.click(within(region).getByRole('button', { name: '保存免打扰设置' }))

    await waitFor(() => expect(updateQuietHours).toHaveBeenCalledTimes(1))
    expect(updateQuietHours).toHaveBeenCalledWith({
      enabled: false,
      start: '23:30',
      end: '06:30',
      allowError: false,
    })
    await waitFor(() => expect(getQuietHours).toHaveBeenCalledTimes(2))
    expect(await within(region).findByText('免打扰设置已保存。')).toBeInTheDocument()
    expect(within(region).getByLabelText('开始时间')).toHaveValue('23:30')
    expect(within(region).getByLabelText('结束时间')).toHaveValue('06:30')
    expect(within(region).getByLabelText('允许 error 级别穿透免打扰')).not.toBeChecked()
    expect(within(region).getByLabelText('启用免打扰静默时段')).not.toBeChecked()

    // 后端拒绝原样回显并保留草稿，不伪造已保存。
    updateQuietHours.mockRejectedValueOnce(
      Object.assign(new Error('quiet-hours time is out of range'), {
        code: 'validation',
        detail: 'validation',
        retryable: false,
      }),
    )
    fireEvent.change(within(region).getByLabelText('开始时间'), { target: { value: '21:15' } })
    fireEvent.click(within(region).getByRole('button', { name: '保存免打扰设置' }))
    expect(
      await within(region).findByText('保存免打扰设置失败：quiet-hours time is out of range'),
    ).toBeInTheDocument()
    expect(within(region).queryByText('免打扰设置已保存。')).toBeNull()
    expect(within(region).getByLabelText('开始时间')).toHaveValue('21:15')
    expect(getQuietHours).toHaveBeenCalledTimes(2)
  })

  it('读取免打扰失败可重试；保存成功但回读失败时给出警告并保留本次提交值', async () => {
    const getQuietHours = vi
      .fn()
      .mockRejectedValueOnce(new Error('数据库忙'))
      .mockResolvedValueOnce(quiet({ enabled: true, start: '22:00', end: '07:00' }))
      .mockRejectedValueOnce(new Error('计划读取超时'))
    const updateQuietHours = vi.fn(async (next: QuietHours) => ({
      enabled: true,
      start: next.start ?? '22:00',
      end: next.end ?? '07:00',
      allowError: false,
    }))
    renderNotifications({ getQuietHours, updateQuietHours })

    const region = await screen.findByRole('region', { name: '免打扰静默时段' })
    expect(
      await within(region).findByText('读取免打扰设置失败：数据库忙'),
    ).toBeInTheDocument()
    fireEvent.click(within(region).getByRole('button', { name: '重试' }))
    await waitFor(() => expect(getQuietHours).toHaveBeenCalledTimes(2))
    await within(region).findByLabelText('启用免打扰静默时段')

    fireEvent.change(within(region).getByLabelText('结束时间'), { target: { value: '06:45' } })
    fireEvent.click(within(region).getByRole('button', { name: '保存免打扰设置' }))
    await waitFor(() => expect(updateQuietHours).toHaveBeenCalledTimes(1))
    expect(
      await within(region).findByText(
        '操作已提交，但重新读取免打扰设置失败：计划读取超时',
      ),
    ).toBeInTheDocument()
    expect(within(region).getByLabelText('结束时间')).toHaveValue('06:45')
  })
})

describe('设置页 · 投递记录', () => {
  function allDeliveries(): NotificationDeliveryRecord[] {
    const records: NotificationDeliveryRecord[] = []
    for (let id = 62; id >= 1; id -= 1) {
      const failed = id % 3 === 0
      const even = id % 2 === 0
      records.push(
        deliveryRecord({
          id,
          channelId: even ? 'ch-web' : 'windows_native',
          channelType: even ? 'webhook' : 'windows_native',
          title: `通知标题 ${id}`,
          status: failed ? 'failed' : 'delivered',
          level: failed ? 'error' : 'info',
          attempts: failed ? 2 : 1,
          httpStatus: failed ? 503 : 200,
          errorSummary: failed ? `HTTP 503 upstream unavailable (#${id})` : null,
        }),
      )
    }
    return records
  }

  function filterDeliveries(query: NotificationDeliveryQuery = {}) {
    let list = allDeliveries()
    if (query.channelId) list = list.filter((item) => item.channelId === query.channelId)
    if (query.status) list = list.filter((item) => item.status === query.status)
    return list.slice(0, query.limit ?? 50)
  }

  it('筛选、分页加载更多、失败诊断与错误重试均经真实 getNotificationDeliveries', async () => {
    const getNotificationDeliveries = vi.fn(async (query: NotificationDeliveryQuery = {}) =>
      filterDeliveries(query),
    )
    renderNotifications({
      listNotificationChannels: vi.fn().mockResolvedValue([
        windowsChannel({ name: '桌面通知' }),
        channelView({ id: 'ch-web', name: '运维 Webhook' }),
      ]),
      getNotificationDeliveries,
    })

    const region = await screen.findByRole('region', { name: '投递记录' })
    expect(await within(region).findByText('通知标题 62')).toBeInTheDocument()
    expect(getNotificationDeliveries).toHaveBeenNthCalledWith(1, { limit: 50 })
    expect(within(region).getByText('已显示 50 条投递记录')).toBeInTheDocument()
    expect(within(region).getAllByRole('article')).toHaveLength(50)

    // 失败诊断：状态、错误摘要、尝试次数、HTTP 状态、渠道名与级别。
    const failedRow = within(region).getByRole('article', { name: '投递记录 #60' })
    expect(within(failedRow).getByText('失败')).toBeInTheDocument()
    expect(failedRow).toHaveTextContent('失败原因：HTTP 503 upstream unavailable (#60)')
    expect(failedRow).toHaveTextContent('尝试 2 次')
    expect(failedRow).toHaveTextContent('HTTP 503')
    expect(failedRow).toHaveTextContent('运维 Webhook')
    expect(failedRow).toHaveTextContent('级别：仅错误（error）')
    const deliveredRow = within(region).getByRole('article', { name: '投递记录 #62' })
    expect(within(deliveredRow).getByText('已送达')).toBeInTheDocument()
    expect(deliveredRow).toHaveTextContent('运维 Webhook')
    expect(deliveredRow).not.toHaveTextContent('失败原因')

    // 加载更多失败：保留已加载记录并可重试。
    getNotificationDeliveries.mockRejectedValueOnce(new Error('数据库忙'))
    fireEvent.click(within(region).getByRole('button', { name: '加载更多' }))
    expect(await within(region).findByText('加载更多失败：数据库忙')).toBeInTheDocument()
    expect(within(region).getAllByRole('article')).toHaveLength(50)
    expect(within(region).getByText('已显示 50 条投递记录')).toBeInTheDocument()

    fireEvent.click(within(region).getByRole('button', { name: '加载更多' }))
    await waitFor(() =>
      expect(getNotificationDeliveries).toHaveBeenLastCalledWith({ limit: 100 }),
    )
    expect(await within(region).findByText('通知标题 1')).toBeInTheDocument()
    expect(within(region).getByText('已显示 62 条投递记录')).toBeInTheDocument()
    expect(within(region).queryByRole('button', { name: '加载更多' })).toBeNull()

    // 状态筛选：重置分页并携带 status 查询。
    fireEvent.change(within(region).getByLabelText('状态筛选'), {
      target: { value: 'failed' },
    })
    await waitFor(() =>
      expect(getNotificationDeliveries).toHaveBeenLastCalledWith({
        status: 'failed',
        limit: 50,
      }),
    )
    await waitFor(() => expect(within(region).queryByText('通知标题 62')).toBeNull())
    expect(await within(region).findByText('通知标题 60')).toBeInTheDocument()
    expect(within(region).getAllByRole('article')).toHaveLength(20)
    expect(within(region).getByText('已显示 20 条投递记录')).toBeInTheDocument()

    // 叠加渠道筛选。
    fireEvent.change(within(region).getByLabelText('渠道筛选'), {
      target: { value: 'ch-web' },
    })
    await waitFor(() =>
      expect(getNotificationDeliveries).toHaveBeenLastCalledWith({
        channelId: 'ch-web',
        status: 'failed',
        limit: 50,
      }),
    )
    await waitFor(() => expect(within(region).queryByText('通知标题 57')).toBeNull())
    expect(await within(region).findByText('通知标题 60')).toBeInTheDocument()
    const filteredRows = within(region).getAllByRole('article')
    expect(filteredRows).toHaveLength(10)
    for (const row of filteredRows) {
      expect(row).toHaveTextContent('运维 Webhook')
    }

    // 刷新失败保留当前列表并展示失败原因。
    getNotificationDeliveries.mockRejectedValueOnce(new Error('数据库忙'))
    fireEvent.click(within(region).getByRole('button', { name: '刷新投递记录' }))
    expect(
      await within(region).findByText('读取投递记录失败：数据库忙'),
    ).toBeInTheDocument()
    expect(within(region).getByText('通知标题 60')).toBeInTheDocument()

    fireEvent.click(within(region).getByRole('button', { name: '刷新投递记录' }))
    await waitFor(() =>
      expect(getNotificationDeliveries).toHaveBeenLastCalledWith({
        channelId: 'ch-web',
        status: 'failed',
        limit: 50,
      }),
    )
    expect(within(region).queryByText('读取投递记录失败：数据库忙')).toBeNull()
  })

  it('空列表显示空态；初始读取失败显示错误并可重试', async () => {
    const getNotificationDeliveries = vi
      .fn()
      .mockRejectedValueOnce(new Error('数据库忙'))
      .mockResolvedValueOnce([])
    renderNotifications({ getNotificationDeliveries })
    const region = await screen.findByRole('region', { name: '投递记录' })
    expect(
      await within(region).findByText('读取投递记录失败：数据库忙'),
    ).toBeInTheDocument()
    fireEvent.click(within(region).getByRole('button', { name: '重试' }))
    expect(await within(region).findByText('暂无通知投递记录。')).toBeInTheDocument()
    expect(within(region).getByText('已显示 0 条投递记录')).toBeInTheDocument()
    expect(within(region).queryByRole('button', { name: '加载更多' })).toBeNull()
  })
})
