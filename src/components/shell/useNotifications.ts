import { useCallback, useEffect, useRef, useState } from 'react'

import type { ShellNotificationItem, ShellNotificationSnapshot, ShellPort } from './contracts'
import { errorMessage } from './format'
import { useTopicRevision, type InvalidationSignal } from './useShellInvalidation'

export type NotificationsStatus = 'unavailable' | 'loading' | 'ready' | 'error'

export interface NotificationsController {
  status: NotificationsStatus
  snapshot: ShellNotificationSnapshot | null
  unreadCount: number
  error: string | null
  actionError: string | null
  marking: boolean
  canMarkRead: boolean
  canMarkAll: boolean
  refresh: () => void
  markRead: (ids: readonly string[]) => Promise<void>
  markAllRead: () => Promise<void>
  clearActionError: () => void
}

/**
 * 通知中心数据：未读数量、最近通知与已读操作。
 * 所有结果都来自端口；缺少能力时状态为 unavailable，不伪造未读数量。
 */
export function useNotifications(
  port: ShellPort | null,
  invalidation: InvalidationSignal | null = null,
): NotificationsController {
  const topicRevision = useTopicRevision(invalidation, 'notifications')
  const hasLoader = typeof port?.loadNotifications === 'function'
  const [status, setStatus] = useState<NotificationsStatus>(hasLoader ? 'loading' : 'unavailable')
  const [snapshot, setSnapshot] = useState<ShellNotificationSnapshot | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [marking, setMarking] = useState(false)
  const [refreshNonce, setRefreshNonce] = useState(0)
  const snapshotRef = useRef<ShellNotificationSnapshot | null>(null)
  const aliveRef = useRef(true)
  const markSequenceRef = useRef(0)

  useEffect(() => {
    aliveRef.current = true
    return () => {
      aliveRef.current = false
    }
  }, [])

  useEffect(() => {
    if (!port?.loadNotifications) {
      snapshotRef.current = null
      setSnapshot(null)
      setError(null)
      setStatus('unavailable')
      return undefined
    }
    let alive = true
    if (!snapshotRef.current) setStatus('loading')
    setError(null)
    port.loadNotifications().then(
      (next) => {
        if (!alive) return
        snapshotRef.current = next
        setSnapshot(next)
        setStatus('ready')
      },
      (cause: unknown) => {
        if (!alive) return
        setError(errorMessage(cause))
        if (!snapshotRef.current) setStatus('error')
      },
    )
    return () => {
      alive = false
    }
  }, [port, refreshNonce, topicRevision])

  const refresh = useCallback(() => {
    setActionError(null)
    setRefreshNonce((value) => value + 1)
  }, [])

  const clearActionError = useCallback(() => setActionError(null), [])

  const applySnapshot = useCallback((next: ShellNotificationSnapshot) => {
    snapshotRef.current = next
    setSnapshot(next)
    setStatus('ready')
    setError(null)
  }, [])

  const markRead = useCallback(
    async (ids: readonly string[]) => {
      if (ids.length === 0) return
      if (!port?.markNotificationsRead) return
      const sequence = ++markSequenceRef.current
      setActionError(null)
      setMarking(true)
      try {
        const next = await port.markNotificationsRead(ids)
        if (!aliveRef.current || sequence !== markSequenceRef.current) return
        applySnapshot(next)
      } catch (cause) {
        if (!aliveRef.current || sequence !== markSequenceRef.current) return
        setActionError(errorMessage(cause))
      } finally {
        if (aliveRef.current && sequence === markSequenceRef.current) setMarking(false)
      }
    },
    [port, applySnapshot],
  )

  const markAllRead = useCallback(async () => {
    if (!port) return
    if (typeof port.markAllNotificationsRead === 'function') {
      const sequence = ++markSequenceRef.current
      setActionError(null)
      setMarking(true)
      try {
        const next = await port.markAllNotificationsRead()
        if (!aliveRef.current || sequence !== markSequenceRef.current) return
        applySnapshot(next)
      } catch (cause) {
        if (!aliveRef.current || sequence !== markSequenceRef.current) return
        setActionError(errorMessage(cause))
      } finally {
        if (aliveRef.current && sequence === markSequenceRef.current) setMarking(false)
      }
      return
    }
    if (typeof port.markNotificationsRead !== 'function') return
    const current = snapshotRef.current
    if (!current) return
    const unreadIds: string[] = current.items
      .filter((item: ShellNotificationItem) => !item.read)
      .map((item) => item.id)
    if (unreadIds.length === 0) return
    await markRead(unreadIds)
  }, [port, applySnapshot, markRead])

  const canMarkRead = typeof port?.markNotificationsRead === 'function'
  const canMarkAll = typeof port?.markAllNotificationsRead === 'function' || canMarkRead
  const unreadCount = status === 'ready' && snapshot ? Math.max(0, snapshot.unreadCount) : 0

  return {
    status,
    snapshot,
    unreadCount,
    error,
    actionError,
    marking,
    canMarkRead,
    canMarkAll,
    refresh,
    markRead,
    markAllRead,
    clearActionError,
  }
}
