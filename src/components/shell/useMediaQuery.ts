import { useEffect, useState } from 'react'

function readMatches(query: string): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return false
  try {
    return window.matchMedia(query).matches
  } catch {
    return false
  }
}

/**
 * 订阅媒体查询（系统深浅色、窄窗口断点等）；卸载时一定移除监听。
 * 无法检测时返回 false。
 */
export function useMediaQuery(query: string): boolean {
  const [matches, setMatches] = useState<boolean>(() => readMatches(query))

  useEffect(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return
    let list: MediaQueryList
    try {
      list = window.matchMedia(query)
    } catch {
      return
    }
    const handler = (event: MediaQueryListEvent) => {
      setMatches(typeof event.matches === 'boolean' ? event.matches : list.matches)
    }
    setMatches(list.matches)
    if (typeof list.addEventListener === 'function') {
      list.addEventListener('change', handler)
      return () => list.removeEventListener('change', handler)
    }
    if (typeof list.addListener === 'function') {
      list.addListener(handler)
      return () => list.removeListener(handler)
    }
    return undefined
  }, [query])

  return matches
}
