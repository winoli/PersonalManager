import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type { ShellPort } from '@/components/shell/contracts'
import {
  SAMPLE_TIME,
  configAppliedItem,
  configExportDocument,
  configImportPreview,
  configImportResult,
  configPreviewItem,
  navItem,
  navSnapshot,
  pagesPort,
  renderApp,
  themeCatalog,
} from './helpers'

function basePort(overrides: Partial<ShellPort> = {}): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(
      navSnapshot({ items: [navItem('task', 't1', '订单同步')] }),
    ),
    ...overrides,
  }
}

function renderSettings(port: ReturnType<typeof pagesPort> | null, shell: ShellPort = basePort()) {
  return renderApp(shell, '/settings', { pagesPort: port })
}

const CONTENT =
  '{"formatVersion":3,"exportedAt":"2026-12-26T01:02:03.000Z","settings":{"theme":"system"},"registrations":[]}'

async function fillAndParse(content = CONTENT): Promise<void> {
  const box = (await screen.findByLabelText('配置 JSON 内容')) as HTMLTextAreaElement
  fireEvent.change(box, { target: { value: content } })
  fireEvent.click(screen.getByRole('button', { name: '解析并预览' }))
}

function stepStates(): (string | null)[] {
  const list = screen.getByRole('list', { name: '配置导入步骤' })
  return within(list)
    .getAllByRole('listitem')
    .map((item) => item.getAttribute('data-state'))
}

const staleError = () =>
  Object.assign(
    new Error('configuration or package state changed since preview; preview again'),
    { code: 'conflict', detail: 'preview_stale', retryable: true },
  )

describe('设置页 · 配置导出', () => {
  it('点击导出调用真实端口，展示 v1.2 摘要、JSON 与复制；无下载能力时提示复制回退', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    const doc = configExportDocument({
      registrations: [
        {
          manifestId: 'demo.orders',
          directory: 'C:\\Scripts\\orders',
          displayName: '订单同步',
          kind: 'task',
        },
        {
          manifestId: 'demo.web',
          directory: 'C:\\Services\\web',
          displayName: '资料库',
          kind: 'service',
        },
      ],
    })
    const exportConfig = vi.fn().mockResolvedValue(doc)
    const port = pagesPort({ exportConfig })
    renderSettings(port)

    expect(await screen.findByRole('heading', { level: 2, name: '导入导出' })).toBeInTheDocument()
    expect(screen.getByText(/导出当前主题、密度、登记项与策略配置/)).toBeInTheDocument()
    expect(exportConfig).not.toHaveBeenCalled()

    fireEvent.click(screen.getByRole('button', { name: '导出配置' }))
    await waitFor(() => expect(exportConfig).toHaveBeenCalledTimes(1))

    const json = JSON.stringify(doc, null, 2)
    const box = (await screen.findByLabelText('导出 JSON 内容')) as HTMLTextAreaElement
    expect(box.value).toBe(json)
    expect(box).toHaveAttribute('readonly')
    expect(screen.getByText('格式版本 v1.2（formatVersion 3） · 2 个登记项')).toBeInTheDocument()
    const time = screen.getByTitle(SAMPLE_TIME)
    expect(time).toHaveTextContent(/^导出时间：\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)

    fireEvent.click(screen.getByRole('button', { name: '复制 JSON' }))
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(json))
    expect(screen.getByRole('button', { name: '复制 JSON' })).toHaveTextContent('已复制')

    // 模拟没有 Blob 下载能力的 WebView：提示复制回退，JSON 文本仍可直接选取复制
    const urlRecord = URL as unknown as Record<string, unknown>
    const originalCreate = urlRecord.createObjectURL
    urlRecord.createObjectURL = undefined
    try {
      fireEvent.click(screen.getByRole('button', { name: '下载 JSON 文件' }))
      expect(
        await screen.findByText('当前环境无法直接保存文件，请复制下方 JSON 手动保存。'),
      ).toBeInTheDocument()
      expect(box.value).toBe(json)
    } finally {
      urlRecord.createObjectURL = originalCreate
    }
  })

  it('导出摘要列出包含的模块：外观、通知、网关、AI 与登记项数量', async () => {
    const doc = configExportDocument({
      settings: {
        theme: 'system',
        preferredLightTheme: 'notion-linear',
        preferredDarkTheme: 'cyberpunk-2077',
        density: 'comfortable',
        quietHours: { enabled: true, start: '22:00', end: '07:00', allowError: false },
        gateway: { enabled: true, autoStart: false, port: 17890, listenHost: '127.0.0.1' },
        notificationChannels: [
          {
            name: '桌面前哨',
            type: 'windows_native',
            enabled: true,
            credentialsRedacted: true,
          },
          {
            name: '运维群机器人',
            type: 'feishu_bot',
            enabled: false,
            credentialsRedacted: true,
          },
        ],
        notificationRoutes: [
          {
            name: '错误直达运维',
            minLevel: 'error',
            sourceScope: 'gateway_system',
            channelNames: ['桌面前哨'],
          },
        ],
        aiProviders: [
          {
            name: 'Main',
            baseUrl: 'https://api.example.test/v1',
            credentialsRedacted: true,
          },
        ],
        modelRoutes: [
          {
            alias: 'fast',
            targets: [{ providerName: 'Main', model: 'gpt-4o-mini' }],
          },
        ],
        externalCallers: [
          {
            name: '桌面小组件',
            controlRpmLimit: 30,
            credentialsRedacted: true,
          },
        ],
      },
    })
    const exportConfig = vi.fn().mockResolvedValue(doc)
    const port = pagesPort({ exportConfig })
    renderSettings(port)

    fireEvent.click(await screen.findByRole('button', { name: '导出配置' }))
    expect(
      await screen.findByText(
        '包含模块：外观、免打扰时段、通知渠道 2 项、通知路由 1 项、AI 网关、AI 提供方 1 项、模型路由 1 项、外部调用方 1 项',
      ),
    ).toBeInTheDocument()
  })

  it('支持 Blob 下载导出文件；导出失败后展示错误并可重试', async () => {
    const createObjectURL = vi.fn(() => 'blob:mock-export')
    const revokeObjectURL = vi.fn()
    const urlRecord = URL as unknown as Record<string, unknown>
    const originalCreate = urlRecord.createObjectURL
    const originalRevoke = urlRecord.revokeObjectURL
    urlRecord.createObjectURL = createObjectURL
    urlRecord.revokeObjectURL = revokeObjectURL
    let downloadedName = ''
    const clickSpy = vi
      .spyOn(HTMLAnchorElement.prototype, 'click')
      .mockImplementation(function (this: HTMLAnchorElement) {
        downloadedName = this.download
      })
    try {
      const exportConfig = vi
        .fn()
        .mockRejectedValueOnce(new Error('数据库忙'))
        .mockResolvedValue(configExportDocument())
      const port = pagesPort({ exportConfig })
      renderSettings(port)

      fireEvent.click(await screen.findByRole('button', { name: '导出配置' }))
      expect(await screen.findByText('导出配置失败：数据库忙')).toBeInTheDocument()
      expect(screen.queryByLabelText('导出 JSON 内容')).toBeNull()

      fireEvent.click(screen.getByRole('button', { name: '导出配置' }))
      await screen.findByLabelText('导出 JSON 内容')
      fireEvent.click(screen.getByRole('button', { name: '下载 JSON 文件' }))
      expect(createObjectURL).toHaveBeenCalledTimes(1)
      expect(clickSpy).toHaveBeenCalledTimes(1)
      expect(downloadedName).toMatch(/^personal-manager-config-v3-\d{8}-\d{6}\.json$/)
      expect(revokeObjectURL).toHaveBeenCalledWith('blob:mock-export')
      expect(screen.getByText(/^已开始下载 personal-manager-config-v3-\d{8}-\d{6}\.json。$/)).toBeInTheDocument()
    } finally {
      if (originalCreate === undefined) delete urlRecord.createObjectURL
      else urlRecord.createObjectURL = originalCreate
      if (originalRevoke === undefined) delete urlRecord.revokeObjectURL
      else urlRecord.revokeObjectURL = originalRevoke
      clickSpy.mockRestore()
    }
  })

  it('未注入数据端口时说明无法使用导入导出，不显示导出或导入控件', async () => {
    renderSettings(null)
    expect(await screen.findByRole('heading', { level: 2, name: '导入导出' })).toBeInTheDocument()
    expect(screen.getByText('未接入后端，暂时无法导出或导入配置。')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '导出配置' })).toBeNull()
    expect(screen.queryByRole('button', { name: '解析并预览' })).toBeNull()
    expect(screen.getByRole('heading', { level: 2, name: '其他设置分组' })).toBeInTheDocument()
  })
})

describe('设置页 · 配置导入', () => {
  it('解析与预览：空内容禁用、读取 JSON 文件、展示格式版本、设置差异、主题回退与登记项摘要', async () => {
    const preview = configImportPreview({
      previewToken: 'token-1',
      settingsDiff: [
        { field: 'theme', current: 'notion-linear', incoming: 'cyberpunk-2077' },
        { field: 'density', current: 'comfortable', incoming: 'compact' },
        {
          field: 'gateway',
          current: null,
          incoming: { enabled: true, autoStart: false, port: 17890, listenHost: '127.0.0.1' },
        },
        {
          field: 'notificationChannels',
          current: [],
          incoming: [
            { name: '桌面前哨', type: 'windows_native', enabled: true, credentialsRedacted: true },
          ],
        },
        {
          field: 'modelRoutes',
          current: [],
          incoming: [
            { alias: 'fast', targets: [{ providerName: 'Main', model: 'gpt-4o-mini' }] },
          ],
        },
      ],
      themeFallbacks: [
        { field: 'theme', requested: 'plugin:demo.ocean:ocean', applied: 'system' },
      ],
      registrations: [
        configPreviewItem({ index: 0 }),
        configPreviewItem({
          index: 1,
          manifestId: 'demo.web',
          displayName: '资料库',
          kind: 'service',
          directory: 'D:\\Services\\web',
          directoryAvailable: false,
          directoryError: '目录不存在或不可读',
          manifestMatches: false,
          allowedDecisions: ['skip', 'relocate'],
          autoStartRequested: true,
        }),
      ],
    })
    const previewConfigImport = vi.fn().mockResolvedValue(preview)
    const port = pagesPort({ previewConfigImport })
    renderSettings(port)

    const parseButton = await screen.findByRole('button', { name: '解析并预览' })
    expect(parseButton).toBeDisabled()
    expect(parseButton).toHaveAccessibleDescription('请先选择配置文件或粘贴 JSON 内容。')

    const fileInput = screen.getByLabelText('选择配置文件')
    const file = new File([CONTENT], 'backup.json', { type: 'application/json' })
    fireEvent.change(fileInput, { target: { files: [file] } })
    expect(await screen.findByText('已读取文件：backup.json')).toBeInTheDocument()
    const box = screen.getByLabelText('配置 JSON 内容') as HTMLTextAreaElement
    await waitFor(() => expect(box.value).toBe(CONTENT))
    expect(parseButton).toBeEnabled()

    fireEvent.click(parseButton)
    await waitFor(() => expect(previewConfigImport).toHaveBeenCalledWith(CONTENT))

    expect(stepStates()).toEqual(['done', 'current', 'upcoming', 'upcoming'])
    expect(screen.getByRole('heading', { level: 3, name: '导入预览' })).toBeInTheDocument()
    expect(screen.getByText('v1.2（formatVersion 3）')).toBeInTheDocument()
    expect(screen.getByTitle(SAMPLE_TIME)).toHaveTextContent(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)

    const settingsCard = screen.getByRole('region', { name: '全局设置差异' })
    const applyToggle = within(settingsCard).getByRole('checkbox', { name: '应用全局设置' })
    expect(applyToggle).toBeChecked()
    expect(within(settingsCard).getByText('主题')).toBeInTheDocument()
    expect(within(settingsCard).getByText('Notion · Linear')).toBeInTheDocument()
    expect(within(settingsCard).getByText('Cyberpunk 2077')).toBeInTheDocument()
    expect(within(settingsCard).getByText('界面密度')).toBeInTheDocument()
    expect(within(settingsCard).getByText('标准')).toBeInTheDocument()
    expect(within(settingsCard).getByText('紧凑')).toBeInTheDocument()

    // 新模块字段有中文标签，对象值渲染为可读摘要而非原始 JSON
    expect(within(settingsCard).getByText('AI 网关')).toBeInTheDocument()
    expect(within(settingsCard).getByText('已启用 · 端口 17890 · 监听 127.0.0.1')).toBeInTheDocument()
    expect(within(settingsCard).getByText('通知渠道')).toBeInTheDocument()
    expect(
      within(settingsCard).getByText('桌面前哨（Windows 桌面通知 · 已启用）'),
    ).toBeInTheDocument()
    expect(within(settingsCard).getByText('模型路由')).toBeInTheDocument()
    expect(within(settingsCard).getByText('fast → Main / gpt-4o-mini')).toBeInTheDocument()
    expect(within(settingsCard).queryByText(/\{"/)).toBeNull()

    const fallback = screen.getByRole('status', { name: '插件主题回退' })
    expect(fallback).toHaveTextContent(
      '主题：请求 plugin:demo.ocean:ocean，回退为 跟随系统',
    )

    const registerList = screen.getByRole('region', { name: '登记项（2）' })
    expect(within(registerList).getByText('订单同步')).toBeInTheDocument()
    expect(within(registerList).getByText('资料库')).toBeInTheDocument()
    expect(within(registerList).getByText('目录缺失')).toBeInTheDocument()
    expect(within(registerList).getByText('可选处理：跳过 / 新增')).toBeInTheDocument()
    expect(within(registerList).getByText('可选处理：跳过 / 重新定位')).toBeInTheDocument()

    expect(screen.getByRole('button', { name: '下一步：冲突处理' })).toBeEnabled()
  })

  it('解析失败停留在解析步骤；凭据字段错误只显示后端说明，不回显敏感值', async () => {
    const previewConfigImport = vi
      .fn()
      .mockRejectedValueOnce(
        Object.assign(new Error('configuration is not valid JSON: unexpected token'), {
          code: 'validation',
          detail: 'invalid_json',
          retryable: false,
        }),
      )
      .mockRejectedValueOnce(
        Object.assign(
          new Error('credential field `settings.apiKey` must never appear in a config export'),
          { code: 'validation', detail: 'credentials_forbidden', retryable: false },
        ),
      )
      .mockResolvedValue(configImportPreview())
    const port = pagesPort({ previewConfigImport })
    renderSettings(port)

    await fillAndParse('{not json')
    expect(
      await screen.findByText('无法解析配置：configuration is not valid JSON: unexpected token'),
    ).toBeInTheDocument()
    expect(stepStates()).toEqual(['current', 'upcoming', 'upcoming', 'upcoming'])
    expect((screen.getByLabelText('配置 JSON 内容') as HTMLTextAreaElement).value).toBe(
      '{not json',
    )

    fireEvent.change(screen.getByLabelText('配置 JSON 内容'), {
      target: { value: '{"formatVersion":3,"settings":{"apiKey":"sk-secret-value"}}' },
    })
    fireEvent.click(screen.getByRole('button', { name: '解析并预览' }))
    const credentialAlert = await screen.findByRole('alert')
    expect(credentialAlert).toHaveTextContent(
      '无法解析配置：credential field `settings.apiKey` must never appear in a config export',
    )
    // 错误提示只复述后端说明（字段路径），不回显用户粘贴的凭据值
    expect(credentialAlert).not.toHaveTextContent('sk-secret-value')
    expect(stepStates()).toEqual(['current', 'upcoming', 'upcoming', 'upcoming'])

    fireEvent.click(screen.getByRole('button', { name: '解析并预览' }))
    expect(await screen.findByRole('heading', { level: 3, name: '导入预览' })).toBeInTheDocument()
    expect(previewConfigImport).toHaveBeenCalledTimes(3)
    expect(screen.getByText('配置中没有登记项。')).toBeInTheDocument()
    expect(screen.getByText('全局设置与当前一致，无需更改。')).toBeInTheDocument()
  })

  it('存在不支持的配置模块时阻止继续与应用', async () => {
    const preview = configImportPreview({
      previewToken: 'token-u',
      canApply: false,
      unsupportedModules: [
        {
          path: 'settings.gateway',
          reason: 'settings.gateway is not persisted or enforced by this backend yet',
        },
        {
          path: 'registrations[0].allowedInputRoots',
          reason: 'registrations[].allowedInputRoots is not persisted or enforced by this backend yet',
        },
      ],
      registrations: [configPreviewItem()],
    })
    const port = pagesPort({ previewConfigImport: vi.fn().mockResolvedValue(preview) })
    renderSettings(port)
    await fillAndParse()

    const alert = await screen.findByRole('alert', { name: '包含当前版本尚不支持的配置模块' })
    expect(alert).toHaveTextContent('settings.gateway')
    expect(alert).toHaveTextContent('registrations[0].allowedInputRoots')
    expect(alert).toHaveTextContent('2 项不支持')
    expect(alert).toHaveTextContent('本次导入不能应用')

    const next = screen.getByRole('button', { name: '下一步：冲突处理' })
    expect(next).toBeDisabled()
    expect(next).toHaveAccessibleDescription('存在不支持的配置模块，无法继续或应用。')
    fireEvent.click(next)
    expect(screen.getByRole('heading', { level: 3, name: '导入预览' })).toBeInTheDocument()
    expect(port.applyConfigImport).not.toHaveBeenCalled()

    fireEvent.click(screen.getByRole('button', { name: '上一步' }))
    expect(screen.getByRole('button', { name: '解析并预览' })).toBeInTheDocument()
  })

  it('冲突处理：按 allowedDecisions 选择，展示冲突与策略摘要，信任与自启默认关闭并阻断未确认项', async () => {
    const preview = configImportPreview({
      previewToken: 'token-1',
      settingsDiff: [{ field: 'density', current: 'comfortable', incoming: 'compact' }],
      registrations: [
        configPreviewItem({ index: 0 }),
        configPreviewItem({
          index: 1,
          manifestId: 'demo.notes',
          displayName: '笔记',
          directory: 'C:\\Old\\notes',
          existingRegistrationId: 'reg-notes',
          existingPath: 'C:\\Local\\notes',
          existingDirectoryAvailable: true,
          manifestIdConflict: {
            registrationId: 'reg-notes',
            manifestId: 'demo.notes',
            path: 'C:\\Local\\notes',
          },
          requiresTrustConfirmation: false,
          allowedDecisions: ['skip', 'update_policy', 'relocate'],
          hasSchedule: true,
          enabledSchedule: true,
          taskPolicy: {
            timeoutSeconds: 120,
            maxRetries: 2,
            retryIntervalSeconds: 30,
            stopGraceSeconds: 5,
            overlapPolicy: 'queue_one',
            maxParallelExecutions: 2,
          },
        }),
        configPreviewItem({
          index: 2,
          manifestId: 'demo.web',
          displayName: '资料库',
          kind: 'service',
          directory: 'C:\\Missing\\web',
          directoryAvailable: false,
          directoryError: '目录不存在或不可读',
          manifestMatches: false,
          pathConflict: {
            registrationId: 'reg-other',
            manifestId: 'other.web',
            path: 'C:\\Missing\\web',
          },
          requiresTrustConfirmation: true,
          autoStartRequested: true,
          allowedDecisions: ['skip', 'relocate'],
          servicePolicy: {
            autoStart: true,
            readyTimeoutSeconds: 30,
            maxRestarts: 3,
            restartBackoffSeconds: [5, 15],
            stableResetSeconds: 60,
            stopGraceSeconds: 10,
            autoRestart: true,
          },
        }),
      ],
    })
    const port = pagesPort({ previewConfigImport: vi.fn().mockResolvedValue(preview) })
    renderSettings(port)
    await fillAndParse()
    fireEvent.click(await screen.findByRole('button', { name: '下一步：冲突处理' }))

    expect(stepStates()).toEqual(['done', 'done', 'current', 'upcoming'])

    const orders = screen.getByRole('group', { name: '订单同步' })
    expect(within(orders).getByText('目录可用')).toBeInTheDocument()
    expect(within(orders).getByRole('radio', { name: '跳过' })).toBeChecked()
    expect(within(orders).getByRole('radio', { name: '新增' })).toBeEnabled()
    expect(within(orders).queryByRole('radio', { name: '仅更新策略' })).toBeNull()
    expect(within(orders).queryByRole('radio', { name: '重新定位' })).toBeNull()
    expect(within(orders).queryByRole('checkbox')).toBeNull()

    const notes = screen.getByRole('group', { name: '笔记' })
    expect(within(notes).getAllByText('已存在相同 Manifest ID')).toHaveLength(2)
    expect(
      within(notes).getByText('本机已有登记项 reg-notes，路径：C:\\Local\\notes。'),
    ).toBeInTheDocument()
    expect(within(notes).getByText('本机目录可用，可仅更新策略或重新定位。')).toBeInTheDocument()
    expect(within(notes).getByText('已启用')).toBeInTheDocument()
    expect(
      within(notes).getByText(
        '超时 120 秒 · 最多重试 2 次（间隔 30 秒）· 停止宽限 5 秒 · 重叠策略 排队等待 · 最大并行 2',
      ),
    ).toBeInTheDocument()
    expect(within(notes).getByRole('radio', { name: '仅更新策略' })).toBeEnabled()
    expect(within(notes).getByRole('radio', { name: '重新定位' })).toBeEnabled()
    expect(within(notes).queryByRole('radio', { name: '新增' })).toBeNull()

    const web = screen.getByRole('group', { name: '资料库' })
    expect(within(web).getByText('目录缺失')).toBeInTheDocument()
    expect(
      within(web).getByText('配置目录缺失或不可用：目录不存在或不可读'),
    ).toBeInTheDocument()
    expect(within(web).getAllByText('路径已被占用')).toHaveLength(2)
    expect(
      within(web).getByText('目录已被登记项 reg-other（Manifest ID：other.web）占用，不能用不同 ID 覆盖。'),
    ).toBeInTheDocument()
    expect(
      within(web).getByText('目录中的 manifest 与配置不一致，不能按配置直接新增。'),
    ).toBeInTheDocument()
    expect(
      within(web).getByText('配置请求随客户端启动，必须单独确认；未确认时导入后保持关闭。'),
    ).toBeInTheDocument()
    expect(
      within(web).getByText(
        '随客户端启动：是 · 就绪超时 30 秒 · 最大重启 3 次 · 重启退避 5, 15 秒 · 稳定重置 60 秒 · 停止宽限 10 秒 · 自动重启：是',
      ),
    ).toBeInTheDocument()

    // 新增必须确认信任，默认不勾选
    fireEvent.click(within(orders).getByRole('radio', { name: '新增' }))
    const trust = within(orders).getByRole('checkbox', { name: /我确认信任此扩展包/ })
    expect(trust).not.toBeChecked()
    const next = screen.getByRole('button', { name: '下一步：确认' })
    expect(next).toBeDisabled()
    expect(next).toHaveAccessibleDescription('“订单同步”需要先勾选信任确认。')
    fireEvent.click(trust)
    expect(trust).toBeChecked()
    expect(next).toBeEnabled()

    // 重新定位需要目录与信任确认；自启单独确认，默认关闭
    fireEvent.click(within(web).getByRole('radio', { name: '重新定位' }))
    const dirInput = within(web).getByLabelText('新的扩展包目录') as HTMLInputElement
    expect(dirInput.value).toBe('C:\\Missing\\web')
    fireEvent.change(dirInput, { target: { value: '   ' } })
    expect(next).toBeDisabled()
    expect(next).toHaveAccessibleDescription('“资料库”选择重新定位时必须填写新的扩展包目录。')
    fireEvent.change(dirInput, { target: { value: ' D:\\Services\\web ' } })
    const webTrust = within(web).getByRole('checkbox', { name: /我确认信任此扩展包/ })
    const webAutoStart = within(web).getByRole('checkbox', {
      name: '我确认允许该服务随客户端启动。',
    })
    expect(webTrust).not.toBeChecked()
    expect(webAutoStart).not.toBeChecked()
    expect(next).toBeDisabled()
    expect(next).toHaveAccessibleDescription('“资料库”需要先勾选信任确认。')
    fireEvent.click(webTrust)
    fireEvent.click(webAutoStart)
    expect(webTrust).toBeChecked()
    expect(webAutoStart).toBeChecked()
    expect(next).toBeEnabled()

    // 跳过缺失目录项只影响缺失目录的登记项
    fireEvent.click(screen.getByRole('button', { name: '跳过缺失目录项' }))
    expect(within(web).getByRole('radio', { name: '跳过' })).toBeChecked()
    expect(within(web).queryByLabelText('新的扩展包目录')).toBeNull()
    expect(within(orders).getByRole('radio', { name: '新增' })).toBeChecked()

    // 全部跳过重置所有选择
    fireEvent.click(screen.getByRole('button', { name: '全部跳过' }))
    expect(within(orders).getByRole('radio', { name: '跳过' })).toBeChecked()
    expect(within(orders).queryByRole('checkbox')).toBeNull()

    fireEvent.click(screen.getByRole('button', { name: '上一步' }))
    expect(screen.getByRole('heading', { level: 3, name: '导入预览' })).toBeInTheDocument()
  })

  it('确认并应用：按选择生成请求，成功展示回执、刷新导航与外观并可继续导入', async () => {
    const loadNavigation = vi.fn().mockResolvedValue(navSnapshot())
    const loadThemeCatalog = vi.fn().mockResolvedValue(themeCatalog())
    const shell = basePort({ loadNavigation, loadThemeCatalog })
    const preview = configImportPreview({
      previewToken: 'token-apply',
      settingsDiff: [{ field: 'theme', current: 'system', incoming: 'cyberpunk-2077' }],
      registrations: [
        configPreviewItem({ index: 0 }),
        configPreviewItem({
          index: 1,
          manifestId: 'demo.notes',
          displayName: '笔记',
          existingRegistrationId: 'reg-notes',
          existingPath: 'C:\\Local\\notes',
          existingDirectoryAvailable: true,
          manifestIdConflict: {
            registrationId: 'reg-notes',
            manifestId: 'demo.notes',
            path: 'C:\\Local\\notes',
          },
          requiresTrustConfirmation: false,
          allowedDecisions: ['skip', 'update_policy', 'relocate'],
        }),
        configPreviewItem({
          index: 2,
          manifestId: 'demo.web',
          displayName: '资料库',
          kind: 'service',
          directory: 'D:\\Services\\web',
          directoryAvailable: false,
          directoryError: '目录不存在或不可读',
          manifestMatches: false,
          requiresTrustConfirmation: true,
          autoStartRequested: true,
          allowedDecisions: ['skip', 'relocate'],
        }),
      ],
    })
    const applyConfigImport = vi.fn().mockResolvedValue(
      configImportResult({
        revision: 9,
        appliedSettings: true,
        registrations: [
          configAppliedItem({
            index: 0,
            manifestId: 'demo.orders',
            action: 'add',
            registrationId: 'reg-orders',
            directory: 'C:\\Scripts\\orders',
            trusted: true,
            autoStart: false,
          }),
          configAppliedItem({
            index: 1,
            manifestId: 'demo.notes',
            action: 'skip',
            registrationId: undefined,
            directory: undefined,
            trusted: false,
            autoStart: false,
          }),
          configAppliedItem({
            index: 2,
            manifestId: 'demo.web',
            action: 'relocate',
            registrationId: 'reg-web',
            directory: 'D:\\Services\\web',
            trusted: true,
            autoStart: true,
          }),
        ],
        suppressedAutoStart: ['demo.web'],
      }),
    )
    const port = pagesPort({
      previewConfigImport: vi.fn().mockResolvedValue(preview),
      applyConfigImport,
    })
    renderSettings(port, shell)
    await waitFor(() => expect(loadNavigation).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(loadThemeCatalog).toHaveBeenCalledTimes(1))

    await fillAndParse()
    fireEvent.click(await screen.findByRole('button', { name: '下一步：冲突处理' }))

    const orders = screen.getByRole('group', { name: '订单同步' })
    fireEvent.click(within(orders).getByRole('radio', { name: '新增' }))
    fireEvent.click(within(orders).getByRole('checkbox', { name: /我确认信任此扩展包/ }))

    const notes = screen.getByRole('group', { name: '笔记' })
    fireEvent.click(within(notes).getByRole('radio', { name: '仅更新策略' }))

    const web = screen.getByRole('group', { name: '资料库' })
    fireEvent.click(within(web).getByRole('radio', { name: '重新定位' }))
    fireEvent.change(within(web).getByLabelText('新的扩展包目录'), {
      target: { value: 'D:\\Services\\web' },
    })
    fireEvent.click(within(web).getByRole('checkbox', { name: /我确认信任此扩展包/ }))
    fireEvent.click(
      within(web).getByRole('checkbox', { name: '我确认允许该服务随客户端启动。' }),
    )

    fireEvent.click(screen.getByRole('button', { name: '下一步：确认' }))
    expect(stepStates()).toEqual(['done', 'done', 'done', 'current'])
    expect(screen.getByRole('heading', { level: 3, name: '确认导入' })).toBeInTheDocument()
    expect(screen.getByText('全局设置：应用 1 项变更')).toBeInTheDocument()
    expect(screen.getByText('订单同步：新增')).toBeInTheDocument()
    expect(screen.getByText('笔记：仅更新策略')).toBeInTheDocument()
    expect(screen.getByText('资料库：重新定位')).toBeInTheDocument()
    expect(screen.getByText('新目录：D:\\Services\\web')).toBeInTheDocument()
    expect(screen.getByText('随客户端启动：已确认开启')).toBeInTheDocument()
    expect(screen.getAllByText('已确认信任')).toHaveLength(2)

    fireEvent.click(screen.getByRole('button', { name: '应用导入' }))
    await waitFor(() => expect(applyConfigImport).toHaveBeenCalledTimes(1))
    expect(applyConfigImport).toHaveBeenCalledWith({
      content: CONTENT,
      previewToken: 'token-apply',
      applySettings: true,
      decisions: [
        { index: 0, action: 'add', trustConfirmed: true, autoStartConfirmed: false },
        { index: 1, action: 'update_policy', trustConfirmed: false, autoStartConfirmed: false },
        { index: 2, action: 'relocate', directory: 'D:\\Services\\web', trustConfirmed: true, autoStartConfirmed: true },
      ],
    })

    expect(await screen.findByRole('heading', { level: 3, name: '导入完成' })).toBeInTheDocument()
    expect(
      screen.getByText('所选配置已在一个事务中应用；导入不会启动任何脚本或服务。'),
    ).toBeInTheDocument()
    expect(screen.getByText('全局设置：已应用')).toBeInTheDocument()
    expect(screen.getByText('订单同步：新增')).toBeInTheDocument()
    expect(screen.getByText('reg-orders')).toBeInTheDocument()
    expect(screen.getByText('笔记：跳过')).toBeInTheDocument()
    expect(screen.getByText('资料库：重新定位')).toBeInTheDocument()
    expect(screen.getByText('D:\\Services\\web')).toBeInTheDocument()
    expect(screen.getAllByText('信任状态：已确认信任')).toHaveLength(2)
    expect(screen.getByText('随客户端启动：已开启')).toBeInTheDocument()
    expect(
      screen.getByText('以下服务的随客户端启动未确认，导入后保持关闭'),
    ).toBeInTheDocument()
    expect(screen.getByText('资料库')).toBeInTheDocument()

    await waitFor(() => expect(loadNavigation).toHaveBeenCalledTimes(2))
    await waitFor(() => expect(loadThemeCatalog).toHaveBeenCalledTimes(2))

    fireEvent.click(screen.getByRole('button', { name: '继续导入其他配置' }))
    expect(await screen.findByRole('button', { name: '解析并预览' })).toBeDisabled()
    expect((screen.getByLabelText('配置 JSON 内容') as HTMLTextAreaElement).value).toBe('')
    expect(screen.queryByRole('heading', { level: 3, name: '导入完成' })).toBeNull()
    expect(stepStates()).toEqual(['current', 'upcoming', 'upcoming', 'upcoming'])
  })

  it('关闭“应用全局设置”后请求 applySettings=false；全部跳过时禁用应用并可返回调整', async () => {
    const preview = configImportPreview({
      previewToken: 'token-2',
      settingsDiff: [{ field: 'density', current: 'comfortable', incoming: 'compact' }],
      registrations: [configPreviewItem()],
    })
    const applyConfigImport = vi.fn().mockResolvedValue(
      configImportResult({
        appliedSettings: false,
        registrations: [
          configAppliedItem({
            index: 0,
            action: 'skip',
            registrationId: undefined,
            directory: undefined,
            trusted: false,
            autoStart: false,
          }),
        ],
      }),
    )
    const port = pagesPort({
      previewConfigImport: vi.fn().mockResolvedValue(preview),
      applyConfigImport,
    })
    renderSettings(port)
    await fillAndParse()

    const toggle = await screen.findByRole('checkbox', { name: '应用全局设置' })
    expect(toggle).toBeChecked()
    fireEvent.click(toggle)
    expect(toggle).not.toBeChecked()

    fireEvent.click(screen.getByRole('button', { name: '下一步：冲突处理' }))
    fireEvent.click(await screen.findByRole('button', { name: '下一步：确认' }))

    const apply = screen.getByRole('button', { name: '应用导入' })
    expect(apply).toBeDisabled()
    expect(apply).toHaveAccessibleDescription('没有可应用的变更。')
    expect(screen.getByText('全局设置：不应用')).toBeInTheDocument()
    expect(screen.getByText('订单同步：跳过')).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '返回调整选择' }))
    const orders = await screen.findByRole('group', { name: '订单同步' })
    fireEvent.click(within(orders).getByRole('radio', { name: '新增' }))
    fireEvent.click(within(orders).getByRole('checkbox', { name: /我确认信任此扩展包/ }))
    fireEvent.click(screen.getByRole('button', { name: '下一步：确认' }))
    fireEvent.click(screen.getByRole('button', { name: '应用导入' }))

    await waitFor(() => expect(applyConfigImport).toHaveBeenCalledTimes(1))
    expect(applyConfigImport).toHaveBeenCalledWith({
      content: CONTENT,
      previewToken: 'token-2',
      applySettings: false,
      decisions: [{ index: 0, action: 'add', trustConfirmed: true, autoStartConfirmed: false }],
    })
    expect(await screen.findByText('全局设置：未应用')).toBeInTheDocument()
  })

  it('应用返回 preview_stale 时提示已过期并重新预览，重新确认后使用新令牌应用', async () => {
    const applyConfigImport = vi
      .fn()
      .mockRejectedValueOnce(staleError())
      .mockResolvedValue(
        configImportResult({
          appliedSettings: false,
          registrations: [
            configAppliedItem({
              index: 0,
              manifestId: 'demo.orders',
              action: 'add',
              registrationId: 'reg-2',
            }),
          ],
        }),
      )
    const previewConfigImport = vi
      .fn()
      .mockResolvedValueOnce(
        configImportPreview({ previewToken: 'token-old', registrations: [configPreviewItem()] }),
      )
      .mockResolvedValue(
        configImportPreview({ previewToken: 'token-new', registrations: [configPreviewItem()] }),
      )
    const port = pagesPort({ previewConfigImport, applyConfigImport })
    renderSettings(port)
    await fillAndParse()
    fireEvent.click(await screen.findByRole('button', { name: '下一步：冲突处理' }))
    const orders = await screen.findByRole('group', { name: '订单同步' })
    fireEvent.click(within(orders).getByRole('radio', { name: '新增' }))
    fireEvent.click(within(orders).getByRole('checkbox', { name: /我确认信任此扩展包/ }))
    fireEvent.click(screen.getByRole('button', { name: '下一步：确认' }))
    fireEvent.click(screen.getByRole('button', { name: '应用导入' }))

    const alert = await screen.findByRole('alert', { name: '预览已过期' })
    expect(alert).toHaveTextContent(
      '自上次预览以来配置或扩展包发生了变化，本次没有写入任何内容。请重新预览后再确认。',
    )
    expect(applyConfigImport).toHaveBeenCalledTimes(1)
    expect(screen.queryByRole('heading', { level: 3, name: '导入完成' })).toBeNull()

    fireEvent.click(within(alert).getByRole('button', { name: '重新预览' }))
    await waitFor(() => expect(previewConfigImport).toHaveBeenCalledTimes(2))
    expect(previewConfigImport).toHaveBeenLastCalledWith(CONTENT)
    expect(await screen.findByRole('heading', { level: 3, name: '导入预览' })).toBeInTheDocument()
    expect(
      screen.getByText('已重新生成预览；之前的处理选择已重置，请重新确认。'),
    ).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '下一步：冲突处理' }))
    const ordersAgain = await screen.findByRole('group', { name: '订单同步' })
    expect(within(ordersAgain).getByRole('radio', { name: '跳过' })).toBeChecked()
    fireEvent.click(within(ordersAgain).getByRole('radio', { name: '新增' }))
    fireEvent.click(within(ordersAgain).getByRole('checkbox', { name: /我确认信任此扩展包/ }))
    fireEvent.click(screen.getByRole('button', { name: '下一步：确认' }))
    fireEvent.click(screen.getByRole('button', { name: '应用导入' }))

    await waitFor(() => expect(applyConfigImport).toHaveBeenCalledTimes(2))
    expect(applyConfigImport).toHaveBeenLastCalledWith({
      content: CONTENT,
      previewToken: 'token-new',
      applySettings: false,
      decisions: [{ index: 0, action: 'add', trustConfirmed: true, autoStartConfirmed: false }],
    })
    expect(await screen.findByRole('heading', { level: 3, name: '导入完成' })).toBeInTheDocument()
  })

  it('应用校验失败时展示错误并可返回冲突处理调整选择', async () => {
    const applyConfigImport = vi.fn().mockRejectedValue(
      Object.assign(
        new Error('package at `C:\\Scripts\\orders` is `demo.other` (task), expected `demo.orders` (task)'),
        { code: 'validation', detail: 'manifest_mismatch', retryable: false },
      ),
    )
    const port = pagesPort({
      previewConfigImport: vi
        .fn()
        .mockResolvedValue(
          configImportPreview({ previewToken: 'token-v', registrations: [configPreviewItem()] }),
        ),
      applyConfigImport,
    })
    renderSettings(port)
    await fillAndParse()
    fireEvent.click(await screen.findByRole('button', { name: '下一步：冲突处理' }))
    const orders = await screen.findByRole('group', { name: '订单同步' })
    fireEvent.click(within(orders).getByRole('radio', { name: '新增' }))
    fireEvent.click(within(orders).getByRole('checkbox', { name: /我确认信任此扩展包/ }))
    fireEvent.click(screen.getByRole('button', { name: '下一步：确认' }))
    fireEvent.click(screen.getByRole('button', { name: '应用导入' }))

    expect(await screen.findByText(/^应用导入失败：package at/)).toBeInTheDocument()
    expect(screen.queryByRole('heading', { level: 3, name: '导入完成' })).toBeNull()
    expect(screen.queryByRole('alert', { name: '预览已过期' })).toBeNull()

    fireEvent.click(screen.getByRole('button', { name: '返回调整选择' }))
    const ordersAgain = await screen.findByRole('group', { name: '订单同步' })
    expect(within(ordersAgain).getByRole('radio', { name: '新增' })).toBeChecked()
    expect(screen.queryByText(/^应用导入失败/)).toBeNull()
  })

  it('仅应用全局设置：没有登记项时可继续；应用进行中显示进行中文案并锁定按钮', async () => {
    const deferred: { resolve?: (value: ReturnType<typeof configImportResult>) => void } = {}
    const applyConfigImport = vi.fn(
      () =>
        new Promise<ReturnType<typeof configImportResult>>((resolve) => {
          deferred.resolve = resolve
        }),
    )
    const port = pagesPort({
      previewConfigImport: vi
        .fn()
        .mockResolvedValue(
          configImportPreview({
            previewToken: 'token-settings',
            settingsDiff: [{ field: 'density', current: 'comfortable', incoming: 'compact' }],
          }),
        ),
      applyConfigImport,
    })
    renderSettings(port)
    await fillAndParse()
    fireEvent.click(await screen.findByRole('button', { name: '下一步：冲突处理' }))
    expect(await screen.findByText('配置中没有登记项。')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '下一步：确认' }))
    expect(screen.getByText('全局设置：应用 1 项变更')).toBeInTheDocument()
    expect(screen.getByText('没有登记项需要处理。')).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '应用导入' }))
    const pending = await screen.findByRole('button', { name: '正在应用导入…' })
    expect(pending).toBeDisabled()
    expect(applyConfigImport).toHaveBeenCalledWith({
      content: CONTENT,
      previewToken: 'token-settings',
      applySettings: true,
      decisions: [],
    })

    deferred.resolve?.(configImportResult({ appliedSettings: true }))
    expect(await screen.findByRole('heading', { level: 3, name: '导入完成' })).toBeInTheDocument()
    expect(screen.getByText('全局设置：已应用')).toBeInTheDocument()
    expect(screen.getByText('没有登记项被处理。')).toBeInTheDocument()
  })
})
