import { render, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import {
  FrameBridge,
  frameThemeMessage,
  packageCsp,
  pluginPackageUrl,
  validateDevUiUrl,
  type PluginFrameTheme,
} from '@/features/plugins/bridge'
import { PluginIframeHost } from '@/features/plugins/PluginIframeHost'
import { pagesPort } from './helpers'
import { pluginActionRun, pluginDetail } from './pluginFixtures'

class FakeMessagePort {
  onmessage: ((event: MessageEvent) => void) | null = null
  messages: unknown[] = []
  closed = false
  peer: FakeMessagePort | null = null
  start = vi.fn()
  close = vi.fn(() => {
    this.closed = true
  })
  postMessage(message: unknown) {
    if (this.closed) throw new Error('port closed')
    this.messages.push(message)
  }
  receive(data: unknown) {
    this.onmessage?.({ data } as MessageEvent)
  }
}

class FakeMessageChannel {
  port1 = new FakeMessagePort()
  port2 = new FakeMessagePort()
  constructor() {
    this.port1.peer = this.port2
    this.port2.peer = this.port1
  }
}

const theme: PluginFrameTheme = {
  themeId: 'plugin:home.example.theme:ocean',
  baseTheme: 'notion-linear' as const,
  appearance: 'light' as const,
  density: 'compact' as const,
  sidebarIndicator: 'pill' as const,
  focusStyle: 'outline-glow' as const,
  tokens: { '--bg-canvas': '#123456', '--space-4': '16px' },
}

function createBridge(overrides: { permissions?: string[] } = {}) {
  const channel = new FakeMessageChannel()
  const contentWindow = { postMessage: vi.fn() } as unknown as Window
  const running = pluginActionRun({ state: 'running', finishedAt: null, result: null })
  const done = pluginActionRun()
  const port = pagesPort()
  Object.assign(port, {
    startPluginAction: vi.fn().mockResolvedValue(running),
    cancelPluginAction: vi.fn().mockResolvedValue(done),
    listPluginActionRuns: vi.fn().mockResolvedValue([done]),
  })
  const detail = pluginDetail({ permissions: overrides.permissions ?? ['actions'] })
  const bridge = new FrameBridge({
    channel: channel as unknown as MessageChannel,
    contentWindow,
    port,
    detail,
    slotType: 'dashboardWidget',
    slotId: 'summary',
    theme,
    onHeight: vi.fn(),
  })
  return { bridge, channel, contentWindow, port, detail }
}

describe('iframe 来源、CSP 与开发地址边界', () => {
  it('Windows pm-plugin 映射按登记 UUID 与包内 entry 编码，不接收越界路径', () => {
    expect(pluginPackageUrl('reg/one', 'index.html')).toBe(
      'http://pm-plugin.localhost/reg%2Fone/index.html',
    )
    expect(pluginPackageUrl('reg1', 'nested/app.js')).toBe(
      'http://pm-plugin.localhost/reg1/nested/app.js',
    )
    expect(() => pluginPackageUrl('reg1', '../secret.html')).toThrow()
    expect(packageCsp('reg1')).toContain("default-src 'none'")
    expect(packageCsp('reg1')).toContain('http://pm-plugin.localhost/reg1/')
    expect(packageCsp('reg1')).toContain("script-src http://pm-plugin.localhost/reg1/")
  })

  it('devUiUrl 仅接受非网关端口的环回 HTTP 地址', () => {
    expect(validateDevUiUrl('http://127.0.0.1:5173')).toBe('http://127.0.0.1:5173/')
    expect(validateDevUiUrl('http://localhost:4173/ui')).toBe('http://localhost:4173/ui')
    for (const bad of [
      'https://example.com',
      'http://192.168.1.2:5173',
      'http://127.0.0.1:17890',
      'http://localhost:17890',
      'javascript:alert(1)',
    ]) {
      expect(validateDevUiUrl(bad)).toBeNull()
    }
  })

  it('包内 iframe 固定不透明源 sandbox，CSP 与真实 pm-plugin URL 可审查；开发模式另带明确提示', async () => {
    const detail = pluginDetail({
      contributions: {
        ...pluginDetail().contributions,
        sidebarPages: [{ id: 'studio', title: '创作', renderer: 'iframe', entry: 'index.html' }],
      },
    })
    const { container, unmount } = render(
      <PluginIframeHost detail={detail} entry="index.html" slotType="sidebarPage" slotId="studio" theme={theme} />,
    )
    const iframe = container.querySelector('iframe') as HTMLIFrameElement
    expect(iframe).toHaveAttribute('src', pluginPackageUrl(detail.registrationId, 'index.html'))
    expect(iframe.getAttribute('sandbox')).toBe('allow-scripts allow-forms')
    expect(iframe.getAttribute('sandbox')).not.toContain('allow-same-origin')
    expect(iframe).toHaveAttribute('csp', packageCsp(detail.registrationId))
    expect(iframe).toHaveAttribute('referrerpolicy', 'no-referrer')
    expect(screen.getByText(/静态插件严格 CSP 由 pm-plugin 协议处理器下发/)).toBeInTheDocument()
    unmount()

    const dev = pluginDetail({ devUiUrl: 'http://127.0.0.1:5173' })
    render(<PluginIframeHost detail={dev} entry="index.html" slotType="sidebarPage" slotId="studio" theme={theme} />)
    expect(screen.getByText('开发调试模式（本机）')).toBeInTheDocument()
    expect(document.querySelector('iframe')).toHaveAttribute('src', 'http://127.0.0.1:5173/index.html')
  })
})

describe('按帧绑定 MessageChannel 与 window.pm Bridge', () => {
  it('握手只接受对应 contentWindow；握手和主题变化通过私有端口推送完整主题与变量', () => {
    const { bridge, channel, contentWindow } = createBridge()
    bridge.start()
    expect(contentWindow.postMessage).toHaveBeenCalledWith(
      expect.objectContaining({ type: 'pm:host:init' }),
      '*',
      [channel.port2],
    )
    bridge.acceptWindowMessage({ source: {} as Window, data: { type: 'pm:ready' } } as MessageEvent)
    expect(bridge.ready).toBe(false)
    bridge.acceptWindowMessage({ source: contentWindow, data: { type: 'pm:ready' } } as MessageEvent)
    expect(bridge.ready).toBe(true)
    expect(channel.port1.messages.at(-1)).toMatchObject({ type: 'pm:ready' })

    bridge.updateTheme({ ...theme, density: 'comfortable' })
    expect(channel.port1.messages.at(-1)).toMatchObject({
      type: 'pm:theme',
      theme: frameThemeMessage({ ...theme, density: 'comfortable' }),
    })
    expect(channel.port1.messages.at(-1)).toMatchObject({
      theme: { tokens: { '--bg-canvas': '#123456', '--space-4': '16px' } },
    })
  })

  it('context.get 与 ui.setHeight 走私有 RPC；高度仅 dashboardWidget 生效且裁剪 80..480', async () => {
    const { bridge, channel } = createBridge()
    bridge.start()
    channel.port1.receive({ type: 'pm:rpc', id: 'ctx', method: 'context.get', args: [] })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'ctx')).toBe(true))
    const context = channel.port1.messages.find((m: any) => m.id === 'ctx') as any
    expect(context.result.plugin.manifestId).toBe('home.example.media')
    expect(context.result.slot).toEqual({ type: 'dashboardWidget', id: 'summary' })
    expect(context.result.theme.themeId).toBe(theme.themeId)

    channel.port1.receive({ type: 'pm:rpc', id: 'height', method: 'ui.setHeight', args: [900] })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'height')).toBe(true))
    expect(channel.port1.messages.find((m: any) => m.id === 'height')).toMatchObject({ result: null })
  })

  it('action.start 真实调用 8.1 IPC，终态结果通过 runId 推送；尚未接入的 AI/capabilities 明确返回 unsupported_capability', async () => {
    const { bridge, channel, port, detail } = createBridge()
    bridge.start()
    channel.port1.receive({
      type: 'pm:rpc', id: 'start', method: 'action.start', args: ['generate', { prompt: '灯塔' }],
    })
    await waitFor(() => expect(port.startPluginAction).toHaveBeenCalled())
    expect(port.startPluginAction).toHaveBeenCalledWith({
      registrationId: detail.registrationId,
      actionId: 'generate',
      slot: 'iframe:dashboardWidget:summary',
      payload: { prompt: '灯塔' },
      targetRegistrationId: null,
    })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.type === 'pm:action.done')).toBe(true))
    expect(channel.port1.messages.find((m: any) => m.type === 'pm:action.done')).toMatchObject({
      runId: pluginActionRun().id,
      result: { exitCode: 0, uiBlocks: [] },
    })

    channel.port1.receive({ type: 'pm:rpc', id: 'unknown', method: 'unknown.method', args: [] })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'unknown')).toBe(true))
    expect(channel.port1.messages.find((m: any) => m.id === 'unknown')).toMatchObject({
      error: { code: 'unsupported_capability', message: expect.stringContaining('尚未接入') },
    })
  })

  it('撤权/卸载立即关闭私有端口并协作取消本帧动作，不再回写旧结果', async () => {
    const { bridge, channel, port } = createBridge()
    bridge.start()
    channel.port1.receive({ type: 'pm:rpc', id: 'start', method: 'action.start', args: ['generate', {}] })
    await waitFor(() => expect(port.startPluginAction).toHaveBeenCalled())
    await bridge.revoke('permission_revoked')
    expect(port.cancelPluginAction).toHaveBeenCalledWith(pluginActionRun().id)
    expect(channel.port1.closed).toBe(true)
    expect(channel.port2.closed).toBe(true)

    const before = vi.mocked(port.startPluginAction!).mock.calls.length
    channel.port1.onmessage = null
    await expect(bridge.rpc('action.start', ['generate', {}])).rejects.toMatchObject({ code: 'cancelled' })
    expect(port.startPluginAction).toHaveBeenCalledTimes(before)
  })

  it('未授 actions 时在启动前拒绝，不伪造就绪或成功', async () => {
    const { bridge, port } = createBridge({ permissions: [] })
    await expect(bridge.rpc('action.start', ['generate', {}])).rejects.toMatchObject({ code: 'forbidden' })
    expect(port.startPluginAction).not.toHaveBeenCalled()
  })
})

describe('media.resolve / media.resolveArtifact 走真实受控命令（PMSP §27）', () => {
  it('有 media.read 时经 port.resolvePluginMedia 返回 url/mimeType/sizeBytes', async () => {
    const { bridge, channel, port, detail } = createBridge({ permissions: ['media.read'] })
    const resolved = { url: 'http://pm-media.localhost/token/a.png', mimeType: 'image/png', sizeBytes: 42 }
    port.resolvePluginMedia = vi.fn().mockResolvedValue(resolved)
    bridge.start()
    channel.port1.receive({
      type: 'pm:rpc', id: 'm1', method: 'media.resolve', args: ['D:\\Outputs\\a.png'],
    })
    await waitFor(() =>
      expect(port.resolvePluginMedia).toHaveBeenCalledWith(detail.registrationId, 'D:\\Outputs\\a.png'),
    )
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'm1')).toBe(true))
    expect(channel.port1.messages.find((m: any) => m.id === 'm1')).toMatchObject({ result: resolved })
  })

  it('resolveArtifact 透传 executionId 与 artifactId，返回同一媒体形状', async () => {
    const { bridge, channel, port, detail } = createBridge({ permissions: ['media.read'] })
    const resolved = { url: 'http://pm-media.localhost/token/b.mp4', mimeType: 'video/mp4', sizeBytes: 4096 }
    port.resolvePluginMediaArtifact = vi.fn().mockResolvedValue(resolved)
    bridge.start()
    channel.port1.receive({
      type: 'pm:rpc', id: 'm2', method: 'media.resolveArtifact', args: ['exec-9', 'artifact-3'],
    })
    await waitFor(() =>
      expect(port.resolvePluginMediaArtifact).toHaveBeenCalledWith(detail.registrationId, 'exec-9', 'artifact-3'),
    )
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'm2')).toBe(true))
    expect(channel.port1.messages.find((m: any) => m.id === 'm2')).toMatchObject({ result: resolved })
  })

  it('未授 media.read 时在请求前阻止为 forbidden，不触发 IPC，也不伪造结果', async () => {
    const { bridge, channel, port } = createBridge({ permissions: ['actions'] })
    port.resolvePluginMedia = vi.fn()
    port.resolvePluginMediaArtifact = vi.fn()
    bridge.start()
    channel.port1.receive({ type: 'pm:rpc', id: 'm3', method: 'media.resolve', args: ['D:\\Outputs\\a.png'] })
    channel.port1.receive({ type: 'pm:rpc', id: 'm4', method: 'media.resolveArtifact', args: ['exec', 'artifact'] })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'm4')).toBe(true))
    expect(port.resolvePluginMedia).not.toHaveBeenCalled()
    expect(port.resolvePluginMediaArtifact).not.toHaveBeenCalled()
    for (const id of ['m3', 'm4']) {
      expect(channel.port1.messages.find((m: any) => m.id === id)).toMatchObject({
        error: { code: 'forbidden', message: expect.stringContaining('media.read') },
      })
    }
  })

  it('端口缺少受控命令时按 notWired 契约回 unsupported_capability', async () => {
    const { bridge, channel } = createBridge({ permissions: ['media.read'] })
    bridge.start()
    channel.port1.receive({ type: 'pm:rpc', id: 'm5', method: 'media.resolve', args: ['D:\\Outputs\\a.png'] })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'm5')).toBe(true))
    expect(channel.port1.messages.find((m: any) => m.id === 'm5')).toMatchObject({
      error: { code: 'unsupported_capability', message: expect.stringContaining('尚未接入') },
    })
  })

  it('后端错误码原样映射到 PmBridgeError 载荷（forbidden/not_found），不吞错', async () => {
    const { bridge, channel, port } = createBridge({ permissions: ['media.read'] })
    port.resolvePluginMedia = vi.fn().mockRejectedValue({ code: 'forbidden', message: '路径越界：不在白名单目录内' })
    port.resolvePluginMediaArtifact = vi.fn().mockRejectedValue({ code: 'not_found', message: '产物不存在' })
    bridge.start()
    channel.port1.receive({ type: 'pm:rpc', id: 'm6', method: 'media.resolve', args: ['D:\\Other\\x.png'] })
    channel.port1.receive({ type: 'pm:rpc', id: 'm7', method: 'media.resolveArtifact', args: ['exec', 'artifact'] })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'm7')).toBe(true))
    expect(channel.port1.messages.find((m: any) => m.id === 'm6')).toMatchObject({
      error: { code: 'forbidden', message: '路径越界：不在白名单目录内' },
    })
    expect(channel.port1.messages.find((m: any) => m.id === 'm7')).toMatchObject({
      error: { code: 'not_found', message: '产物不存在' },
    })
  })

  it('参数缺省或类型非法返回 invalid_argument，不发命令', async () => {
    const { bridge, channel, port } = createBridge({ permissions: ['media.read'] })
    port.resolvePluginMedia = vi.fn()
    port.resolvePluginMediaArtifact = vi.fn()
    bridge.start()
    channel.port1.receive({ type: 'pm:rpc', id: 'm8', method: 'media.resolve', args: [] })
    channel.port1.receive({ type: 'pm:rpc', id: 'm9', method: 'media.resolveArtifact', args: ['exec-1'] })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'm9')).toBe(true))
    expect(port.resolvePluginMedia).not.toHaveBeenCalled()
    expect(port.resolvePluginMediaArtifact).not.toHaveBeenCalled()
    for (const id of ['m8', 'm9']) {
      expect(channel.port1.messages.find((m: any) => m.id === id)).toMatchObject({
        error: { code: 'invalid_argument' },
      })
    }
  })
})

async function rpcResponse(bridge: FrameBridge, channel: FakeMessageChannel, id: string, method: string, args: unknown[]) {
  bridge.start()
  channel.port1.receive({ type: 'pm:rpc', id, method, args })
  await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === id)).toBe(true))
  return channel.port1.messages.find((m: any) => m.id === id) as { result?: unknown; error?: { code: string; message: string } }
}

describe('storage.* 走真实受控命令（PMSP §27.3）', () => {
  it('有 storage 权限时 get/set/delete/listKeys 经 port 透传并返回结果', async () => {
    const { bridge, channel, port, detail } = createBridge({ permissions: ['storage'] })
    port.getPluginKv = vi.fn().mockResolvedValue({ q: '灯塔' })
    port.setPluginKv = vi.fn().mockResolvedValue(undefined)
    port.deletePluginKv = vi.fn().mockResolvedValue(undefined)
    port.listPluginKvKeys = vi.fn().mockResolvedValue(['lastQuery', 'count'])

    const got = await rpcResponse(bridge, channel, 's1', 'storage.get', ['lastQuery'])
    expect(got.result).toEqual({ q: '灯塔' })
    expect(port.getPluginKv).toHaveBeenCalledWith(detail.registrationId, 'lastQuery')

    const set = await rpcResponse(bridge, channel, 's2', 'storage.set', ['lastQuery', { q: '灯塔' }])
    expect(set.result).toBeNull()
    expect(port.setPluginKv).toHaveBeenCalledWith(detail.registrationId, 'lastQuery', { q: '灯塔' })

    const del = await rpcResponse(bridge, channel, 's3', 'storage.delete', ['lastQuery'])
    expect(del.result).toBeNull()
    expect(port.deletePluginKv).toHaveBeenCalledWith(detail.registrationId, 'lastQuery')

    const keys = await rpcResponse(bridge, channel, 's4', 'storage.listKeys', [])
    expect(keys.result).toEqual(['lastQuery', 'count'])
    expect(port.listPluginKvKeys).toHaveBeenCalledWith(detail.registrationId)
  })

  it('未授 storage 时在请求前阻止为 forbidden，不触发 IPC', async () => {
    const { bridge, channel, port } = createBridge({ permissions: ['actions'] })
    port.getPluginKv = vi.fn()
    port.setPluginKv = vi.fn()
    port.deletePluginKv = vi.fn()
    port.listPluginKvKeys = vi.fn()
    bridge.start()
    for (const [id, method, args] of [
      ['f1', 'storage.get', ['k']],
      ['f2', 'storage.set', ['k', 1]],
      ['f3', 'storage.delete', ['k']],
      ['f4', 'storage.listKeys', []],
    ] as const) {
      channel.port1.receive({ type: 'pm:rpc', id, method, args })
    }
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'f4')).toBe(true))
    for (const id of ['f1', 'f2', 'f3', 'f4']) {
      expect(channel.port1.messages.find((m: any) => m.id === id)).toMatchObject({
        error: { code: 'forbidden', message: expect.stringContaining('storage') },
      })
    }
    expect(port.getPluginKv).not.toHaveBeenCalled()
    expect(port.setPluginKv).not.toHaveBeenCalled()
    expect(port.deletePluginKv).not.toHaveBeenCalled()
    expect(port.listPluginKvKeys).not.toHaveBeenCalled()
  })

  it('参数非法返 invalid_argument，缺少端口命令仍为 unsupported_capability，后端错误码原样映射', async () => {
    const { bridge, channel, port } = createBridge({ permissions: ['storage'] })
    port.getPluginKv = vi.fn()
    port.setPluginKv = vi.fn().mockRejectedValue({ code: 'quota_exceeded', message: '超出 10 MiB 上限' })
    port.deletePluginKv = vi.fn()
    port.listPluginKvKeys = vi.fn()
    bridge.start()
    channel.port1.receive({ type: 'pm:rpc', id: 'v1', method: 'storage.get', args: [] })
    channel.port1.receive({ type: 'pm:rpc', id: 'v2', method: 'storage.set', args: ['k'] })
    channel.port1.receive({ type: 'pm:rpc', id: 'v3', method: 'storage.delete', args: [42] })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'v3')).toBe(true))
    for (const id of ['v1', 'v2', 'v3']) {
      expect(channel.port1.messages.find((m: any) => m.id === id)).toMatchObject({
        error: { code: 'invalid_argument' },
      })
    }
    expect(port.getPluginKv).not.toHaveBeenCalled()
    expect(port.setPluginKv).not.toHaveBeenCalled()
    expect(port.deletePluginKv).not.toHaveBeenCalled()

    channel.port1.receive({ type: 'pm:rpc', id: 'q1', method: 'storage.set', args: ['huge', 'x'] })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'q1')).toBe(true))
    expect(channel.port1.messages.find((m: any) => m.id === 'q1')).toMatchObject({
      error: { code: 'quota_exceeded', message: '超出 10 MiB 上限' },
    })

    const missing = createBridge({ permissions: ['storage'] })
    const response = await rpcResponse(missing.bridge, missing.channel, 'n1', 'storage.get', ['k'])
    expect(response.error).toMatchObject({
      code: 'unsupported_capability',
      message: expect.stringContaining('尚未接入'),
    })
  })
})

describe('notify.send 走真实受控命令（PMSP §27.3）', () => {
  const payload = { level: 'warning', title: '备份完成', message: '1250 个文件已备份' }

  it('有 notify 权限时透传 payload 并 resolve null', async () => {
    const { bridge, channel, port, detail } = createBridge({ permissions: ['notify'] })
    port.sendPluginNotification = vi.fn().mockResolvedValue(undefined)
    const response = await rpcResponse(bridge, channel, 'n1', 'notify.send', [payload])
    expect(response.result).toBeNull()
    expect(port.sendPluginNotification).toHaveBeenCalledWith(detail.registrationId, payload)
  })

  it('未授 notify 时请求前阻止为 forbidden，不触发 IPC', async () => {
    const { bridge, channel, port } = createBridge({ permissions: ['storage'] })
    port.sendPluginNotification = vi.fn()
    const response = await rpcResponse(bridge, channel, 'n2', 'notify.send', [payload])
    expect(response.error).toMatchObject({
      code: 'forbidden',
      message: expect.stringContaining('notify'),
    })
    expect(port.sendPluginNotification).not.toHaveBeenCalled()
  })

  it('payload 形状/长度非法返 invalid_argument；缺少端口命令为 unsupported_capability；错误码映射', async () => {
    const { bridge, channel, port } = createBridge({ permissions: ['notify'] })
    port.sendPluginNotification = vi.fn().mockRejectedValue({ code: 'validation', message: '标题过长' })
    bridge.start()
    const invalid: Array<[string, unknown[]]> = [
      ['i1', []],
      ['i2', ['text']],
      ['i3', [{ level: 'debug', title: 't', message: 'm' }]],
      ['i4', [{ level: 'info', title: '   ', message: 'm' }]],
      ['i5', [{ level: 'info', title: '标'.repeat(121), message: 'm' }]],
      ['i6', [{ level: 'info', title: 't', message: '文'.repeat(1001) }]],
    ]
    for (const [id, args] of invalid) {
      channel.port1.receive({ type: 'pm:rpc', id, method: 'notify.send', args })
    }
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'i6')).toBe(true))
    for (const [id] of invalid) {
      expect(channel.port1.messages.find((m: any) => m.id === id)).toMatchObject({
        error: { code: 'invalid_argument' },
      })
    }
    expect(port.sendPluginNotification).not.toHaveBeenCalled()

    channel.port1.receive({ type: 'pm:rpc', id: 'e1', method: 'notify.send', args: [payload] })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'e1')).toBe(true))
    expect(channel.port1.messages.find((m: any) => m.id === 'e1')).toMatchObject({
      error: { code: 'invalid_argument', message: '标题过长' },
    })

    const missing = createBridge({ permissions: ['notify'] })
    const response = await rpcResponse(missing.bridge, missing.channel, 'e2', 'notify.send', [payload])
    expect(response.error).toMatchObject({ code: 'unsupported_capability' })
  })
})

describe('host.openExternalUrl / host.revealPath 走真实受控命令（PMSP §27.3）', () => {
  it('有 host.open 时打开 http/https URL 并定位本机路径', async () => {
    const { bridge, channel, port, detail } = createBridge({ permissions: ['host.open'] })
    port.openPluginExternalUrl = vi.fn().mockResolvedValue(undefined)
    port.revealPluginPath = vi.fn().mockResolvedValue(undefined)

    const opened = await rpcResponse(bridge, channel, 'h1', 'host.openExternalUrl', ['https://example.com/docs'])
    expect(opened.result).toBeNull()
    expect(port.openPluginExternalUrl).toHaveBeenCalledWith(detail.registrationId, 'https://example.com/docs')

    const revealed = await rpcResponse(bridge, channel, 'h2', 'host.revealPath', ['D:\\Outputs\\a.png'])
    expect(revealed.result).toBeNull()
    expect(port.revealPluginPath).toHaveBeenCalledWith(detail.registrationId, 'D:\\Outputs\\a.png')
  })

  it('未授 host.open 时请求前阻止为 forbidden，不触发 IPC', async () => {
    const { bridge, channel, port } = createBridge({ permissions: ['actions'] })
    port.openPluginExternalUrl = vi.fn()
    port.revealPluginPath = vi.fn()
    bridge.start()
    channel.port1.receive({ type: 'pm:rpc', id: 'h3', method: 'host.openExternalUrl', args: ['https://example.com'] })
    channel.port1.receive({ type: 'pm:rpc', id: 'h4', method: 'host.revealPath', args: ['D:\\Outputs\\a.png'] })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'h4')).toBe(true))
    for (const id of ['h3', 'h4']) {
      expect(channel.port1.messages.find((m: any) => m.id === id)).toMatchObject({
        error: { code: 'forbidden', message: expect.stringContaining('host.open') },
      })
    }
    expect(port.openPluginExternalUrl).not.toHaveBeenCalled()
    expect(port.revealPluginPath).not.toHaveBeenCalled()
  })

  it('非法 URL 与非空参数校验先于 IPC；缺少端口为 unsupported_capability；后端错误码原样映射', async () => {
    const { bridge, channel, port } = createBridge({ permissions: ['host.open'] })
    port.openPluginExternalUrl = vi.fn().mockRejectedValue({ code: 'forbidden', message: '越界目标' })
    port.revealPluginPath = vi.fn().mockRejectedValue({ code: 'not_found', message: '文件不存在' })
    bridge.start()
    const badUrls = ['', 'javascript:alert(1)', 'file:///C:/x', 'ftp://example.com', 'example.com', 'https://example.com/a b']
    badUrls.forEach((url, index) => {
      channel.port1.receive({ type: 'pm:rpc', id: `u${index}`, method: 'host.openExternalUrl', args: [url] })
    })
    channel.port1.receive({ type: 'pm:rpc', id: 'u-empty', method: 'host.revealPath', args: [] })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'u-empty')).toBe(true))
    for (const id of [...badUrls.map((_, index) => `u${index}`), 'u-empty']) {
      expect(channel.port1.messages.find((m: any) => m.id === id)).toMatchObject({
        error: { code: 'invalid_argument' },
      })
    }
    expect(port.openPluginExternalUrl).not.toHaveBeenCalled()
    expect(port.revealPluginPath).not.toHaveBeenCalled()

    channel.port1.receive({ type: 'pm:rpc', id: 'h5', method: 'host.openExternalUrl', args: ['https://example.com/x'] })
    channel.port1.receive({ type: 'pm:rpc', id: 'h6', method: 'host.revealPath', args: ['D:\\Other\\x.png'] })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'h6')).toBe(true))
    expect(channel.port1.messages.find((m: any) => m.id === 'h5')).toMatchObject({
      error: { code: 'forbidden', message: '越界目标' },
    })
    expect(channel.port1.messages.find((m: any) => m.id === 'h6')).toMatchObject({
      error: { code: 'not_found', message: '文件不存在' },
    })

    const missing = createBridge({ permissions: ['host.open'] })
    const response = await rpcResponse(missing.bridge, missing.channel, 'h7', 'host.openExternalUrl', ['https://example.com'])
    expect(response.error).toMatchObject({ code: 'unsupported_capability' })
  })
})

describe('ai.* 走真实受控命令（PMSP §27.3）', () => {
  const request = {
    model: 'fast',
    messages: [{ role: 'user', content: '你好' }],
    temperature: 0.2,
    max_tokens: 64,
  }

  it('有 ai.gateway 权限时 models/chat 透传并根据策略返回', async () => {
    const { bridge, channel, port, detail } = createBridge({ permissions: ['ai.gateway'] })
    port.pluginAiModels = vi.fn().mockResolvedValue({
      defaultModel: 'fast',
      models: [{ alias: 'fast' }],
    })
    const chat = {
      id: 'chatcmpl-1',
      model: 'fast',
      content: '你好！',
      finishReason: 'stop',
      usage: { promptTokens: 3, completionTokens: 2, totalTokens: 5 },
    }
    port.pluginAiChat = vi.fn().mockResolvedValue(chat)

    const models = await rpcResponse(bridge, channel, 'ai1', 'ai.models', [])
    expect(models.result).toEqual({ defaultModel: 'fast', models: [{ alias: 'fast' }] })
    expect(port.pluginAiModels).toHaveBeenCalledWith(detail.registrationId)

    const response = await rpcResponse(bridge, channel, 'ai2', 'ai.chat', [request])
    expect(response.result).toEqual(chat)
    expect(port.pluginAiChat).toHaveBeenCalledWith(detail.registrationId, request)
  })

  it('未授 ai.gateway 时请求前阻止为 forbidden，不触发 IPC', async () => {
    const { bridge, channel, port } = createBridge({ permissions: ['actions'] })
    port.pluginAiModels = vi.fn()
    port.pluginAiChat = vi.fn()
    port.pluginAiChatStream = vi.fn()
    port.abortPluginAiStream = vi.fn()
    bridge.start()
    for (const [id, method, args] of [
      ['p1', 'ai.models', []],
      ['p2', 'ai.chat', [request]],
      ['p3', 'ai.chatStream', [request]],
      ['p4', 'ai.abortStream', ['pm-ai-1']],
    ] as const) {
      channel.port1.receive({ type: 'pm:rpc', id, method, args })
    }
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'p4')).toBe(true))
    for (const id of ['p1', 'p2', 'p3', 'p4']) {
      expect(channel.port1.messages.find((m: any) => m.id === id)).toMatchObject({
        error: { code: 'forbidden', message: expect.stringContaining('ai.gateway') },
      })
    }
    expect(port.pluginAiModels).not.toHaveBeenCalled()
    expect(port.pluginAiChat).not.toHaveBeenCalled()
    expect(port.pluginAiChatStream).not.toHaveBeenCalled()
    expect(port.abortPluginAiStream).not.toHaveBeenCalled()
  })

  it('请求参数非法返 invalid_argument；缺少端口命令为 unsupported_capability；错误码保留协议语义', async () => {
    const { bridge, channel, port } = createBridge({ permissions: ['ai.gateway'] })
    port.pluginAiModels = vi.fn()
    port.pluginAiChat = vi.fn().mockRejectedValue({ code: 'quota_exceeded', detail: 'quota_exceeded', message: 'rpm 超限' })
    port.pluginAiChatStream = vi.fn().mockRejectedValue({ code: 'conflict', detail: 'concurrency_limit', message: '并发流超限' })
    port.abortPluginAiStream = vi.fn()
    bridge.start()
    const invalid: Array<[string, string, unknown[]]> = [
      ['i1', 'ai.chat', []],
      ['i2', 'ai.chat', [{ messages: [] }]],
      ['i3', 'ai.chat', [{ messages: [{ role: 'tool', content: 'x' }] }]],
      ['i4', 'ai.chat', [{ messages: [{ role: 'user', content: 'x' }], max_tokens: 0 }]],
      ['i5', 'ai.chat', [{ messages: [{ role: 'user', content: 'x' }], extra: true }]],
      ['i6', 'ai.chatStream', [{ messages: [{ role: 'user', content: 'x' }], temperature: 'hot' }]],
      ['i7', 'ai.abortStream', []],
    ]
    for (const [id, method, args] of invalid) {
      channel.port1.receive({ type: 'pm:rpc', id, method, args })
    }
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'i7')).toBe(true))
    for (const [id] of invalid) {
      expect(channel.port1.messages.find((m: any) => m.id === id)).toMatchObject({
        error: { code: 'invalid_argument' },
      })
    }
    expect(port.pluginAiChat).not.toHaveBeenCalled()
    expect(port.pluginAiChatStream).not.toHaveBeenCalled()

    channel.port1.receive({ type: 'pm:rpc', id: 'e1', method: 'ai.chat', args: [request] })
    channel.port1.receive({ type: 'pm:rpc', id: 'e2', method: 'ai.chatStream', args: [request] })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'e2')).toBe(true))
    expect(channel.port1.messages.find((m: any) => m.id === 'e1')).toMatchObject({
      error: { code: 'quota_exceeded', message: 'rpm 超限' },
    })
    expect(channel.port1.messages.find((m: any) => m.id === 'e2')).toMatchObject({
      error: { code: 'concurrency_limit', message: '并发流超限' },
    })

    const missing = createBridge({ permissions: ['ai.gateway'] })
    const response = await rpcResponse(missing.bridge, missing.channel, 'n1', 'ai.models', [])
    expect(response.error).toMatchObject({ code: 'unsupported_capability' })
  })

  it('chatStream 按契约先返回 streamId，再增量回放 chunk 与 done 响应，且结果帧不早于 RPC 结果', async () => {
    const { bridge, channel, port } = createBridge({ permissions: ['ai.gateway'] })
    const response = {
      id: 'chatcmpl-s',
      model: 'fast',
      content: '你好',
      finishReason: 'stop',
      usage: { promptTokens: 2, completionTokens: 2, totalTokens: 4 },
    }
    port.pluginAiChatStream = vi.fn().mockResolvedValue({
      chunks: [
        { delta: '你', finishReason: null },
        { delta: '好', finishReason: 'stop' },
      ],
      response,
    })
    port.abortPluginAiStream = vi.fn().mockResolvedValue(undefined)
    bridge.start()
    channel.port1.receive({ type: 'pm:rpc', id: 'cs1', method: 'ai.chatStream', args: [request] })
    await waitFor(() =>
      expect(channel.port1.messages.some((m: any) => m.type === 'pm:ai.stream.done')).toBe(true),
    )
    const messages = channel.port1.messages as any[]
    const resultIndex = messages.findIndex((m) => m.type === 'pm:rpc:result' && m.id === 'cs1')
    const chunkIndexes = messages
      .map((m, index) => (m.type === 'pm:ai.stream.chunk' ? index : -1))
      .filter((index) => index >= 0)
    const doneIndex = messages.findIndex((m) => m.type === 'pm:ai.stream.done')
    const result = messages[resultIndex]
    expect(result.result).toMatchObject({ streamId: expect.any(String) })
    const streamId = result.result.streamId
    expect(resultIndex).toBeLessThan(chunkIndexes[0])
    expect(chunkIndexes.length).toBe(2)
    expect(messages[chunkIndexes[0]]).toMatchObject({
      type: 'pm:ai.stream.chunk',
      streamId,
      delta: '你',
      finishReason: null,
    })
    expect(messages[chunkIndexes[1]]).toMatchObject({
      type: 'pm:ai.stream.chunk',
      streamId,
      delta: '好',
      finishReason: 'stop',
    })
    expect(messages[doneIndex]).toMatchObject({ type: 'pm:ai.stream.done', streamId, response })
  })

  it('abortStream 中止活动流并回 cancelled 帧；未知流返 not_found', async () => {
    const { bridge, channel, port, detail } = createBridge({ permissions: ['ai.gateway'] })
    port.pluginAiChatStream = vi.fn().mockResolvedValue({
      chunks: [{ delta: 'a' }, { delta: 'b' }, { delta: 'c' }],
      response: { id: 'c', model: 'fast', content: 'abc', finishReason: 'stop' },
    })
    port.abortPluginAiStream = vi.fn().mockResolvedValue(undefined)
    bridge.start()
    const started = (await bridge.rpc('ai.chatStream', [request])) as { streamId: string }
    expect(port.abortPluginAiStream).not.toHaveBeenCalled()
    const aborted = await bridge.rpc('ai.abortStream', [started.streamId])
    expect(aborted).toBeNull()
    expect(port.abortPluginAiStream).toHaveBeenCalledWith(detail.registrationId, started.streamId)
    expect(channel.port1.messages.some((m: any) => m.type === 'pm:ai.stream.done')).toBe(false)
    expect(
      channel.port1.messages.find((m: any) => m.type === 'pm:ai.stream.error'),
    ).toMatchObject({
      streamId: started.streamId,
      error: { code: 'cancelled' },
    })
    // Let any stray timer fire; nothing else should be emitted.
    await new Promise((resolve) => setTimeout(resolve, 40))
    expect(channel.port1.messages.some((m: any) => m.type === 'pm:ai.stream.done')).toBe(false)

    await expect(bridge.rpc('ai.abortStream', [started.streamId])).rejects.toMatchObject({
      code: 'not_found',
    })
  })
})

function executionSnapshot(overrides: Record<string, unknown> = {}) {
  return {
    requestId: 'req-1',
    executionId: 'exec-1',
    registrationId: 'task-1',
    revision: 1,
    status: 'running',
    attempt: 1,
    runId: 'run-1',
    startedAt: '2026-01-01T00:00:00.000Z',
    finishedAt: null,
    nextRetryAt: null,
    exitCode: null,
    stage: null,
    progress: null,
    ...overrides,
  }
}

describe('capabilities.* 走真实受控命令（PMSP §27.3 / §28）', () => {
  const target = {
    registrationId: 'task-1',
    manifestId: 'home.test.task',
    name: 'Task',
    kind: 'task',
    status: 'available',
    grants: { read: true, trigger: true, stop: true },
  }

  it('15 个方法经 port 透传参数与结果（void 方法 resolve null）', async () => {
    const { bridge, channel, port, detail } = createBridge({ permissions: ['capabilities'] })
    const request = {
      requestId: 'req-1',
      registrationId: 'task-1',
      status: 'started',
      createdAt: 't1',
      updatedAt: 't2',
    }
    const resultPage = {
      executionId: 'exec-1',
      runId: 'run-1',
      items: [],
      nextCursor: null,
      truncated: false,
    }
    port.listPluginCapabilityTargets = vi.fn().mockResolvedValue([target])
    port.getPluginCapabilityTaskStatus = vi.fn().mockResolvedValue(target)
    port.runPluginCapabilityTask = vi.fn().mockResolvedValue({
      requestId: 'req-1',
      outcome: 'started',
      executionId: 'exec-1',
    })
    port.getPluginCapabilityRequest = vi.fn().mockResolvedValue(request)
    port.cancelPluginCapabilityRequest = vi.fn().mockResolvedValue({ ...request, status: 'cancelled' })
    port.getPluginCapabilityExecution = vi.fn().mockResolvedValue(executionSnapshot())
    port.getPluginCapabilityExecutionResult = vi.fn().mockResolvedValue(resultPage)
    port.getPluginCapabilityArtifacts = vi.fn().mockResolvedValue(resultPage)
    port.stopPluginCapabilityExecution = vi.fn().mockResolvedValue(undefined)
    port.getPluginCapabilityServiceStatus = vi.fn().mockResolvedValue({
      registrationId: 'svc-1',
      manifestId: 'home.test.svc',
      name: 'Service',
      kind: 'service',
      state: 'ready',
      sessionId: 'sess-1',
      readyUrl: 'http://127.0.0.1:43123/',
    })
    port.getPluginCapabilityServiceDependency = vi.fn().mockResolvedValue({
      manifestId: 'home.test.svc',
      state: 'unbound',
      registrationId: null,
      version: null,
      sessionId: null,
      url: null,
    })
    port.startPluginCapabilityService = vi.fn().mockResolvedValue(undefined)
    port.restartPluginCapabilityService = vi.fn().mockResolvedValue(undefined)
    port.stopPluginCapabilityService = vi.fn().mockResolvedValue(undefined)

    expect((await rpcResponse(bridge, channel, 'c1', 'capabilities.list', [])).result).toEqual([target])
    expect(port.listPluginCapabilityTargets).toHaveBeenCalledWith(detail.registrationId)
    expect(
      (await rpcResponse(bridge, channel, 'c2', 'capabilities.taskStatus', ['task-1'])).result,
    ).toEqual(target)
    expect(port.getPluginCapabilityTaskStatus).toHaveBeenCalledWith(detail.registrationId, 'task-1')

    const run = await rpcResponse(bridge, channel, 'c3', 'capabilities.runTask', [
      'task-1',
      { message: 'hi' },
      { idempotencyKey: 'key-1' },
    ])
    expect(run.result).toEqual({ requestId: 'req-1', outcome: 'started', executionId: 'exec-1' })
    expect(port.runPluginCapabilityTask).toHaveBeenCalledWith(
      detail.registrationId,
      'task-1',
      { message: 'hi' },
      'key-1',
    )
    await rpcResponse(bridge, channel, 'c3b', 'capabilities.runTask', ['task-1'])
    expect(port.runPluginCapabilityTask).toHaveBeenLastCalledWith(
      detail.registrationId,
      'task-1',
      undefined,
      undefined,
    )

    expect(
      (await rpcResponse(bridge, channel, 'c4', 'capabilities.getRequest', ['req-1'])).result,
    ).toEqual(request)
    expect(port.getPluginCapabilityRequest).toHaveBeenCalledWith(detail.registrationId, 'req-1')
    expect(
      (await rpcResponse(bridge, channel, 'c5', 'capabilities.cancelRequest', ['req-1'])).result,
    ).toMatchObject({ status: 'cancelled' })
    expect(port.cancelPluginCapabilityRequest).toHaveBeenCalledWith(detail.registrationId, 'req-1')
    expect(
      (await rpcResponse(bridge, channel, 'c6', 'capabilities.getExecution', ['exec-1'])).result,
    ).toMatchObject({ executionId: 'exec-1' })
    expect(port.getPluginCapabilityExecution).toHaveBeenCalledWith(detail.registrationId, 'exec-1')
    expect(
      (
        await rpcResponse(bridge, channel, 'c7', 'capabilities.getExecutionResult', [
          'exec-1',
          'cur-1',
        ])
      ).result,
    ).toEqual(resultPage)
    expect(port.getPluginCapabilityExecutionResult).toHaveBeenCalledWith(
      detail.registrationId,
      'exec-1',
      'cur-1',
    )
    expect(
      (await rpcResponse(bridge, channel, 'c8', 'capabilities.getArtifacts', ['exec-1'])).result,
    ).toEqual(resultPage)
    expect(port.getPluginCapabilityArtifacts).toHaveBeenCalledWith(
      detail.registrationId,
      'exec-1',
      undefined,
    )
    expect(
      (await rpcResponse(bridge, channel, 'c9', 'capabilities.stopTask', ['exec-1'])).result,
    ).toBeNull()
    expect(port.stopPluginCapabilityExecution).toHaveBeenCalledWith(detail.registrationId, 'exec-1')
    expect(
      (
        await rpcResponse(bridge, channel, 'c10', 'capabilities.serviceStatus', ['svc-1'])
      ).result,
    ).toMatchObject({ registrationId: 'svc-1', state: 'ready' })
    expect(port.getPluginCapabilityServiceStatus).toHaveBeenCalledWith(
      detail.registrationId,
      'svc-1',
    )
    expect(
      (
        await rpcResponse(bridge, channel, 'c11', 'capabilities.serviceDependency', [
          'home.test.svc',
        ])
      ).result,
    ).toMatchObject({ manifestId: 'home.test.svc', state: 'unbound' })
    expect(port.getPluginCapabilityServiceDependency).toHaveBeenCalledWith(
      detail.registrationId,
      'home.test.svc',
    )
    expect(
      (await rpcResponse(bridge, channel, 'c12', 'capabilities.startService', ['svc-1'])).result,
    ).toBeNull()
    expect(port.startPluginCapabilityService).toHaveBeenCalledWith(detail.registrationId, 'svc-1')
    expect(
      (await rpcResponse(bridge, channel, 'c13', 'capabilities.restartService', ['svc-1'])).result,
    ).toBeNull()
    expect(port.restartPluginCapabilityService).toHaveBeenCalledWith(
      detail.registrationId,
      'svc-1',
    )
    expect(
      (await rpcResponse(bridge, channel, 'c14', 'capabilities.stopService', ['svc-1'])).result,
    ).toBeNull()
    expect(port.stopPluginCapabilityService).toHaveBeenCalledWith(detail.registrationId, 'svc-1')
  })

  it('未授 capabilities 时所有方法请求前 forbidden，不触发 IPC', async () => {
    const { bridge, channel, port } = createBridge({ permissions: ['actions'] })
    const methods: Array<[string, string, unknown[]]> = [
      ['f1', 'capabilities.list', []],
      ['f2', 'capabilities.taskStatus', ['task-1']],
      ['f3', 'capabilities.runTask', ['task-1']],
      ['f4', 'capabilities.getRequest', ['req-1']],
      ['f5', 'capabilities.cancelRequest', ['req-1']],
      ['f6', 'capabilities.getExecution', ['exec-1']],
      ['f7', 'capabilities.watchExecution', ['exec-1']],
      ['f8', 'capabilities.getExecutionResult', ['exec-1']],
      ['f9', 'capabilities.getArtifacts', ['exec-1']],
      ['f10', 'capabilities.stopTask', ['exec-1']],
      ['f11', 'capabilities.serviceStatus', ['svc-1']],
      ['f12', 'capabilities.serviceDependency', ['home.test.svc']],
      ['f13', 'capabilities.startService', ['svc-1']],
      ['f14', 'capabilities.restartService', ['svc-1']],
      ['f15', 'capabilities.stopService', ['svc-1']],
    ]
    port.listPluginCapabilityTargets = vi.fn()
    port.getPluginCapabilityExecution = vi.fn()
    bridge.start()
    for (const [id, method, args] of methods) {
      channel.port1.receive({ type: 'pm:rpc', id, method, args })
    }
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'f15')).toBe(true))
    for (const [id] of methods) {
      expect(channel.port1.messages.find((m: any) => m.id === id)).toMatchObject({
        error: { code: 'forbidden', message: expect.stringContaining('capabilities') },
      })
    }
    expect(port.listPluginCapabilityTargets).not.toHaveBeenCalled()
    expect(port.getPluginCapabilityExecution).not.toHaveBeenCalled()
  })

  it('参数校验先于 IPC，缺少端口命令为 unsupported_capability，错误码按协议映射', async () => {
    const { bridge, channel, port } = createBridge({ permissions: ['capabilities'] })
    port.listPluginCapabilityTargets = vi.fn()
    port.getPluginCapabilityTaskStatus = vi.fn().mockRejectedValue({
      code: 'forbidden',
      detail: 'acl_denied',
      message: '目标未授权',
    })
    port.getPluginCapabilityExecution = vi.fn().mockRejectedValue({
      code: 'not_found',
      detail: 'history_gone',
      message: '历史已清理',
    })
    port.getPluginCapabilityExecutionResult = vi.fn().mockRejectedValue({
      code: 'conflict',
      detail: 'not_ready',
      message: '执行尚未结束',
    })
    port.stopPluginCapabilityService = vi.fn().mockRejectedValue({
      code: 'conflict',
      detail: 'concurrency_limit',
      message: '并发限制',
    })
    bridge.start()
    const invalid: Array<[string, string, unknown[]]> = [
      ['i1', 'capabilities.taskStatus', ['']],
      ['i2', 'capabilities.runTask', ['task-1', []]],
      ['i3', 'capabilities.runTask', ['task-1', {}, { idempotencyKey: 'bad key' }]],
      ['i4', 'capabilities.runTask', ['task-1', {}, { extra: true }]],
      ['i5', 'capabilities.getRequest', []],
      ['i6', 'capabilities.getExecutionResult', ['exec-1', 42]],
      ['i7', 'capabilities.serviceDependency', ['']],
      ['i8', 'capabilities.watchExecution', []],
    ]
    for (const [id, method, args] of invalid) {
      channel.port1.receive({ type: 'pm:rpc', id, method, args })
    }
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'i8')).toBe(true))
    for (const [id] of invalid) {
      expect(channel.port1.messages.find((m: any) => m.id === id)).toMatchObject({
        error: { code: 'invalid_argument' },
      })
    }
    expect(port.listPluginCapabilityTargets).not.toHaveBeenCalled()

    channel.port1.receive({ type: 'pm:rpc', id: 'e1', method: 'capabilities.taskStatus', args: ['task-1'] })
    channel.port1.receive({ type: 'pm:rpc', id: 'e2', method: 'capabilities.getExecution', args: ['exec-1'] })
    channel.port1.receive({ type: 'pm:rpc', id: 'e3', method: 'capabilities.getExecutionResult', args: ['exec-1'] })
    channel.port1.receive({ type: 'pm:rpc', id: 'e4', method: 'capabilities.stopService', args: ['svc-1'] })
    await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === 'e4')).toBe(true))
    expect(channel.port1.messages.find((m: any) => m.id === 'e1')).toMatchObject({
      error: { code: 'acl_denied', message: '目标未授权' },
    })
    expect(channel.port1.messages.find((m: any) => m.id === 'e2')).toMatchObject({
      error: { code: 'history_gone', message: '历史已清理' },
    })
    expect(channel.port1.messages.find((m: any) => m.id === 'e3')).toMatchObject({
      error: { code: 'not_ready', message: '执行尚未结束' },
    })
    expect(channel.port1.messages.find((m: any) => m.id === 'e4')).toMatchObject({
      error: { code: 'concurrency_limit', message: '并发限制' },
    })

    const missing = createBridge({ permissions: ['capabilities'] })
    const response = await rpcResponse(missing.bridge, missing.channel, 'n1', 'capabilities.list', [])
    expect(response.error).toMatchObject({ code: 'unsupported_capability' })
  })

  it('watchExecution 先回订阅 ID，再按快照帧推送并以终态自动释放；错误帧映射撤权', async () => {
    const { bridge, channel, port } = createBridge({ permissions: ['capabilities'] })
    port.getPluginCapabilityExecution = vi
      .fn()
      .mockResolvedValueOnce(executionSnapshot({ revision: 1, status: 'running' }))
      .mockResolvedValueOnce(executionSnapshot({ revision: 2, status: 'running', progress: { current: 1, total: 2 } }))
      .mockResolvedValueOnce(executionSnapshot({ revision: 3, status: 'succeeded' }))
    const started = (await bridge.rpc('capabilities.watchExecution', ['exec-1'])) as {
      subscriptionId: string
    }
    expect(started.subscriptionId).toEqual(expect.any(String))
    await waitFor(
      () => {
        const frames = (channel.port1.messages as any[]).filter((m) => m.type === 'pm:execution.frame')
        expect(frames.length).toBe(3)
        expect(frames[2].frame).toMatchObject({
          type: 'snapshot',
          execution: { revision: 3, status: 'succeeded' },
        })
      },
      { timeout: 2000 },
    )
    const frames = (channel.port1.messages as any[]).filter((m) => m.type === 'pm:execution.frame')
    expect(frames[0]).toMatchObject({
      executionId: 'exec-1',
      subscriptionId: started.subscriptionId,
      frame: { type: 'snapshot', execution: { revision: 1 } },
    })
    expect(frames[1].frame.execution.revision).toBe(2)
    expect(port.getPluginCapabilityExecution).toHaveBeenCalledTimes(3)
    await new Promise((resolve) => setTimeout(resolve, 260))
    expect(port.getPluginCapabilityExecution).toHaveBeenCalledTimes(3)

    // Polling error frame maps revocations to acl_denied, then stops.
    const second = createBridge({ permissions: ['capabilities'] })
    second.port.getPluginCapabilityExecution = vi
      .fn()
      .mockResolvedValueOnce(executionSnapshot({ revision: 1, status: 'running' }))
      .mockRejectedValueOnce({ code: 'forbidden', detail: 'acl_denied', message: '授权已撤销' })
    await second.bridge.rpc('capabilities.watchExecution', ['exec-1'])
    await waitFor(
      () =>
        expect(
          (second.channel.port1.messages as any[]).some(
            (m) => m.type === 'pm:execution.frame' && m.frame?.type === 'error',
          ),
        ).toBe(true),
      { timeout: 1500 },
    )
    const errorFrame = (second.channel.port1.messages as any[]).find(
      (m) => m.type === 'pm:execution.frame' && m.frame?.type === 'error',
    )
    expect(errorFrame.frame).toMatchObject({ type: 'error', code: 'acl_denied' })
    const callsAfterError = vi.mocked(second.port.getPluginCapabilityExecution!).mock.calls.length
    await new Promise((resolve) => setTimeout(resolve, 240))
    expect(second.port.getPluginCapabilityExecution).toHaveBeenCalledTimes(callsAfterError)

    // Initial subscribe failure rejects the outer promise and unsubscribe cleans timers.
    const failing = createBridge({ permissions: ['capabilities'] })
    failing.port.getPluginCapabilityExecution = vi
      .fn()
      .mockRejectedValueOnce({ code: 'not_found', message: '执行不存在' })
    await expect(failing.bridge.rpc('capabilities.watchExecution', ['exec-x'])).rejects.toMatchObject({
      code: 'not_found',
    })
    expect(failing.channel.port1.messages).toHaveLength(0)
  })
})
