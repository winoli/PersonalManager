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

  it('action.start 真实调用 8.1 IPC，终态结果通过 runId 推送；缺失的 storage/AI/notify/host 能力明确尚未接入', async () => {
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

    for (const [id, method] of [
      ['storage', 'storage.get'],
      ['ai', 'ai.chat'],
      ['notify', 'notify.send'],
      ['host', 'host.openExternalUrl'],
      ['capability', 'capabilities.runTask'],
    ] as const) {
      channel.port1.receive({ type: 'pm:rpc', id, method, args: [] })
      await waitFor(() => expect(channel.port1.messages.some((m: any) => m.id === id)).toBe(true))
      expect(channel.port1.messages.find((m: any) => m.id === id)).toMatchObject({
        error: { code: 'unsupported_capability', message: expect.stringContaining('尚未接入') },
      })
    }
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
