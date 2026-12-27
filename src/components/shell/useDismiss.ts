import { useEffect, useRef, type RefObject } from 'react'

/**
 * 点击弹层外部时触发关闭。`ref` 应同时包住触发按钮与弹层本身，
 * 这样点击触发按钮由按钮自身切换开关，不会被误判为“外部”。
 */
export function useDismiss(
  ref: RefObject<HTMLElement | null>,
  active: boolean,
  onDismiss: () => void,
): void {
  const callbackRef = useRef(onDismiss)
  callbackRef.current = onDismiss

  useEffect(() => {
    if (!active) return undefined
    const handler = (event: MouseEvent) => {
      const target = event.target as Node | null
      if (!target) return
      if (ref.current && ref.current.contains(target)) return
      callbackRef.current()
    }
    document.addEventListener('mousedown', handler)
    return () => document.removeEventListener('mousedown', handler)
  }, [ref, active])
}
