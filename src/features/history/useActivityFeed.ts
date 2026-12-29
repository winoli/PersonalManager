import { useCallback, useEffect, useRef, useState } from 'react'

import type {
  ActivityCategory,
  ActivityItem,
  ActivityQuery,
  ActivitySeverity,
} from '@/api/client'

import { describeFailure } from '@/shared/ui/errors'
import type { PagesPort } from '@/shared/ui/port'

export type ActivityRange = 'all' | 'hour' | 'day' | 'week' | 'month'

export interface ActivityFilters {
  category: ActivityCategory | 'all'
  severity: ActivitySeverity | 'all'
  range: ActivityRange
  includeRemoved: boolean
}

export const ACTIVITY_PAGE_SIZE = 50

const HOUR_MS = 60 * 60 * 1000

/** 时间范围筛选的起点（RFC 3339 UTC）；`all` 不加下界。 */
export function activityRangeStart(range: ActivityRange, now: number): string | null {
  switch (range) {
    case 'hour':
      return new Date(now - HOUR_MS).toISOString()
    case 'day':
      return new Date(now - 24 * HOUR_MS).toISOString()
    case 'week':
      return new Date(now - 7 * 24 * HOUR_MS).toISOString()
    case 'month':
      return new Date(now - 30 * 24 * HOUR_MS).toISOString()
    default:
      return null
  }
}

function buildQuery(filters: ActivityFilters, beforeId: number | null): ActivityQuery {
  const query: ActivityQuery = {
    limit: ACTIVITY_PAGE_SIZE,
    includeRemoved: filters.includeRemoved,
  }
  if (filters.category !== 'all') query.category = filters.category
  if (filters.severity !== 'all') query.severity = filters.severity
  const from = activityRangeStart(filters.range, Date.now())
  if (from) query.from = from
  if (beforeId !== null) query.beforeId = beforeId
  return query
}

export type ActivityFeedStatus = 'loading' | 'ready' | 'error'

export interface ActivityFeed {
  status: ActivityFeedStatus
  items: ActivityItem[]
  nextCursor: number | null
  error: string | null
  refreshError: string | null
  loadingMore: boolean
  loadMoreError: string | null
  reload: () => void
  loadMore: () => Promise<void>
}

/**
 * 活动分页读取：筛选变化时重置并从第一页读取；`refreshToken` 变化时重新读取第一页
 * 并保留旧结果直到新结果到达；只接受版本不低于已展示快照的响应。
 */
export function useActivityFeed(
  port: PagesPort,
  filters: ActivityFilters,
  refreshToken: number,
): ActivityFeed {
  const [status, setStatus] = useState<ActivityFeedStatus>('loading')
  const [items, setItems] = useState<ActivityItem[]>([])
  const [nextCursor, setNextCursor] = useState<number | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [refreshError, setRefreshError] = useState<string | null>(null)
  const [loadingMore, setLoadingMore] = useState(false)
  const [loadMoreError, setLoadMoreError] = useState<string | null>(null)
  const [reloadNonce, setReloadNonce] = useState(0)

  const requestRef = useRef(0)
  const itemsRef = useRef<ActivityItem[]>([])
  const revisionRef = useRef<number | null>(null)
  const lastFilterKeyRef = useRef<string | null>(null)
  const loadingMoreRef = useRef(false)

  const filterKey = `${filters.category}|${filters.severity}|${filters.range}|${filters.includeRemoved ? '1' : '0'}`

  useEffect(() => {
    const filterChanged = lastFilterKeyRef.current !== filterKey && lastFilterKeyRef.current !== null
    lastFilterKeyRef.current = filterKey
    if (filterChanged) {
      itemsRef.current = []
      revisionRef.current = null
    }

    let alive = true
    const request = ++requestRef.current
    const hasItems = !filterChanged && itemsRef.current.length > 0

    if (hasItems) {
      setRefreshError(null)
    } else {
      itemsRef.current = []
      setItems([])
      setNextCursor(null)
      setError(null)
      setStatus('loading')
    }
    setLoadMoreError(null)

    port.getActivityPage(buildQuery(filters, null)).then(
      (page) => {
        if (!alive || request !== requestRef.current) return
        if (hasItems && revisionRef.current !== null && page.revision < revisionRef.current) {
          // 迟到响应：版本低于当前已展示的快照。
          return
        }
        revisionRef.current = page.revision
        itemsRef.current = page.items
        setItems(page.items)
        setNextCursor(page.nextCursor)
        setStatus('ready')
        setError(null)
        setRefreshError(null)
      },
      (cause: unknown) => {
        if (!alive || request !== requestRef.current) return
        const message = describeFailure(cause).message
        if (hasItems) {
          setRefreshError(message)
        } else {
          setError(message)
          setStatus('error')
        }
      },
    )

    return () => {
      alive = false
    }
    // 依赖键由筛选值拼接而成，避免对象身份变化导致重复请求。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [port, filterKey, refreshToken, reloadNonce])

  const reload = useCallback(() => {
    setReloadNonce((value) => value + 1)
  }, [])

  const loadMore = useCallback(async () => {
    if (loadingMoreRef.current || nextCursor === null) return
    loadingMoreRef.current = true
    setLoadingMore(true)
    setLoadMoreError(null)
    const request = requestRef.current
    try {
      const page = await port.getActivityPage(buildQuery(filters, nextCursor))
      if (request !== requestRef.current) return
      if (revisionRef.current !== null && page.revision < revisionRef.current) return
      revisionRef.current = page.revision
      const seen = new Set(itemsRef.current.map((item) => item.id))
      const merged = [...itemsRef.current, ...page.items.filter((item) => !seen.has(item.id))]
      itemsRef.current = merged
      setItems(merged)
      setNextCursor(page.nextCursor)
    } catch (cause) {
      if (request !== requestRef.current) return
      setLoadMoreError(describeFailure(cause).message)
    } finally {
      loadingMoreRef.current = false
      setLoadingMore(false)
    }
  }, [port, filters, nextCursor])

  return {
    status,
    items,
    nextCursor,
    error,
    refreshError,
    loadingMore,
    loadMoreError,
    reload,
    loadMore,
  }
}
