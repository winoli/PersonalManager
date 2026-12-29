import type {
  PluginActionRunView,
  PluginAiChatRequest,
  PluginAiMessage,
  PluginPackageDetail,
} from '@/api/client'
import type { PagesPort } from '@/components/pages/port'
import type {
  Appearance,
  BuiltinThemeId,
  Density,
  FocusStyle,
  SidebarIndicator,
  ThemeId,
} from '@/components/shell/contracts'

import {
  notWired,
  PluginBridgeError,
  startPluginAction,
  waitForPluginAction,
} from './actionRunner'

export interface PluginFrameTheme {
  themeId: ThemeId
  baseTheme: BuiltinThemeId
  appearance: Appearance
  density: Density
  sidebarIndicator: SidebarIndicator
  focusStyle: FocusStyle
  tokens: Record<string, string>
}

export interface PluginFrameTarget {
  registrationId: string | null
  manifestId: string | null
  kind: 'task' | 'service' | null
  executionId: string | null
}

export interface FrameBridgeOptions {
  channel: MessageChannel
  contentWindow: Window
  port: PagesPort
  detail: PluginPackageDetail
  slotType: 'sidebarPage' | 'dashboardWidget' | 'detailTab'
  slotId: string
  theme: PluginFrameTheme
  target?: PluginFrameTarget
  onHeight?: (height: number) => void
}

export function frameThemeMessage(theme: PluginFrameTheme): PluginFrameTheme {
  return {
    themeId: theme.themeId,
    baseTheme: theme.baseTheme,
    appearance: theme.appearance,
    density: theme.density,
    sidebarIndicator: theme.sidebarIndicator,
    focusStyle: theme.focusStyle,
    tokens: { ...theme.tokens },
  }
}

function bridgeStringArg(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

const BRIDGE_ERROR_CODES = new Set([
  'unsupported_capability',
  'conflict',
  'not_ready',
  'history_gone',
  'forbidden',
  'acl_denied',
  'invalid_argument',
  'not_found',
  'concurrency_limit',
  'quota_exceeded',
  'gateway_unavailable',
  'timeout',
  'cancelled',
  'internal_error',
])

function bridgeErrorCode(source: { code?: unknown; detail?: unknown }): string {
  if (typeof source.code !== 'string') return 'internal_error'
  if (typeof source.detail === 'string' && BRIDGE_ERROR_CODES.has(source.detail)) {
    return source.detail
  }
  if (source.code === 'validation') return 'invalid_argument'
  if (source.code === 'unavailable') return 'gateway_unavailable'
  if (source.code === 'storage' || source.code === 'idempotency_unavailable') {
    return 'internal_error'
  }
  return source.code
}

function validateBridgeAiChatRequest(value: unknown): PluginAiChatRequest {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    throw new PluginBridgeError('invalid_argument', 'AI chat 请求必须是对象。')
  }
  const record = value as Record<string, unknown>
  for (const key of Object.keys(record)) {
    if (!['model', 'messages', 'temperature', 'max_tokens'].includes(key)) {
      throw new PluginBridgeError('invalid_argument', `AI chat 请求包含未知字段 ${key}。`)
    }
  }
  let model: string | undefined
  if (record.model !== undefined && record.model !== null) {
    if (typeof record.model !== 'string' || record.model.trim().length === 0) {
      throw new PluginBridgeError('invalid_argument', 'AI chat 请求的 model 必须是非空字符串。')
    }
    model = record.model.trim()
  }
  if (!Array.isArray(record.messages) || record.messages.length === 0) {
    throw new PluginBridgeError('invalid_argument', 'AI chat 请求的 messages 必须是非空数组。')
  }
  const messages: PluginAiMessage[] = []
  for (const item of record.messages) {
    if (typeof item !== 'object' || item === null || Array.isArray(item)) {
      throw new PluginBridgeError('invalid_argument', 'messages 每项必须是 { role, content } 对象。')
    }
    const message = item as Record<string, unknown>
    for (const key of Object.keys(message)) {
      if (!['role', 'content'].includes(key)) {
        throw new PluginBridgeError('invalid_argument', `message 包含未知字段 ${key}。`)
      }
    }
    const role = message.role
    if (role !== 'system' && role !== 'user' && role !== 'assistant') {
      throw new PluginBridgeError('invalid_argument', 'message.role 必须是 system、user 或 assistant。')
    }
    if (typeof message.content !== 'string') {
      throw new PluginBridgeError('invalid_argument', 'message.content 必须是字符串。')
    }
    messages.push({ role, content: message.content })
  }
  let temperature: number | undefined
  if (record.temperature !== undefined && record.temperature !== null) {
    if (typeof record.temperature !== 'number' || !Number.isFinite(record.temperature)) {
      throw new PluginBridgeError('invalid_argument', 'AI chat 请求的 temperature 必须是有限数字。')
    }
    temperature = record.temperature
  }
  let maxTokens: number | undefined
  if (record.max_tokens !== undefined && record.max_tokens !== null) {
    if (
      typeof record.max_tokens !== 'number' ||
      !Number.isInteger(record.max_tokens) ||
      record.max_tokens < 1
    ) {
      throw new PluginBridgeError('invalid_argument', 'AI chat 请求的 max_tokens 必须是正整数。')
    }
    maxTokens = record.max_tokens
  }
  return {
    ...(model === undefined ? {} : { model }),
    messages,
    ...(temperature === undefined ? {} : { temperature }),
    ...(maxTokens === undefined ? {} : { max_tokens: maxTokens }),
  }
}

function requireBridgePermission(
  permissions: readonly string[],
  permission: string,
  method: string,
): void {
  if (!permissions.includes(permission)) {
    throw new PluginBridgeError(
      'forbidden',
      `当前插件未授予 ${permission} 权限，${method} 已在请求前阻止。`,
    )
  }
}

function encodeEntry(entry: string): string {
  if (!entry || entry.includes('\\') || entry.startsWith('/') || /%2e|%2f|%5c/i.test(entry)) {
    throw new PluginBridgeError('invalid_argument', '插件入口必须是 uiRoot 内的相对路径。')
  }
  const segments = entry.split('/')
  if (segments.some((segment) => !segment || segment === '.' || segment === '..')) {
    throw new PluginBridgeError('invalid_argument', '插件入口包含空段或越界路径。')
  }
  return segments.map((segment) => encodeURIComponent(segment)).join('/')
}

/** Windows WebView2 对 pm-plugin:// 的 http 映射（doc/02 §14.5）。 */
export function pluginPackageUrl(registrationId: string, entry: string): string {
  return `http://pm-plugin.localhost/${encodeURIComponent(registrationId)}/${encodeEntry(entry)}`
}

export function packageCsp(registrationId: string): string {
  const id = encodeURIComponent(registrationId)
  const packageOrigin = `http://pm-plugin.localhost/${id}/`
  return [
    "default-src 'none'",
    `script-src ${packageOrigin} http://pm-plugin.localhost/_host/pm-bridge.js`,
    `style-src ${packageOrigin} 'unsafe-inline'`,
    `img-src ${packageOrigin} http://pm-media.localhost data: blob:`,
    'media-src http://pm-media.localhost blob:',
    `font-src ${packageOrigin} data:`,
    `connect-src ${packageOrigin} http://pm-media.localhost`,
    "object-src 'none'",
    "base-uri 'none'",
    "frame-src 'none'",
    "worker-src 'none'",
  ].join('; ')
}

export function validateDevUiUrl(value: string | null | undefined): string | null {
  if (!value) return null
  try {
    const url = new URL(value)
    if (url.protocol !== 'http:') return null
    if (url.hostname !== '127.0.0.1' && url.hostname !== 'localhost') return null
    if (!url.port || url.port === '17890' || url.username || url.password) return null
    url.hash = ''
    return url.href
  } catch {
    return null
  }
}

export function pluginFrameUrl(detail: PluginPackageDetail, entry: string): string {
  const development = validateDevUiUrl(detail.devUiUrl)
  if (development) {
    const base = development.endsWith('/') ? development : `${development}/`
    return new URL(encodeEntry(entry), base).href
  }
  return pluginPackageUrl(detail.registrationId, entry)
}

interface RpcRequest {
  type: 'pm:rpc'
  id: string
  method: string
  args: unknown[]
}

function errorPayload(cause: unknown): { code: string; message: string; details?: unknown } {
  if (cause instanceof PluginBridgeError) {
    return { code: cause.code, message: cause.message, ...(cause.details === undefined ? {} : { details: cause.details }) }
  }
  if (typeof cause === 'object' && cause !== null) {
    const source = cause as { code?: unknown; detail?: unknown; message?: unknown; data?: unknown }
    return {
      code: bridgeErrorCode(source),
      message: typeof source.message === 'string' ? source.message : String(cause),
      ...(source.data === undefined ? {} : { details: source.data }),
    }
  }
  return { code: 'internal_error', message: cause instanceof Error ? cause.message : String(cause) }
}

/**
 * 一次 iframe 挂载独占的私有桥。wire 消息不含函数；start() 只返回 runId，
 * 终态经 pm:action.done 推送，由插件侧 pm-bridge.js 组装 done Promise。
 */
export class FrameBridge {
  readonly channel: MessageChannel
  readonly contentWindow: Window
  readonly port: PagesPort
  readonly detail: PluginPackageDetail
  readonly slotType: FrameBridgeOptions['slotType']
  readonly slotId: string
  readonly target: PluginFrameTarget
  readonly onHeight?: (height: number) => void
  ready = false
  private theme: PluginFrameTheme
  private active = true
  private started = false
  private readonly runs = new Set<string>()
  private readonly aiStreams = new Map<
    string,
    { timer: ReturnType<typeof setTimeout> | null; cancelled: boolean }
  >()
  private streamSequence = 0

  constructor(options: FrameBridgeOptions) {
    this.channel = options.channel
    this.contentWindow = options.contentWindow
    this.port = options.port
    this.detail = options.detail
    this.slotType = options.slotType
    this.slotId = options.slotId
    this.theme = options.theme
    this.target = options.target ?? {
      registrationId: null,
      manifestId: null,
      kind: null,
      executionId: null,
    }
    this.onHeight = options.onHeight
  }

  start(): void {
    if (!this.active || this.started) return
    this.started = true
    this.channel.port1.onmessage = (event: MessageEvent) => {
      void this.receive(event.data)
    }
    this.channel.port1.start()
    this.channel.port2.start()
    this.contentWindow.postMessage({ type: 'pm:host:init' }, '*', [this.channel.port2])
  }

  acceptWindowMessage(event: MessageEvent): void {
    if (!this.active || event.source !== this.contentWindow) return
    const data = event.data as { type?: unknown } | null
    if (data?.type !== 'pm:ready') return
    this.ready = true
    // 桥脚本先应用完整主题，再把 ready 作为握手完成信号；插件侧因此不会在
    // 首帧观察到基线变量与插件覆写之间的闪烁。
    this.channel.port1.postMessage({ type: 'pm:theme', theme: frameThemeMessage(this.theme) })
    this.channel.port1.postMessage({ type: 'pm:ready', context: this.context() })
  }

  updateTheme(theme: PluginFrameTheme): void {
    this.theme = theme
    if (!this.active || !this.ready) return
    this.channel.port1.postMessage({ type: 'pm:theme', theme: frameThemeMessage(theme) })
  }

  private context() {
    return {
      plugin: {
        registrationId: this.detail.registrationId,
        manifestId: this.detail.manifestId,
        name: this.detail.name,
        version: this.detail.version ?? '',
      },
      slot: { type: this.slotType, id: this.slotId },
      target: { ...this.target },
      permissions: [...this.detail.permissions],
      theme: {
        themeId: this.theme.themeId,
        baseTheme: this.theme.baseTheme,
        appearance: this.theme.appearance,
        density: this.theme.density,
      },
      locale: 'zh-CN',
    }
  }

  private async receive(data: unknown): Promise<void> {
    if (!this.active) return
    const request = data as Partial<RpcRequest> | null
    if (request?.type !== 'pm:rpc' || typeof request.id !== 'string' || typeof request.method !== 'string') return
    try {
      const result = await this.rpc(request.method, Array.isArray(request.args) ? request.args : [])
      if (this.active) this.channel.port1.postMessage({ type: 'pm:rpc:result', id: request.id, result: result ?? null })
    } catch (cause) {
      if (this.active) this.channel.port1.postMessage({ type: 'pm:rpc:result', id: request.id, error: errorPayload(cause) })
    }
  }

  async rpc(method: string, args: unknown[]): Promise<unknown> {
    if (!this.active) throw new PluginBridgeError('cancelled', '插件视图已卸载或授权已撤销。')
    switch (method) {
      case 'context.get':
        return this.context()
      case 'ui.setHeight': {
        if (this.slotType === 'dashboardWidget') {
          const value = typeof args[0] === 'number' && Number.isFinite(args[0]) ? args[0] : 240
          this.onHeight?.(Math.min(480, Math.max(80, Math.round(value))))
        }
        return null
      }
      case 'action.start': {
        const actionId = typeof args[0] === 'string' ? args[0] : ''
        const payload = typeof args[1] === 'object' && args[1] !== null && !Array.isArray(args[1])
          ? (args[1] as Record<string, unknown>)
          : {}
        const started = await startPluginAction(
          this.port,
          this.detail,
          actionId,
          `iframe:${this.slotType}:${this.slotId}`,
          payload,
          this.target.registrationId,
        )
        this.runs.add(started.id)
        void this.monitor(started)
        return { runId: started.id }
      }
      case 'action.cancel': {
        const runId = typeof args[0] === 'string' ? args[0] : ''
        if (!this.runs.has(runId)) throw new PluginBridgeError('not_found', `动作 ${runId} 不属于当前 iframe。`)
        if (!this.port.cancelPluginAction) throw notWired('pm.action.cancel')
        await this.port.cancelPluginAction(runId)
        return null
      }
      case 'media.resolve': {
        // PMSP §27：需 media.read；localPath 由后端复核盘符绝对路径与
        // 包内 / 关联 artifact / allowedMediaRoots 三大白名单，宿主不重复裁决。
        if (!this.detail.permissions.includes('media.read')) {
          throw new PluginBridgeError(
            'forbidden',
            '当前插件未授予 media.read 权限，媒体解析已在请求前阻止。',
          )
        }
        const localPath = typeof args[0] === 'string' ? args[0] : ''
        if (!localPath) {
          throw new PluginBridgeError('invalid_argument', 'media.resolve 需要非空的本机绝对路径。')
        }
        if (!this.port.resolvePluginMedia) throw notWired('pm.media.resolve')
        return this.port.resolvePluginMedia(this.detail.registrationId, localPath)
      }
      case 'media.resolveArtifact': {
        // PMSP §27 / doc/03 §28.4：executionId 与 artifactId 由插件从
        // getArtifacts 等结构化查询取真实值；后端校验执行归属、产物可用性
        // 与 allowedMediaRoots，缺文件 not_found、越界 forbidden。
        if (!this.detail.permissions.includes('media.read')) {
          throw new PluginBridgeError(
            'forbidden',
            '当前插件未授予 media.read 权限，媒体解析已在请求前阻止。',
          )
        }
        const executionId = typeof args[0] === 'string' ? args[0] : ''
        const artifactId = typeof args[1] === 'string' ? args[1] : ''
        if (!executionId || !artifactId) {
          throw new PluginBridgeError(
            'invalid_argument',
            'media.resolveArtifact 需要 executionId 与 artifactId。',
          )
        }
        if (!this.port.resolvePluginMediaArtifact) throw notWired('pm.media.resolveArtifact')
        return this.port.resolvePluginMediaArtifact(this.detail.registrationId, executionId, artifactId)
      }
      case 'storage.get': {
        requireBridgePermission(this.detail.permissions, 'storage', 'storage.get')
        const key = bridgeStringArg(args[0])
        if (!key) {
          throw new PluginBridgeError('invalid_argument', 'storage.get 需要 1..128 字符的字符串键。')
        }
        if (!this.port.getPluginKv) throw notWired('pm.storage.get')
        return this.port.getPluginKv(this.detail.registrationId, key)
      }
      case 'storage.set': {
        requireBridgePermission(this.detail.permissions, 'storage', 'storage.set')
        const key = bridgeStringArg(args[0])
        if (!key) {
          throw new PluginBridgeError('invalid_argument', 'storage.set 需要 1..128 字符的字符串键。')
        }
        if (args.length < 2 || args[1] === undefined) {
          throw new PluginBridgeError('invalid_argument', 'storage.set 需要可 JSON 序列化的 value。')
        }
        let serialized: string | undefined
        try {
          serialized = JSON.stringify(args[1])
        } catch {
          throw new PluginBridgeError('invalid_argument', 'storage.set 需要可 JSON 序列化的 value。')
        }
        if (serialized === undefined) {
          throw new PluginBridgeError('invalid_argument', 'storage.set 需要可 JSON 序列化的 value。')
        }
        if (!this.port.setPluginKv) throw notWired('pm.storage.set')
        await this.port.setPluginKv(this.detail.registrationId, key, args[1])
        return null
      }
      case 'storage.delete': {
        requireBridgePermission(this.detail.permissions, 'storage', 'storage.delete')
        const key = bridgeStringArg(args[0])
        if (!key) {
          throw new PluginBridgeError('invalid_argument', 'storage.delete 需要 1..128 字符的字符串键。')
        }
        if (!this.port.deletePluginKv) throw notWired('pm.storage.delete')
        await this.port.deletePluginKv(this.detail.registrationId, key)
        return null
      }
      case 'storage.listKeys': {
        requireBridgePermission(this.detail.permissions, 'storage', 'storage.listKeys')
        if (!this.port.listPluginKvKeys) throw notWired('pm.storage.listKeys')
        return this.port.listPluginKvKeys(this.detail.registrationId)
      }
      case 'notify.send': {
        // PMSP §27.3：需 notify；标题 1..120 字符、正文 1..1000 字符，
        // 由宿主通知路由器按来源登记与限流投递，抑制时仍写 Activity 并 resolve。
        requireBridgePermission(this.detail.permissions, 'notify', 'notify.send')
        const raw = args[0]
        if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
          throw new PluginBridgeError('invalid_argument', 'notify.send 需要 payload 对象。')
        }
        const payload = raw as Record<string, unknown>
        const level = payload.level
        if (level !== 'info' && level !== 'warning' && level !== 'error') {
          throw new PluginBridgeError('invalid_argument', 'notify.send.level 必须是 info、warning 或 error。')
        }
        const title = bridgeStringArg(payload.title)
        const message = bridgeStringArg(payload.message)
        if (!title || title.trim().length === 0 || Array.from(title).length > 120) {
          throw new PluginBridgeError('invalid_argument', 'notify.send.title 必须为 1..120 字符。')
        }
        if (!message || message.trim().length === 0 || Array.from(message).length > 1000) {
          throw new PluginBridgeError('invalid_argument', 'notify.send.message 必须为 1..1000 字符。')
        }
        if (!this.port.sendPluginNotification) throw notWired('pm.notify.send')
        await this.port.sendPluginNotification(this.detail.registrationId, {
          level,
          title,
          message,
        })
        return null
      }
      case 'host.openExternalUrl': {
        // PMSP §27.3：需 host.open；仅允许 http/https，后端使用 opener Rust API 打开。
        requireBridgePermission(this.detail.permissions, 'host.open', 'host.openExternalUrl')
        const url = bridgeStringArg(args[0])
        if (
          !url ||
          Array.from(url).length > 2048 ||
          /[\s\u0000-\u001f\u007f]/.test(url)
        ) {
          throw new PluginBridgeError('invalid_argument', 'host.openExternalUrl 需要合法的 http/https URL。')
        }
        let parsed: URL
        try {
          parsed = new URL(url)
        } catch {
          throw new PluginBridgeError('invalid_argument', 'host.openExternalUrl 需要合法的 http/https URL。')
        }
        if ((parsed.protocol !== 'http:' && parsed.protocol !== 'https:') || !parsed.hostname) {
          throw new PluginBridgeError('invalid_argument', 'host.openExternalUrl 仅允许 http:// 与 https://。')
        }
        if (!this.port.openPluginExternalUrl) throw notWired('pm.host.openExternalUrl')
        await this.port.openPluginExternalUrl(this.detail.registrationId, url)
        return null
      }
      case 'host.revealPath': {
        // PMSP §27.3：需 host.open；路径白名单与 UNC/设备路径拒绝由后端复核。
        requireBridgePermission(this.detail.permissions, 'host.open', 'host.revealPath')
        const localPath = bridgeStringArg(args[0])
        if (!localPath) {
          throw new PluginBridgeError('invalid_argument', 'host.revealPath 需要非空的本机绝对路径。')
        }
        if (!this.port.revealPluginPath) throw notWired('pm.host.revealPath')
        await this.port.revealPluginPath(this.detail.registrationId, localPath)
        return null
      }
      case 'ai.models': {
        requireBridgePermission(this.detail.permissions, 'ai.gateway', 'ai.models')
        if (!this.port.pluginAiModels) throw notWired('pm.ai.models')
        return this.port.pluginAiModels(this.detail.registrationId)
      }
      case 'ai.chat': {
        requireBridgePermission(this.detail.permissions, 'ai.gateway', 'ai.chat')
        const request = validateBridgeAiChatRequest(args[0])
        if (!this.port.pluginAiChat) throw notWired('pm.ai.chat')
        return this.port.pluginAiChat(this.detail.registrationId, request)
      }
      case 'ai.chatStream': {
        requireBridgePermission(this.detail.permissions, 'ai.gateway', 'ai.chatStream')
        const request = validateBridgeAiChatRequest(args[0])
        if (!this.port.pluginAiChatStream) throw notWired('pm.ai.chatStream')
        const result = await this.port.pluginAiChatStream(this.detail.registrationId, request)
        const streamId = `pm-ai-${++this.streamSequence}`
        const stream = { timer: null as ReturnType<typeof setTimeout> | null, cancelled: false }
        this.aiStreams.set(streamId, stream)
        let index = 0
        const step = () => {
          const current = this.aiStreams.get(streamId)
          if (!current || current.cancelled || !this.active) return
          current.timer = null
          if (index < result.chunks.length) {
            const chunk = result.chunks[index]
            index += 1
            this.channel.port1.postMessage({
              type: 'pm:ai.stream.chunk',
              streamId,
              delta: chunk.delta,
              finishReason: chunk.finishReason ?? null,
            })
            current.timer = setTimeout(step, 10)
            return
          }
          this.aiStreams.delete(streamId)
          this.channel.port1.postMessage({
            type: 'pm:ai.stream.done',
            streamId,
            response: result.response,
          })
        }
        stream.timer = setTimeout(step, 10)
        return { streamId }
      }
      case 'ai.abortStream': {
        requireBridgePermission(this.detail.permissions, 'ai.gateway', 'ai.abortStream')
        const streamId = bridgeStringArg(args[0])
        if (!streamId) {
          throw new PluginBridgeError('invalid_argument', 'ai.abortStream 需要非空 streamId。')
        }
        if (!this.port.abortPluginAiStream) throw notWired('pm.ai.abortStream')
        const stream = this.aiStreams.get(streamId)
        if (!stream) {
          throw new PluginBridgeError('not_found', `AI 流 ${streamId} 不存在或已结束。`)
        }
        stream.cancelled = true
        if (stream.timer !== null) clearTimeout(stream.timer)
        this.aiStreams.delete(streamId)
        if (this.active) {
          this.channel.port1.postMessage({
            type: 'pm:ai.stream.error',
            streamId,
            error: { code: 'cancelled', message: 'AI 流已被插件中止。' },
          })
        }
        await this.port.abortPluginAiStream(this.detail.registrationId, streamId)
        return null
      }
      case 'capabilities.list':
      case 'capabilities.taskStatus':
      case 'capabilities.runTask':
      case 'capabilities.getRequest':
      case 'capabilities.cancelRequest':
      case 'capabilities.getExecution':
      case 'capabilities.watchExecution':
      case 'capabilities.getExecutionResult':
      case 'capabilities.getArtifacts':
      case 'capabilities.stopTask':
      case 'capabilities.serviceStatus':
      case 'capabilities.serviceDependency':
      case 'capabilities.startService':
      case 'capabilities.restartService':
      case 'capabilities.stopService':
        throw notWired(`window.pm.${method}`)
      default:
        throw new PluginBridgeError('unsupported_capability', `window.pm.${method} 尚未接入或不存在。`)
    }
  }

  private async monitor(started: PluginActionRunView): Promise<void> {
    try {
      const completed = await waitForPluginAction(
        this.port,
        this.detail.registrationId,
        started,
        () => !this.active,
      )
      this.runs.delete(started.id)
      if (!this.active) return
      this.channel.port1.postMessage({
        type: 'pm:action.done',
        runId: started.id,
        result: completed.result ?? {
          runId: started.id,
          exitCode: completed.exitCode,
          timedOut: completed.timedOut,
          cancelled: completed.cancelled,
          results: [],
          uiBlocks: [],
          artifacts: [],
          links: [],
          warnings: [],
        },
      })
    } catch (cause) {
      this.runs.delete(started.id)
      if (!this.active) return
      this.channel.port1.postMessage({ type: 'pm:action.error', runId: started.id, error: errorPayload(cause) })
    }
  }

  async revoke(_reason: 'unmount' | 'permission_revoked' | 'package_changed' = 'unmount'): Promise<void> {
    if (!this.active) return
    this.active = false
    this.ready = false
    for (const stream of this.aiStreams.values()) {
      stream.cancelled = true
      if (stream.timer !== null) clearTimeout(stream.timer)
    }
    this.aiStreams.clear()
    this.channel.port1.onmessage = null
    const runIds = [...this.runs]
    this.runs.clear()
    this.channel.port1.close()
    this.channel.port2.close()
    if (this.port.cancelPluginAction) {
      await Promise.all(runIds.map((runId) => this.port.cancelPluginAction?.(runId).catch(() => undefined)))
    }
  }
}
