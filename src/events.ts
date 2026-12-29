/**
 * 后端推送事件的前端订阅小工具（评审 2.1/2.2 前端消费侧）：
 * - `pm-plugin-action`：插件动作终态推送（runId 过滤由消费方负责）；
 * - `pm-log-append`：受管日志增量行（sessionId 过滤由消费方负责），
 *   增量需要先 `subscribe_log_append` 登记（kind='run' | 'service'），
 *   卸载/切换会话时 `unsubscribe_log_append`。
 *
 * 清理约定与 navigationEvents/shellPort 相同：
 * - 退订发生在 Tauri 完成监听注册之前时，注册完成后立即退订；
 * - 没有 Tauri 事件桥（如 jsdom / 纯浏览器预览）时静默忽略，不启用。
 */
import { listen } from '@tauri-apps/api/event'
import type { UnlistenFn } from '@tauri-apps/api/event'
import { invoke } from '@tauri-apps/api/core'

import type { LogEntryDto } from '@/api/client'

export interface PluginActionEventPayload {
  registrationId: string
  runId: string
  status: 'succeeded' | 'failed' | 'cancelled' | 'timeout'
  exitCode: number | null
  errorMessage: string | null
  finishedAt: string
}

const PLUGIN_ACTION_STATUSES: readonly PluginActionEventPayload['status'][] = [
  'succeeded',
  'failed',
  'cancelled',
  'timeout',
]

function isPluginActionEventPayload(value: unknown): value is PluginActionEventPayload {
  if (typeof value !== 'object' || value === null) return false
  const record = value as Record<string, unknown>
  return (
    typeof record.registrationId === 'string' &&
    record.registrationId.length > 0 &&
    typeof record.runId === 'string' &&
    record.runId.length > 0 &&
    typeof record.status === 'string' &&
    (PLUGIN_ACTION_STATUSES as readonly string[]).includes(record.status)
  )
}

/** 订阅 `pm-plugin-action` 终态推送；载荷缺 runId/status 等关键字段时忽略。 */
export function subscribePluginActionEvents(
  handler: (event: PluginActionEventPayload) => void,
): () => void {
  let active = true
  let unlisten: UnlistenFn | null = null
  void listen<unknown>('pm-plugin-action', (event) => {
    if (!active) return
    if (isPluginActionEventPayload(event.payload)) {
      handler(event.payload)
    }
  }).then(
    (stop) => {
      if (active) {
        unlisten = stop
      } else {
        // 退订发生在 Tauri 完成监听注册之前。
        stop()
      }
    },
    () => {
      // 没有 Tauri 事件桥：无需清理。
    },
  )
  return () => {
    if (!active) return
    active = false
    if (unlisten) {
      const stop = unlisten
      unlisten = null
      stop()
    }
  }
}

export interface LogAppendEventPayload {
  sessionId: string
  registrationId: string
  entries: LogEntryDto[]
}

function isLogAppendEventPayload(value: unknown): value is LogAppendEventPayload {
  if (typeof value !== 'object' || value === null) return false
  const record = value as Record<string, unknown>
  return (
    typeof record.sessionId === 'string' &&
    record.sessionId.length > 0 &&
    Array.isArray(record.entries)
  )
}

/** 订阅 `pm-log-append` 增量日志推送；载荷缺 sessionId/entries 时忽略。 */
export function subscribeLogAppendEvents(
  handler: (event: LogAppendEventPayload) => void,
): () => void {
  let active = true
  let unlisten: UnlistenFn | null = null
  void listen<unknown>('pm-log-append', (event) => {
    if (!active) return
    if (isLogAppendEventPayload(event.payload)) {
      handler(event.payload)
    }
  }).then(
    (stop) => {
      if (active) {
        unlisten = stop
      } else {
        stop()
      }
    },
    () => {
      // 没有 Tauri 事件桥：无需清理。
    },
  )
  return () => {
    if (!active) return
    active = false
    if (unlisten) {
      const stop = unlisten
      unlisten = null
      stop()
    }
  }
}

export type LogAppendKind = 'run' | 'service'

/**
 * 向后端登记增量日志推送：kind='run' 时 sessionId 与 getRunLogPage/tailRunLog
 * 同语义；afterOffset 传已加载的前向游标可衔接初始页（省略则从末尾开始）。
 */
export async function subscribeLogAppend(
  kind: LogAppendKind,
  sessionId: string,
  afterOffset?: number | null,
): Promise<void> {
  await invoke('subscribe_log_append', {
    kind,
    sessionId,
    afterOffset: afterOffset ?? null,
  })
}

/** 取消登记增量日志推送；失败静默（如会话已被后端清理）。 */
export async function unsubscribeLogAppend(
  kind: LogAppendKind,
  sessionId: string,
): Promise<void> {
  try {
    await invoke('unsubscribe_log_append', { kind, sessionId })
  } catch {
    // 后端已不持有该会话的推送登记：忽略。
  }
}
