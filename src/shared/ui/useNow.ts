import { useEffect, useState } from 'react'

/**
 * 每秒更新的当前时间戳，用于运行时长与倒计时。
 * `active` 为 false 时不创建定时器；卸载或停用时清除。
 */
export function useNow(active = true, intervalMs = 1000): number {
  const [now, setNow] = useState<number>(() => Date.now())

  useEffect(() => {
    if (!active) return undefined
    setNow(Date.now())
    const timer = window.setInterval(() => setNow(Date.now()), intervalMs)
    return () => window.clearInterval(timer)
  }, [active, intervalMs])

  return now
}
