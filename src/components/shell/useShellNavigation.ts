import { useCallback, useEffect, useRef, useState } from 'react'

import type { ShellNavigationSnapshot, ShellPort } from './contracts'
import { errorMessage } from './format'
import { useTopicRevision, type InvalidationSignal } from './useShellInvalidation'

export type ShellNavigationStatus = 'unavailable' | 'loading' | 'ready' | 'error'

export interface ShellNavigationController {
  status: ShellNavigationStatus
  snapshot: ShellNavigationSnapshot | null
  error: string | null
  reload: () => void
}

/**
 * 读取导航快照（任务 / 服务 / 插件 / 网关）。
 * - 没有端口：unavailable（界面显示明确空态，不伪造列表）。
 * - 首次读取中：loading；失败且没有旧快照：error。
 * - 已有快照时刷新失败保留旧快照，不打断界面。
 */
export function useShellNavigation(
  port: ShellPort | null,
  invalidation: InvalidationSignal | null = null,
): ShellNavigationController {
  const topicRevision = useTopicRevision(invalidation, 'navigation')
  const [status, setStatus] = useState<ShellNavigationStatus>(port ? 'loading' : 'unavailable')
  const [snapshot, setSnapshot] = useState<ShellNavigationSnapshot | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [reloadNonce, setReloadNonce] = useState(0)
  const snapshotRef = useRef<ShellNavigationSnapshot | null>(null)
  const requestRef = useRef(0)

  useEffect(() => {
    if (!port) {
      snapshotRef.current = null
      requestRef.current += 1
      setSnapshot(null)
      setError(null)
      setStatus('unavailable')
      return undefined
    }
    let alive = true
    const request = ++requestRef.current
    if (!snapshotRef.current) setStatus('loading')
    setError(null)
    port.loadNavigation().then(
      (next) => {
        if (!alive || request !== requestRef.current) return
        snapshotRef.current = next
        setSnapshot(next)
        setStatus('ready')
      },
      (cause: unknown) => {
        if (!alive || request !== requestRef.current) return
        setError(errorMessage(cause))
        if (!snapshotRef.current) setStatus('error')
      },
    )
    return () => {
      alive = false
    }
  }, [port, reloadNonce, topicRevision])

  const reload = useCallback(() => {
    setReloadNonce((value) => value + 1)
  }, [])

  return { status, snapshot, error, reload }
}
