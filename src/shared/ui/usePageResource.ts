import { useCallback, useEffect, useRef, useState } from 'react'

import { describeFailure } from './errors'

export type PageResourceStatus = 'loading' | 'ready' | 'error'

export interface PageResource<T> {
  status: PageResourceStatus
  data: T | null
  /** 首次读取失败（没有可展示数据）时的错误摘要。 */
  error: string | null
  /** 已有数据时刷新失败的错误摘要；旧数据保留展示。 */
  refreshError: string | null
  reload: () => void
}

export interface PageResourceOptions<T> {
  /** 单调递增的刷新令牌（例如导航失效事件的主题计数）。 */
  refreshToken?: number
  /** 提取快照版本；版本低于已展示快照的迟到响应会被忽略。 */
  getRevision?: (data: T) => number
}

/**
 * 读取页面快照（doc/04 §7.1–§7.3）：
 * - 首次读取显示加载态；失败且没有旧数据时进入页面级错误。
 * - 刷新（手动、失效事件）期间保留旧快照；刷新失败只给出提示，不清空旧数据。
 * - 每次请求带序号与版本守卫，过期或迟到的响应不会覆盖较新的快照。
 */
export function usePageResource<T>(
  load: () => Promise<T>,
  options: PageResourceOptions<T> = {},
): PageResource<T> {
  const { refreshToken = 0, getRevision } = options
  const [status, setStatus] = useState<PageResourceStatus>('loading')
  const [data, setData] = useState<T | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [refreshError, setRefreshError] = useState<string | null>(null)
  const [reloadNonce, setReloadNonce] = useState(0)

  const dataRef = useRef<T | null>(null)
  const revisionRef = useRef<number | null>(null)
  const requestRef = useRef(0)
  const getRevisionRef = useRef(getRevision)
  getRevisionRef.current = getRevision

  useEffect(() => {
    let alive = true
    const request = ++requestRef.current
    const hasData = dataRef.current !== null
    if (!hasData) {
      setStatus('loading')
      setError(null)
    } else {
      setRefreshError(null)
    }

    load().then(
      (next) => {
        if (!alive || request !== requestRef.current) return
        const revisionGetter = getRevisionRef.current
        const nextRevision = revisionGetter ? revisionGetter(next) : null
        const currentRevision = revisionRef.current
        if (hasData && nextRevision !== null && currentRevision !== null && nextRevision < currentRevision) {
          // 迟到响应：版本低于当前已展示的快照，直接丢弃。
          return
        }
        dataRef.current = next
        revisionRef.current = nextRevision
        setData(next)
        setError(null)
        setRefreshError(null)
        setStatus('ready')
      },
      (cause: unknown) => {
        if (!alive || request !== requestRef.current) return
        const message = describeFailure(cause).message
        if (dataRef.current !== null) {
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
  }, [load, refreshToken, reloadNonce])

  const reload = useCallback(() => {
    setReloadNonce((value) => value + 1)
  }, [])

  return { status, data, error, refreshError, reload }
}
