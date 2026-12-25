/**
 * 后端 `pm-navigate` 事件（托盘/通知激活与二次启动）的路由订阅。
 *
 * `createShellPort().subscribe` 只把该事件折算成 `{ topic: 'navigation' }`
 * 失效信号，不携带目标路由；入口通过这里把载荷中的路由字符串交给 `<App>`，
 * 由 App 走与点击导航相同的 `navigate()` 路径。
 *
 * 与 shellPort 相同的清理约定：
 * - 卸载或退订发生在 Tauri 完成注册之前时，注册完成后立即退订；
 * - 没有 Tauri 事件桥（如纯浏览器预览）时静默忽略。
 */
import { listen } from '@tauri-apps/api/event'
import type { UnlistenFn } from '@tauri-apps/api/event'

export type NavigateEventHandler = (path: string) => void

/** 订阅 `pm-navigate`，返回退订函数。 */
export function subscribeNavigateEvents(handler: NavigateEventHandler): () => void {
  let active = true
  let unlisten: UnlistenFn | null = null
  void listen<string>('pm-navigate', (event) => {
    if (!active) return
    const payload = event.payload
    if (typeof payload === 'string' && payload.length > 0) {
      handler(payload)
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
      // 没有 Tauri 事件桥（如浏览器预览）：无需清理。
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
