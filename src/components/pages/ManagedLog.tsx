/**
 * 受管日志面板（doc/04 §4.3、§4.4、§6.1）：
 * - 数据只来自 `getRunLogPage` / `getServiceLogPage`（从文件尾向前读取一页）与
 *   `tailRunLog` / `tailServiceLog`（按字节游标向前增量刷新）；
 * - 只允许 stdout / stderr 两种受管日志流，不接受任意文件路径；
 * - 向前加载更早日志时按 `seq` 去重合并并保留当前阅读位置；
 * - 刷新新日志按 `seq` 去重合并，并保留滚动跟随/暂停跟随由 `LogViewer` 控制；
 * - 日志缺失（已清理）时展示缺失说明与摘要，并禁用刷新；失败保留现有内容可重试。
 */
import { useEffect, useMemo, useRef, useState } from 'react'

import type { LogEntryDto, LogPage, LoggingState } from '@/api/client'
import { LogViewer, type LogLine } from '@/components/LogViewer'
import { t } from '@/i18n'

import { describeFailure } from './errors'
import type { PagesPort } from './port'
import { ActionButton, InlineNotice, LoadingState } from './ui'

export type ManagedLogSource =
  | { kind: 'run'; runId: string }
  | { kind: 'service'; sessionId: string }

export interface ManagedLogPanelProps {
  port: PagesPort
  source: ManagedLogSource
}

type PanelStatus = 'loading' | 'ready' | 'error'

interface LogMeta {
  logAvailable: boolean
  loggingState: LoggingState
  degradedReason: string | null
  truncated: boolean
  truncatedAt: string | null
  totalBytes: number
  byteLimit: number
  summary: string | null
}

const MANAGED_STREAMS = ['stdout', 'stderr'] as const

function metaFromPage(page: LogPage): LogMeta {
  return {
    logAvailable: page.logAvailable,
    loggingState: page.loggingState,
    degradedReason: page.degradedReason,
    truncated: page.truncated,
    truncatedAt: page.truncatedAt,
    totalBytes: page.totalBytes,
    byteLimit: page.byteLimit,
    summary: page.summary,
  }
}

/** 按行起始偏移 `seq` 去重合并并按 `seq` 升序排列。 */
function mergeEntries(base: readonly LogEntryDto[], extra: readonly LogEntryDto[]): LogEntryDto[] {
  const seen = new Set(base.map((entry) => entry.seq))
  const merged = [...base, ...extra.filter((entry) => !seen.has(entry.seq))]
  merged.sort((left, right) => left.seq - right.seq)
  return merged
}

export function ManagedLogPanel({ port, source }: ManagedLogPanelProps) {
  const sourceKind = source.kind
  const sourceId = source.kind === 'run' ? source.runId : source.sessionId

  const [status, setStatus] = useState<PanelStatus>('loading')
  const [nonce, setNonce] = useState(0)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [entries, setEntries] = useState<LogEntryDto[]>([])
  const [meta, setMeta] = useState<LogMeta | null>(null)
  const [backwardCursor, setBackwardCursor] = useState<number | null>(null)
  const [earliestReached, setEarliestReached] = useState(false)
  const [loadingEarlier, setLoadingEarlier] = useState(false)
  const [loadEarlierError, setLoadEarlierError] = useState<string | null>(null)
  const [refreshingTail, setRefreshingTail] = useState(false)
  const [tailError, setTailError] = useState<string | null>(null)

  const epochRef = useRef(0)
  const tailCursorRef = useRef(0)
  const loadingEarlierRef = useRef(false)
  const refreshingTailRef = useRef(false)

  useEffect(() => {
    let alive = true
    const epoch = ++epochRef.current
    loadingEarlierRef.current = false
    refreshingTailRef.current = false
    setStatus('loading')
    setLoadError(null)
    setEntries([])
    setMeta(null)
    setBackwardCursor(null)
    setEarliestReached(false)
    setLoadingEarlier(false)
    setLoadEarlierError(null)
    setRefreshingTail(false)
    setTailError(null)

    const request =
      sourceKind === 'run'
        ? port.getRunLogPage(sourceId, {})
        : port.getServiceLogPage(sourceId, {})
    request.then(
      (page) => {
        if (!alive || epoch !== epochRef.current) return
        const ordered = [...page.entries].sort((left, right) => left.seq - right.seq)
        const lastEntry = ordered[ordered.length - 1]
        tailCursorRef.current = lastEntry ? lastEntry.offset : page.totalBytes
        setEntries(ordered)
        setMeta(metaFromPage(page))
        setBackwardCursor(page.nextCursor)
        setEarliestReached(page.nextCursor === null)
        setStatus('ready')
      },
      (cause: unknown) => {
        if (!alive || epoch !== epochRef.current) return
        setLoadError(describeFailure(cause).message)
        setStatus('error')
      },
    )

    return () => {
      alive = false
    }
  }, [port, sourceKind, sourceId, nonce])

  const loadEarlier = async () => {
    if (
      loadingEarlierRef.current ||
      status !== 'ready' ||
      backwardCursor === null ||
      meta === null ||
      !meta.logAvailable
    ) {
      return
    }
    const cursor = backwardCursor
    const epoch = epochRef.current
    loadingEarlierRef.current = true
    setLoadingEarlier(true)
    setLoadEarlierError(null)
    try {
      const page =
        sourceKind === 'run'
          ? await port.getRunLogPage(sourceId, { beforeOffset: cursor })
          : await port.getServiceLogPage(sourceId, { beforeOffset: cursor })
      if (epoch !== epochRef.current) return
      setEntries((previous) => mergeEntries(previous, page.entries))
      setMeta(metaFromPage(page))
      setBackwardCursor(page.nextCursor)
      setEarliestReached(page.nextCursor === null)
    } catch (cause) {
      if (epoch !== epochRef.current) return
      setLoadEarlierError(describeFailure(cause).message)
    } finally {
      loadingEarlierRef.current = false
      setLoadingEarlier(false)
    }
  }

  const refreshTail = async () => {
    if (
      refreshingTailRef.current ||
      status !== 'ready' ||
      meta === null ||
      !meta.logAvailable
    ) {
      return
    }
    const epoch = epochRef.current
    refreshingTailRef.current = true
    setRefreshingTail(true)
    setTailError(null)
    try {
      const page =
        sourceKind === 'run'
          ? await port.tailRunLog(sourceId, { afterOffset: tailCursorRef.current })
          : await port.tailServiceLog(sourceId, { afterOffset: tailCursorRef.current })
      if (epoch !== epochRef.current) return
      tailCursorRef.current = page.byteCursor
      setEntries((previous) => mergeEntries(previous, page.entries))
      setMeta(metaFromPage(page))
    } catch (cause) {
      if (epoch !== epochRef.current) return
      setTailError(describeFailure(cause).message)
    } finally {
      refreshingTailRef.current = false
      setRefreshingTail(false)
    }
  }

  const lines = useMemo<LogLine[]>(
    () =>
      entries.map((entry) => ({
        seq: entry.seq,
        timestamp: entry.timestamp ?? undefined,
        stream: entry.stream,
        text: entry.text,
        lineTruncated: entry.lineTruncated,
      })),
    [entries],
  )

  if (status === 'loading') {
    return <LoadingState label={t('logPanel.loading')} />
  }

  if (status === 'error') {
    return (
      <div className="pm-stack pm-stack--tight">
        <InlineNotice tone="error">
          {t('logPanel.loadError', { message: loadError ?? t('common.dash') })}
        </InlineNotice>
        <div className="pm-page__actions">
          <ActionButton onClick={() => setNonce((value) => value + 1)}>
            {t('common.retry')}
          </ActionButton>
        </div>
      </div>
    )
  }

  if (meta === null) return null

  return (
    <div className="pm-stack pm-stack--tight">
      <div className="pm-row pm-row--wrap">
        {meta.logAvailable && !earliestReached && backwardCursor !== null ? (
          <ActionButton
            size="sm"
            onClick={() => void loadEarlier()}
            pending={loadingEarlier}
            pendingLabel={t('logPanel.loadingEarlier')}
          >
            {t('logPanel.loadEarlier')}
          </ActionButton>
        ) : null}
        {meta.logAvailable && earliestReached ? (
          <span className="pm-meta">{t('logPanel.earliestReached')}</span>
        ) : null}
        <ActionButton
          size="sm"
          onClick={() => void refreshTail()}
          disabled={!meta.logAvailable}
          reason={!meta.logAvailable ? t('logPanel.refreshUnavailable') : ''}
          pending={refreshingTail}
          pendingLabel={t('logPanel.refreshingTail')}
        >
          {t('logPanel.refreshTail')}
        </ActionButton>
        {meta.summary ? (
          <span className="pm-meta">{t('logPanel.summary', { summary: meta.summary })}</span>
        ) : null}
      </div>

      {loadEarlierError ? (
        <InlineNotice tone="error">
          {t('logPanel.loadEarlierError', { message: loadEarlierError })}
        </InlineNotice>
      ) : null}
      {tailError ? (
        <InlineNotice tone="error">
          {t('logPanel.tailError', { message: tailError })}
        </InlineNotice>
      ) : null}

      <LogViewer
        lines={lines}
        logAvailable={meta.logAvailable}
        loggingState={meta.loggingState}
        degradedReason={meta.degradedReason ?? undefined}
        truncatedAt={meta.truncatedAt ?? undefined}
        truncated={meta.truncated}
        totalBytes={meta.totalBytes}
        byteLimit={meta.byteLimit}
        availableStreams={MANAGED_STREAMS}
      />
    </div>
  )
}
