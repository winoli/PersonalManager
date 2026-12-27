import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
  type UIEvent as ReactUIEvent,
} from 'react'
import {
  AlertTriangle,
  ArrowDownToLine,
  ChevronDown,
  ChevronUp,
  CircleX,
  Copy,
  Pause,
  Play,
  Terminal,
  X,
  Zap,
} from 'lucide-react'

import { formatClockTimeMs, formatDateTime, isoTitle, t, type MessageKey } from '@/i18n'

import { errorMessage, formatBytes, formatCount } from './shell/format'

export type LogStream = 'stdout' | 'stderr' | 'protocol' | 'warning'

export interface LogLine {
  seq: number
  /** 原始 RFC 3339 时间；缺失时该行不显示时间列。 */
  timestamp?: string
  stream: LogStream
  text: string
  /** 该行超过单行上限已被截断：在行尾显示标记，不改变原文。 */
  lineTruncated?: boolean
}

export type LoggingState = 'ok' | 'degraded'

export interface LogViewerProps {
  lines: readonly LogLine[]
  /** false 表示日志已按保留策略清理，只展示说明，不渲染日志区域。 */
  logAvailable?: boolean
  loggingState?: LoggingState
  degradedReason?: string
  truncatedAt?: string
  truncated?: boolean
  totalBytes?: number
  byteLimit?: number
  /**
   * 实时追加订阅：返回退订函数；组件卸载时一定会调用一次。
   * 批次直接进入显示行，不为每一行创建订阅或复杂组件。
   */
  subscribe?: (onBatch: (batch: readonly LogLine[]) => void) => () => void
  /** 自定义复制实现（如走桌面 IPC 剪贴板）；未提供时使用 navigator.clipboard。 */
  onCopy?: (text: string) => void | Promise<void>
  /** 只允许这些流出现在筛选按钮中（受管日志只用 stdout / stderr）；未提供时显示全部。 */
  availableStreams?: readonly LogStream[]
  defaultFollowing?: boolean
  height?: number | string
  rowHeight?: number
  className?: string
}

type StreamFilter = 'all' | LogStream

const FILTERS: ReadonlyArray<{ id: StreamFilter; labelKey: MessageKey }> = [
  { id: 'all', labelKey: 'log.filter.all' },
  { id: 'stdout', labelKey: 'log.filter.stdout' },
  { id: 'stderr', labelKey: 'log.filter.stderr' },
  { id: 'protocol', labelKey: 'log.filter.protocol' },
  { id: 'warning', labelKey: 'log.filter.warning' },
]

const OVERSCAN_ROWS = 8
const FALLBACK_HEIGHT = 320
const FALLBACK_ROW_HEIGHT = 22

interface SearchMatch {
  rowIndex: number
  start: number
  end: number
}

interface CopyNotice {
  kind: 'copied' | 'failed'
  count: number
  message: string
}

function streamGlyph(stream: LogStream): ReactNode {
  const props = { size: 14, strokeWidth: 1.75, 'aria-hidden': true } as const
  switch (stream) {
    case 'stderr':
      return <CircleX {...props} />
    case 'protocol':
      return <Zap {...props} />
    case 'warning':
      return <AlertTriangle {...props} />
    case 'stdout':
    default:
      return <Terminal {...props} />
  }
}

function countStreams(lines: readonly LogLine[]): Record<LogStream, number> {
  const counts: Record<LogStream, number> = { stdout: 0, stderr: 0, protocol: 0, warning: 0 }
  for (const line of lines) counts[line.stream] += 1
  return counts
}

function findMatches(rows: readonly LogLine[], needle: string): SearchMatch[] {
  if (needle.length === 0) return []
  const matches: SearchMatch[] = []
  rows.forEach((row, rowIndex) => {
    const haystack = row.text.toLocaleLowerCase()
    let from = 0
    while (from <= haystack.length) {
      const found = haystack.indexOf(needle, from)
      if (found < 0) break
      matches.push({ rowIndex, start: found, end: found + needle.length })
      from = found + needle.length
    }
  })
  return matches
}

function serializeRows(rows: readonly LogLine[]): string {
  return rows
    .map((row) => (row.timestamp ? `${formatClockTimeMs(row.timestamp)} ${row.text}` : row.text))
    .join('\n')
}

function readClipboard(): Clipboard | null {
  if (typeof navigator === 'undefined') return null
  const clipboard = navigator.clipboard
  return clipboard && typeof clipboard.writeText === 'function' ? clipboard : null
}

/**
 * 可复用虚拟日志查看器（doc/04 §6.1）：
 * - 只读取主题日志语义令牌与日志字阶；不硬编码颜色；
 * - 固定行高虚拟滚动，仅渲染可见窗口（最多约 30 行 DOM）；
 * - 支持流筛选、搜索与命中导航、暂停跟随 / 回到底部、复制、降级警告与截断状态。
 */
export function LogViewer({
  lines,
  logAvailable = true,
  loggingState = 'ok',
  degradedReason,
  truncatedAt,
  truncated = false,
  totalBytes,
  byteLimit,
  subscribe,
  onCopy,
  availableStreams,
  defaultFollowing = true,
  height = FALLBACK_HEIGHT,
  rowHeight = FALLBACK_ROW_HEIGHT,
  className,
}: LogViewerProps) {
  const numericHeight =
    typeof height === 'number' && Number.isFinite(height) && height > 0 ? height : FALLBACK_HEIGHT
  const rh =
    Number.isFinite(rowHeight) && rowHeight >= 12 ? rowHeight : FALLBACK_ROW_HEIGHT
  const viewportHeight = numericHeight
  const viewportStyleHeight: number | string = typeof height === 'string' ? height : numericHeight

  const rootRef = useRef<HTMLDivElement | null>(null)
  const viewportRef = useRef<HTMLDivElement | null>(null)
  const searchInputRef = useRef<HTMLInputElement | null>(null)
  const aliveRef = useRef(true)
  const copySequenceRef = useRef(0)

  const [appended, setAppended] = useState<LogLine[]>([])
  const [filter, setFilter] = useState<StreamFilter>('all')
  const [query, setQuery] = useState('')
  const [hitIndex, setHitIndex] = useState(0)
  const [following, setFollowing] = useState<boolean>(defaultFollowing)
  const [scrollTop, setScrollTop] = useState(0)
  const [copyNotice, setCopyNotice] = useState<CopyNotice | null>(null)

  useEffect(() => {
    aliveRef.current = true
    return () => {
      aliveRef.current = false
    }
  }, [])

  // 实时追加订阅：先重置批次缓冲，再订阅；卸载/切换订阅时退订一次。
  useEffect(() => {
    if (!subscribe || logAvailable === false) return undefined
    setAppended((previous) => (previous.length === 0 ? previous : []))
    const unsubscribe = subscribe((batch) => {
      if (batch.length === 0) return
      setAppended((previous) => [...previous, ...batch])
    })
    return () => {
      unsubscribe()
    }
  }, [subscribe, logAvailable])

  const displayLines = useMemo<LogLine[]>(
    () => (subscribe ? [...lines, ...appended] : [...lines]),
    [lines, appended, subscribe],
  )

  const rows = useMemo<LogLine[]>(
    () => (filter === 'all' ? displayLines : displayLines.filter((line) => line.stream === filter)),
    [displayLines, filter],
  )

  const streamCounts = useMemo(() => countStreams(displayLines), [displayLines])

  const filterOptions = useMemo(
    () =>
      FILTERS.filter(
        (option) =>
          option.id === 'all' ||
          !availableStreams ||
          availableStreams.some((stream) => stream === option.id),
      ),
    [availableStreams],
  )

  const needle = query.trim().toLocaleLowerCase()

  const matches = useMemo<SearchMatch[]>(() => findMatches(rows, needle), [rows, needle])

  const matchesByRow = useMemo(() => {
    const map = new Map<number, Array<{ start: number; end: number; hit: number }>>()
    matches.forEach((match, hit) => {
      const entry = { start: match.start, end: match.end, hit }
      const existing = map.get(match.rowIndex)
      if (existing) existing.push(entry)
      else map.set(match.rowIndex, [entry])
    })
    return map
  }, [matches])

  const currentHit = matches.length > 0 ? Math.min(hitIndex, matches.length - 1) : -1
  const currentRowIndex = currentHit >= 0 ? matches[currentHit]?.rowIndex ?? -1 : -1

  const totalHeight = rows.length * rh
  const maxScroll = Math.max(0, totalHeight - viewportHeight)
  const effectiveScrollTop = Math.min(Math.max(0, scrollTop), maxScroll)
  const firstVisibleRow = Math.floor(effectiveScrollTop / rh)
  const lastVisibleRow = Math.ceil((effectiveScrollTop + viewportHeight) / rh)
  const startRow = Math.max(0, firstVisibleRow - OVERSCAN_ROWS)
  // 暂停跟随时不向下预取：新追加的日志保持在视口之外，直到用户回到底部。
  const endRow = Math.min(
    rows.length,
    lastVisibleRow + (following ? OVERSCAN_ROWS : 0),
  )

  const visibleIndices = useMemo(() => {
    const indices: number[] = []
    for (let index = startRow; index < endRow; index += 1) indices.push(index)
    return indices
  }, [startRow, endRow])

  // 向前加载更早日志（prepend）：保持原本首行的视口位置，避免阅读位置跳动。
  // 声明在跟随 effect 之前：跟随开启时随后由跟随 effect 覆盖为底部。
  const anchorRef = useRef<{ lines: readonly LogLine[]; filter: StreamFilter }>({
    lines: [],
    filter: 'all',
  })
  useEffect(() => {
    const previous = anchorRef.current
    anchorRef.current = { lines: displayLines, filter }
    if (previous.filter !== filter) return
    const oldFirstSeq = previous.lines[0]?.seq
    if (oldFirstSeq === undefined || previous.lines.length === 0) return
    const newFirstSeq = displayLines[0]?.seq
    if (newFirstSeq === oldFirstSeq) return
    const oldIndex = displayLines.findIndex((line) => line.seq === oldFirstSeq)
    if (oldIndex <= 0) return
    const addedRows =
      filter === 'all'
        ? oldIndex
        : displayLines.slice(0, oldIndex).filter((line) => line.stream === filter).length
    if (addedRows <= 0) return
    const viewport = viewportRef.current
    if (viewport) viewport.scrollTop += addedRows * rh
    setScrollTop((previousTop) => previousTop + addedRows * rh)
  }, [displayLines, filter, rh])

  // 跟随模式：行数变化或重新开启跟随时滚动到底部。
  useEffect(() => {
    if (!following) return
    const bottom = Math.max(0, rows.length * rh - viewportHeight)
    const viewport = viewportRef.current
    if (viewport && viewport.scrollTop !== bottom) viewport.scrollTop = bottom
    setScrollTop((previous) => (previous === bottom ? previous : bottom))
  }, [following, rows.length, rh, viewportHeight])

  // 搜索命中：暂停跟随并把当前命中行滚动到视口居中。
  useEffect(() => {
    if (!needle || currentHit < 0) return
    const match = matches[currentHit]
    if (!match) return
    setFollowing(false)
    const target = Math.max(
      0,
      match.rowIndex * rh - Math.floor(viewportHeight / 2) + Math.floor(rh / 2),
    )
    const viewport = viewportRef.current
    if (viewport && viewport.scrollTop !== target) viewport.scrollTop = target
    setScrollTop((previous) => (previous === target ? previous : target))
  }, [needle, matches, currentHit, rh, viewportHeight])

  // Ctrl+F / Cmd+F：仅当焦点在查看器内或页面主体时接管，避免劫持其他区域。
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (!(event.ctrlKey || event.metaKey) || event.altKey) return
      if (event.key.toLowerCase() !== 'f') return
      const active = document.activeElement
      const inRoot = rootRef.current !== null && active !== null && rootRef.current.contains(active)
      if (active !== document.body && !inRoot) return
      event.preventDefault()
      searchInputRef.current?.focus()
    }
    window.addEventListener('keydown', handleKeyDown)
    return () => window.removeEventListener('keydown', handleKeyDown)
  }, [])

  const scrollToTop = () => {
    const viewport = viewportRef.current
    if (viewport) viewport.scrollTop = 0
    setScrollTop(0)
  }

  const chooseFilter = (next: StreamFilter) => {
    setFilter(next)
    setHitIndex(0)
    scrollToTop()
  }

  const clearSearch = () => {
    setQuery('')
    setHitIndex(0)
  }

  const resetFilters = () => {
    setFilter('all')
    setQuery('')
    setHitIndex(0)
    scrollToTop()
  }

  const stepHit = (delta: number) => {
    if (matches.length === 0) return
    setHitIndex((index) => {
      const base = Math.min(index, matches.length - 1)
      return (base + delta + matches.length) % matches.length
    })
  }

  const handleSearchKeyDown = (event: ReactKeyboardEvent<HTMLInputElement>) => {
    if (event.key === 'Escape') {
      event.preventDefault()
      clearSearch()
      return
    }
    if (event.key === 'Enter') {
      event.preventDefault()
      stepHit(event.shiftKey ? -1 : 1)
    }
  }

  const handleScroll = (event: ReactUIEvent<HTMLDivElement>) => {
    const element = event.currentTarget
    const top = element.scrollTop
    setScrollTop(top)
    const atBottom = top + viewportHeight >= rows.length * rh - rh
    setFollowing(atBottom)
  }

  const clipboard = readClipboard()
  const copySupported = typeof onCopy === 'function' || clipboard !== null
  const copyDisabledReason =
    rows.length === 0
      ? t('log.copyEmptyReason')
      : !copySupported
        ? t('log.copyUnsupportedReason')
        : undefined

  const handleCopy = async () => {
    if (rows.length === 0 || !copySupported) return
    const text = serializeRows(rows)
    const count = rows.length
    const sequence = ++copySequenceRef.current
    try {
      if (onCopy) await onCopy(text)
      else if (clipboard) await clipboard.writeText(text)
      if (!aliveRef.current || sequence !== copySequenceRef.current) return
      setCopyNotice({ kind: 'copied', count, message: '' })
    } catch (cause) {
      if (!aliveRef.current || sequence !== copySequenceRef.current) return
      setCopyNotice({ kind: 'failed', count, message: errorMessage(cause) })
    }
  }

  const renderRowText = (rowIndex: number, text: string): ReactNode => {
    const rowMatches = matchesByRow.get(rowIndex)
    if (!rowMatches || rowMatches.length === 0) return text
    const parts: ReactNode[] = []
    let cursor = 0
    for (const match of rowMatches) {
      if (match.start > cursor) parts.push(text.slice(cursor, match.start))
      parts.push(
        <mark
          key={`${rowIndex}-${match.start}`}
          className="pm-log__mark"
          data-current-hit={match.hit === currentHit ? 'true' : undefined}
        >
          {text.slice(match.start, match.end)}
        </mark>,
      )
      cursor = match.end
    }
    if (cursor < text.length) parts.push(text.slice(cursor))
    return parts
  }

  const rootClassName = className ? `pm-log ${className}` : 'pm-log'

  if (logAvailable === false) {
    return (
      <div className={rootClassName} data-log-state={loggingState}>
        <div className="pm-log__cleared">
          <p className="pm-log__clearedTitle">{t('log.clearedTitle')}</p>
          <p className="pm-log__clearedBody">{t('log.clearedBody')}</p>
        </div>
      </div>
    )
  }

  const title = truncated || loggingState === 'degraded' ? t('log.truncated') : null
  const degradedReasonText = degradedReason?.trim() ? degradedReason.trim() : t('log.degradedReasonUnknown')

  return (
    <div className={rootClassName} data-log-state={loggingState} ref={rootRef}>
      {loggingState === 'degraded' ? (
        <div className="pm-log__degraded" role="alert">
          <AlertTriangle size={16} strokeWidth={1.75} aria-hidden="true" />
          <div className="pm-log__degradedBody">
            <p className="pm-log__degradedTitle">{t('log.degradedTitle')}</p>
            <p className="pm-log__degradedReason">
              {t('log.degradedReason', { reason: degradedReasonText })}
            </p>
            {truncatedAt ? (
              <p className="pm-log__degradedTime">
                <time dateTime={truncatedAt} title={isoTitle(truncatedAt)}>
                  {t('log.degradedAt', { time: formatDateTime(truncatedAt) })}
                </time>
              </p>
            ) : null}
          </div>
        </div>
      ) : null}

      <div className="pm-log__toolbar" role="toolbar" aria-label={t('log.toolbarLabel')}>
        <div className="pm-log__filters" role="group" aria-label={t('log.filtersLabel')}>
          {filterOptions.map((option) => {
            const label = t(option.labelKey)
            const count = option.id === 'all' ? displayLines.length : streamCounts[option.id]
            return (
              <button
                key={option.id}
                type="button"
                className="pm-log__chip"
                data-stream={option.id}
                aria-label={t('log.filterChipAria', { label, count })}
                aria-pressed={filter === option.id}
                onClick={() => chooseFilter(option.id)}
              >
                <span className="pm-log__chipDot" aria-hidden="true" />
                <span>{label}</span>
                <span className="pm-log__chipCount" aria-hidden="true">
                  {count}
                </span>
              </button>
            )
          })}
        </div>

        <div className="pm-log__search">
          <input
            ref={searchInputRef}
            type="search"
            className="pm-log__searchInput"
            value={query}
            onChange={(event) => {
              setQuery(event.target.value)
              setHitIndex(0)
            }}
            onKeyDown={handleSearchKeyDown}
            placeholder={t('log.searchPlaceholder')}
            aria-label={t('log.searchLabel')}
            autoComplete="off"
            spellCheck={false}
          />
          {query ? (
            <button
              type="button"
              className="pm-log__iconButton"
              aria-label={t('log.searchClear')}
              title={t('log.searchClear')}
              onClick={() => {
                clearSearch()
                searchInputRef.current?.focus()
              }}
            >
              <X size={14} strokeWidth={1.75} aria-hidden="true" />
            </button>
          ) : null}
          {needle ? (
            <span className="pm-log__hits pm-tabular" role="status" aria-live="polite">
              {currentHit >= 0
                ? t('log.searchHits', { current: currentHit + 1, total: matches.length })
                : t('log.searchNoHits')}
            </span>
          ) : null}
          <button
            type="button"
            className="pm-log__iconButton"
            aria-label={t('log.searchPrev')}
            title={t('log.searchPrev')}
            disabled={matches.length === 0}
            onClick={() => stepHit(-1)}
          >
            <ChevronUp size={14} strokeWidth={1.75} aria-hidden="true" />
          </button>
          <button
            type="button"
            className="pm-log__iconButton"
            aria-label={t('log.searchNext')}
            title={t('log.searchNext')}
            disabled={matches.length === 0}
            onClick={() => stepHit(1)}
          >
            <ChevronDown size={14} strokeWidth={1.75} aria-hidden="true" />
          </button>
        </div>

        <div className="pm-log__actions">
          <span
            className="pm-badge"
            data-tone={following ? 'success' : 'warning'}
            data-follow-state={following ? 'following' : 'paused'}
          >
            {following ? t('log.followingBadge') : t('log.followPausedBadge')}
          </span>
          <button
            type="button"
            className="pm-button pm-button--secondary pm-button--sm"
            aria-pressed={following}
            onClick={() => setFollowing((value) => !value)}
          >
            {following ? (
              <Pause size={14} strokeWidth={1.75} aria-hidden="true" />
            ) : (
              <Play size={14} strokeWidth={1.75} aria-hidden="true" />
            )}
            <span>{following ? t('log.followPause') : t('log.followResume')}</span>
          </button>
          {!following ? (
            <button
              type="button"
              className="pm-button pm-button--secondary pm-button--sm"
              onClick={() => setFollowing(true)}
            >
              <ArrowDownToLine size={14} strokeWidth={1.75} aria-hidden="true" />
              <span>{t('log.backToBottom')}</span>
            </button>
          ) : null}
          <button
            type="button"
            className="pm-button pm-button--secondary pm-button--sm"
            aria-label={t('log.copy')}
            title={copyDisabledReason ?? t('log.copy')}
            disabled={copyDisabledReason !== undefined}
            onClick={() => {
              void handleCopy()
            }}
          >
            <Copy size={14} strokeWidth={1.75} aria-hidden="true" />
            <span>{t('log.copy')}</span>
          </button>
        </div>
      </div>

      {displayLines.length > 0 ? (
        <div className="pm-log__meta">
          {typeof totalBytes === 'number' ? (
            <span className="pm-log__metaItem">{t('log.size', { size: formatBytes(totalBytes) })}</span>
          ) : null}
          {typeof byteLimit === 'number' ? (
            <span className="pm-log__metaItem">{t('log.limit', { size: formatBytes(byteLimit) })}</span>
          ) : null}
          <span className="pm-log__metaItem">
            {t('log.lineCount', { count: formatCount(displayLines.length) })}
          </span>
          {rows.length !== displayLines.length ? (
            <span className="pm-log__metaItem">
              {t('log.shownCount', {
                shown: formatCount(rows.length),
                total: formatCount(displayLines.length),
              })}
            </span>
          ) : null}
          {title ? (
            <span className="pm-badge" data-tone="warning" title={t('log.truncatedHint')}>
              {title}
            </span>
          ) : null}
        </div>
      ) : null}

      {copyNotice ? (
        <div className="pm-log__copyNotice" data-kind={copyNotice.kind} role="status">
          <span className="pm-log__copyNoticeText">
            {copyNotice.kind === 'copied'
              ? t('log.copied', { count: copyNotice.count })
              : t('log.copyFailed', { message: copyNotice.message })}
          </span>
          <button
            type="button"
            className="pm-log__iconButton"
            aria-label={t('log.copyClear')}
            title={t('log.copyClear')}
            onClick={() => setCopyNotice(null)}
          >
            <X size={14} strokeWidth={1.75} aria-hidden="true" />
          </button>
        </div>
      ) : null}

      {displayLines.length === 0 ? (
        <div className="pm-log__empty">
          <Terminal
            size={22}
            strokeWidth={1.5}
            aria-hidden="true"
            className="pm-log__emptyIcon"
          />
          <p className="pm-log__emptyTitle">{t('log.empty')}</p>
          <p className="pm-log__emptyBody">{t('log.emptyHint')}</p>
        </div>
      ) : rows.length === 0 ? (
        <div className="pm-log__empty">
          <p className="pm-log__emptyTitle">{t('log.noFilterResults')}</p>
          <p className="pm-log__emptyBody">{t('log.noFilterResultsHint')}</p>
          <button
            type="button"
            className="pm-button pm-button--secondary pm-button--sm"
            onClick={resetFilters}
          >
            {t('log.resetFilters')}
          </button>
        </div>
      ) : (
        <div
          ref={viewportRef}
          className="pm-log__viewport"
          role="log"
          aria-label={t('log.ariaLabel')}
          tabIndex={0}
          style={{ height: viewportStyleHeight }}
          onScroll={handleScroll}
        >
          <div className="pm-log__surface" style={{ height: totalHeight }}>
            {visibleIndices.map((rowIndex) => {
              const line = rows[rowIndex]
              if (!line) return null
              const isCurrent = rowIndex === currentRowIndex
              return (
                <div
                  key={`${rowIndex}:${line.seq}`}
                  className="pm-log__row"
                  data-log-line
                  data-stream={line.stream}
                  data-current={isCurrent ? 'true' : undefined}
                  style={{ top: rowIndex * rh, height: rh }}
                >
                  {line.timestamp ? (
                    <time
                      className="pm-log__time pm-tabular"
                      dateTime={line.timestamp}
                      title={isoTitle(line.timestamp)}
                    >
                      {formatClockTimeMs(line.timestamp)}
                    </time>
                  ) : (
                    <span className="pm-log__time pm-log__time--missing" aria-hidden="true" />
                  )}
                  <span className="pm-log__glyph" data-stream={line.stream} aria-hidden="true">
                    {streamGlyph(line.stream)}
                  </span>
                  <span className="pm-log__text">{renderRowText(rowIndex, line.text)}</span>
                  {line.lineTruncated ? (
                    <span
                      className="pm-log__truncated"
                      data-line-truncated="true"
                      title={t('log.lineTruncatedHint')}
                    >
                      {t('log.lineTruncatedMark')}
                    </span>
                  ) : null}
                </div>
              )
            })}
          </div>
        </div>
      )}
    </div>
  )
}
