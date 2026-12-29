import { useCallback, useEffect, useRef, useState } from 'react'

import { describeFailure } from './errors'

export interface HistoryPage<T> {
  revision: number
  items: T[]
  nextCursor: number | null
}

export type HistoryStatus = 'loading' | 'ready' | 'error'

export interface HistoryListState<T> {
  status: HistoryStatus
  items: T[]
  nextCursor: number | null
  error: string | null
  refreshError: string | null
  loadingMore: boolean
  loadMoreError: string | null
  reload: () => void
  loadMore: () => Promise<void>
}

export interface UseHistoryListOptions<T> {
  /** 切换登记项或其他重置条件时清空并重新读取第一页。 */
  resetKey: string
  /** 外部刷新令牌（页面刷新、启停操作后自增）：保留旧数据直到新结果到达。 */
  reloadToken?: number
  keyOf: (item: T) => string
  /** `beforeId` 为 `null` 时读取第一页；否则读取 `rowid < beforeId` 的下一页。 */
  loadPage: (beforeId: number | null) => Promise<HistoryPage<T>>
}

/**
 * 历史分页读取（请求 / 执行 / 服务会话共用）：
 * - `resetKey` 变化时清空并从第一页读取；
 * - `reloadToken` 变化时保留旧结果重新读取第一页，失败只提示刷新错误；
 * - 只接受版本不低于已展示快照的响应，且只合并当前游标对应的请求序号结果；
 * - `loadMore` 追加并按 `keyOf` 去重，失败保留现有列表与游标以便重试。
 */
export function useHistoryList<T>({
  resetKey,
  reloadToken = 0,
  keyOf,
  loadPage,
}: UseHistoryListOptions<T>): HistoryListState<T> {
  const [status, setStatus] = useState<HistoryStatus>('loading')
  const [items, setItems] = useState<T[]>([])
  const [nextCursor, setNextCursor] = useState<number | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [refreshError, setRefreshError] = useState<string | null>(null)
  const [loadingMore, setLoadingMore] = useState(false)
  const [loadMoreError, setLoadMoreError] = useState<string | null>(null)
  const [reloadNonce, setReloadNonce] = useState(0)

  const requestRef = useRef(0)
  const itemsRef = useRef<T[]>([])
  const revisionRef = useRef<number | null>(null)
  const lastResetKeyRef = useRef<string | null>(null)
  const loadingMoreRef = useRef(false)

  const loadPageRef = useRef(loadPage)
  const keyOfRef = useRef(keyOf)
  loadPageRef.current = loadPage
  keyOfRef.current = keyOf

  useEffect(() => {
    const resetChanged = lastResetKeyRef.current !== resetKey
    lastResetKeyRef.current = resetKey
    if (resetChanged) {
      itemsRef.current = []
      revisionRef.current = null
    }

    let alive = true
    const request = ++requestRef.current
    const hasItems = !resetChanged && itemsRef.current.length > 0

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

    loadPageRef.current(null).then(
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
  }, [resetKey, reloadToken, reloadNonce])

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
      const page = await loadPageRef.current(nextCursor)
      if (request !== requestRef.current) return
      if (revisionRef.current !== null && page.revision < revisionRef.current) return
      revisionRef.current = page.revision
      const seen = new Set(itemsRef.current.map((item) => keyOfRef.current(item)))
      const merged = [
        ...itemsRef.current,
        ...page.items.filter((item) => !seen.has(keyOfRef.current(item))),
      ]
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
  }, [nextCursor])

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
