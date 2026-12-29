/**
 * 后端 `pm-invalidation` 推送（评审 2.1 前端）折算为外壳失效信号。
 *
 * - revision 大于本地已见值时才折算为 `{ topic: 'navigation' }` 信号，
 *   驱动 App 现有的 pageRevision / refreshToken 重拉机制（去重防重复刷新）；
 * - 无 Tauri 事件桥（jsdom / 纯浏览器预览）时 `subscribeInvalidation`
 *   静默不启用，返回的信号始终为 null，行为与接入前完全一致。
 */
import { useEffect, useRef, useState } from 'react'

import { subscribeInvalidation } from '@/api/shellPort'

import type { InvalidationSignal } from './useShellInvalidation'

export function useBackendInvalidation(): InvalidationSignal | null {
  const [signal, setSignal] = useState<InvalidationSignal | null>(null)
  const nonceRef = useRef(0)
  const seenRevisionRef = useRef<number | null>(null)

  useEffect(() => {
    let active = true
    let unlisten: (() => void) | null = null
    void subscribeInvalidation((event) => {
      if (!active) return
      // 防御式校验：载荷必须携带有限数字 revision，否则忽略（不猜测含义）。
      if (typeof event.revision !== 'number' || !Number.isFinite(event.revision)) return
      const seen = seenRevisionRef.current
      if (seen !== null && event.revision <= seen) return
      seenRevisionRef.current = event.revision
      nonceRef.current += 1
      setSignal({ topic: 'navigation', nonce: nonceRef.current })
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
      active = false
      if (unlisten) {
        unlisten()
        unlisten = null
      }
    }
  }, [])

  return signal
}

/** 合并外壳端口（pm-navigate）与后端推送（pm-invalidation）两路失效信号：取较新的一路。 */
export function latestInvalidation(
  first: InvalidationSignal | null,
  second: InvalidationSignal | null,
): InvalidationSignal | null {
  if (first === null) return second
  if (second === null) return first
  return second.nonce >= first.nonce ? second : first
}
