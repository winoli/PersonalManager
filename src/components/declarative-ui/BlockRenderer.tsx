import {
  createElement,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
} from 'react'

import type { PluginActionRunView, PluginPackageDetail } from '@/api/client'
import {
  defaultDraft,
  parseInputSpecs,
  validateDraft,
  type InputDraft,
} from '@/components/pages/inputModel'
import { InputForm } from '@/components/pages/InputForm'
import type { PagesPort } from '@/components/pages/port'
import { ActionButton, InlineNotice, KeyValueList, Mono } from '@/components/pages/ui'
import { pluginViewPath } from '@/components/shell/router'
import {
  notWired,
  startPluginAction,
  waitForPluginAction,
} from '@/features/plugins/actionRunner'
import { t } from '@/i18n'

import {
  normalizeUiBlockDocuments,
  type SafeUiBlock,
  type UiBlockDocument,
} from './model'

export interface ResolvedPluginMedia {
  url: string
  mimeType: string
  sizeBytes: number
}

export interface DeclarativeBlockRendererProps {
  blocks?: unknown[]
  documents?: readonly UiBlockDocument[]
  port?: PagesPort
  detail?: PluginPackageDetail
  permissions?: readonly string[]
  actionIds?: readonly string[]
  enabledViewIds?: readonly string[]
  slot?: string
  targetRegistrationId?: string | null
  navigate?: (path: string) => void
  onOpenView?: (viewId: string) => void
  onActionComplete?: (run: PluginActionRunView) => void
  onRunTask?: (targetId: string, inputs: Record<string, unknown>) => Promise<void>
  onOpenUrl?: (url: string) => Promise<void>
  resolveMedia?: (path: string) => Promise<ResolvedPluginMedia>
}

function asRecord(value: unknown): Record<string, unknown> {
  return (typeof value === 'object' && value !== null ? value : {}) as Record<string, unknown>
}

function text(value: unknown): string {
  return typeof value === 'string' ? value : String(value ?? '')
}

function scalar(value: unknown): string {
  if (value === null || value === undefined) return t('common.dash')
  if (typeof value === 'boolean') return value ? t('common.yes') : t('common.no')
  return String(value)
}

function safeHttpUrl(value: unknown): string | null {
  if (typeof value !== 'string' || value.length > 2048) return null
  try {
    const parsed = new URL(value)
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return null
    // React/DOM 会规范化绝对 URL；去掉仅由序列化补出的根路径斜杠，
    // 保持插件声明的外链文本可预测，同时仍由 URL 解析器拦截危险协议。
    return parsed.pathname === '/' && !parsed.search && !parsed.hash && !/[/?#]$/.test(value)
      ? `${parsed.protocol}//${parsed.host}`
      : parsed.href
  } catch {
    return null
  }
}

function markdownInline(content: string): ReactNode[] {
  const parts = content.split(/(\*\*[^*]+\*\*|`[^`]+`|\[[^\]]+\]\([^)]+\))/g)
  return parts.filter(Boolean).map((part, index) => {
    if (part.startsWith('**') && part.endsWith('**')) return <strong key={index}>{part.slice(2, -2)}</strong>
    if (part.startsWith('`') && part.endsWith('`')) return <code className="pm-code" key={index}>{part.slice(1, -1)}</code>
    const link = /^\[([^\]]+)\]\(([^)]+)\)$/.exec(part)
    if (link) {
      const href = safeHttpUrl(link[2])
      if (href) {
        return (
          <a key={index} href={href} target="_blank" rel="noopener noreferrer">
            {link[1]}
          </a>
        )
      }
      return <span key={index}>{link[1]}</span>
    }
    return <span key={index}>{part}</span>
  })
}

function SafeMarkdown({ content }: { content: string }) {
  const lines = content.replace(/\r\n?/g, '\n').split('\n')
  const nodes: ReactNode[] = []
  let index = 0
  while (index < lines.length) {
    const line = lines[index]
    if (line.trim().startsWith('```')) {
      const code: string[] = []
      index += 1
      while (index < lines.length && !lines[index].trim().startsWith('```')) {
        code.push(lines[index])
        index += 1
      }
      if (index < lines.length) index += 1
      nodes.push(<pre className="pm-code pm-code--block" key={nodes.length}>{code.join('\n')}</pre>)
      continue
    }
    const heading = /^(#{1,3})\s+(.+)$/.exec(line)
    if (heading) {
      nodes.push(
        createElement(
          `h${heading[1].length + 2}`,
          { key: nodes.length, className: 'pm-declarative__markdownHeading' },
          markdownInline(heading[2]),
        ),
      )
      index += 1
      continue
    }
    if (/^[-*]\s+/.test(line)) {
      const items: string[] = []
      while (index < lines.length && /^[-*]\s+/.test(lines[index])) {
        items.push(lines[index].replace(/^[-*]\s+/, ''))
        index += 1
      }
      nodes.push(
        <ul className="pm-declarative__markdownList" key={nodes.length}>
          {items.map((item, itemIndex) => <li key={itemIndex}>{markdownInline(item)}</li>)}
        </ul>,
      )
      continue
    }
    if (/^\d+\.\s+/.test(line)) {
      const items: string[] = []
      while (index < lines.length && /^\d+\.\s+/.test(lines[index])) {
        items.push(lines[index].replace(/^\d+\.\s+/, ''))
        index += 1
      }
      nodes.push(
        <ol className="pm-declarative__markdownList" key={nodes.length}>
          {items.map((item, itemIndex) => <li key={itemIndex}>{markdownInline(item)}</li>)}
        </ol>,
      )
      continue
    }
    if (line.trim()) nodes.push(<p className="pm-page__text" key={nodes.length}>{markdownInline(line)}</p>)
    index += 1
  }
  return <div className="pm-declarative__markdown">{nodes}</div>
}

function TableBlock({ block }: { block: SafeUiBlock }) {
  const columns = (block.columns as Record<string, unknown>[]).map((column) => ({
    key: text(column.key),
    label: text(column.label),
    align: text(column.align || 'left'),
  }))
  const rows = block.rows as Record<string, unknown>[]
  const [query, setQuery] = useState('')
  const [sort, setSort] = useState<{ key: string; direction: 1 | -1 } | null>(null)
  const visible = useMemo(() => {
    const needle = query.toLocaleLowerCase()
    const filtered = needle
      ? rows.filter((row) => columns.some((column) => scalar(row[column.key]).toLocaleLowerCase().includes(needle)))
      : [...rows]
    if (sort) {
      filtered.sort((a, b) => scalar(a[sort.key]).localeCompare(scalar(b[sort.key]), 'zh-CN', { numeric: true }) * sort.direction)
    }
    return filtered
  }, [columns, query, rows, sort])
  return (
    <div className="pm-declarative__table">
      {block.searchable === true ? (
        <input
          className="pm-input"
          type="search"
          aria-label={t('declarative.tableSearch')}
          value={query}
          onChange={(event) => setQuery(event.target.value)}
        />
      ) : null}
      <div className="pm-declarative__tableWrap">
        <table>
          <thead>
            <tr>
              {columns.map((column) => (
                <th key={column.key} style={{ textAlign: column.align as CSSProperties['textAlign'] }}>
                  <button
                    type="button"
                    className="pm-link-button"
                    onClick={() => setSort((current) => ({
                      key: column.key,
                      direction: current?.key === column.key && current.direction === 1 ? -1 : 1,
                    }))}
                  >
                    {column.label}{sort?.key === column.key ? (sort.direction === 1 ? ' ↑' : ' ↓') : ''}
                  </button>
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {visible.map((row, index) => (
              <tr key={index}>
                {columns.map((column) => (
                  <td key={column.key} className="pm-tabular" style={{ textAlign: column.align as CSSProperties['textAlign'] }}>
                    {scalar(row[column.key])}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {visible.length === 0 ? <p className="pm-page__stateText">{t('declarative.tableEmpty')}</p> : null}
    </div>
  )
}

const CHART_COLORS = [
  'var(--accent-primary)',
  'var(--status-success)',
  'var(--status-warning)',
  'var(--status-info)',
  'var(--status-error)',
  'var(--status-running)',
  'var(--status-ready)',
  'var(--status-waiting)',
]

function ChartBlock({ block }: { block: SafeUiBlock }) {
  const labels = block.labels as string[]
  const series = block.series as { name: string; values: number[] }[]
  const chartType = text(block.chartType)
  const title = text(block.title || t('declarative.chart'))
  const allValues = series.flatMap((entry) => entry.values)
  const max = Math.max(1, ...allValues.map((value) => Math.abs(value)))
  let visualization: ReactNode
  if (chartType === 'pie') {
    const values = series[0]?.values ?? []
    const total = values.reduce((sum, value) => sum + value, 0) || 1
    let cursor = 0
    const stops = values.map((value, index) => {
      const start = cursor
      cursor += (value / total) * 100
      return `${CHART_COLORS[index % CHART_COLORS.length]} ${start}% ${cursor}%`
    })
    visualization = <div className="pm-declarative__pie" style={{ background: `conic-gradient(${stops.join(',')})` }} />
  } else {
    visualization = (
      <svg className="pm-declarative__chartSvg" viewBox="0 0 640 240" aria-hidden="true">
        {chartType === 'bar'
          ? series.flatMap((entry, seriesIndex) =>
              entry.values.map((value, index) => {
                const groupWidth = 560 / labels.length
                const width = Math.max(4, (groupWidth - 16) / series.length - 4)
                const height = (Math.abs(value) / max) * 170
                const x = 50 + index * groupWidth + seriesIndex * (width + 4)
                return (
                  <rect
                    key={`${seriesIndex}-${index}`}
                    x={x}
                    y={195 - height}
                    width={width}
                    height={height}
                    fill={CHART_COLORS[seriesIndex % CHART_COLORS.length]}
                    rx={2}
                  />
                )
              }),
            )
          : series.map((entry, seriesIndex) => {
              const points = entry.values.map((value, index) => {
                const x = 50 + (index * 560) / Math.max(1, labels.length - 1)
                const y = 195 - (Math.abs(value) / max) * 170
                return `${x},${y}`
              }).join(' ')
              return (
                <polyline
                  key={seriesIndex}
                  points={points}
                  fill="none"
                  stroke={CHART_COLORS[seriesIndex % CHART_COLORS.length]}
                  strokeWidth={3}
                />
              )
            })}
        {labels.map((label, index) => (
          <text key={`${label}-${index}`} x={50 + (index * 560) / Math.max(1, labels.length - 1)} y={225} fill="var(--text-secondary)" fontSize="var(--font-caption-size)" textAnchor="middle">
            {label}
          </text>
        ))}
      </svg>
    )
  }
  return (
    <figure className="pm-declarative__chart" role="img" aria-label={t('declarative.chartLabel', { title })}>
      {block.title ? <figcaption className="pm-card__title">{title}</figcaption> : null}
      {visualization}
      <ul className="pm-declarative__legend" aria-label={t('declarative.chartLegend')}>
        {series.map((entry, index) => (
          <li key={entry.name}>
            <span className="pm-declarative__legendMark" style={{ background: CHART_COLORS[index % CHART_COLORS.length] }} />
            {entry.name}
          </li>
        ))}
      </ul>
    </figure>
  )
}

function MediaItem({
  item,
  allowed,
  resolveMedia,
}: {
  item: Record<string, unknown>
  allowed: boolean
  resolveMedia?: (path: string) => Promise<ResolvedPluginMedia>
}) {
  const [resolved, setResolved] = useState<ResolvedPluginMedia | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const path = text(item.path)
  useEffect(() => {
    let alive = true
    setResolved(null)
    setFailure(null)
    if (!allowed || !resolveMedia) return undefined
    resolveMedia(path).then(
      (media) => {
        if (!alive) return
        setResolved(media)
        setFailure(null)
      },
      (cause) => {
        // 后端错误原样展示真实原因（forbidden / not_found / invalid_argument 等），不伪造。
        if (alive) setFailure(cause instanceof Error ? cause.message : String(cause))
      },
    )
    return () => { alive = false }
  }, [allowed, path, resolveMedia])
  const label = text(item.label || t('declarative.media'))
  return (
    <figure className="pm-declarative__mediaItem">
      {resolved ? (
        item.mediaType === 'video' ? (
          <video src={resolved.url} controls preload="metadata" aria-label={label} />
        ) : (
          <img src={resolved.url} alt={label} loading="lazy" />
        )
      ) : (
        <div className="pm-declarative__mediaPlaceholder" role="status">
          {!resolveMedia
            ? t('declarative.mediaNotWired')
            : !allowed
              ? t('declarative.mediaPermission')
              : failure
                ? `${t('declarative.mediaFailed')} ${failure}`
                : t('common.loading')}
        </div>
      )}
      <figcaption>
        <span>{label}</span>
        {item.caption ? <span className="pm-meta">{text(item.caption)}</span> : null}
      </figcaption>
    </figure>
  )
}

function DeclarativeForm({
  block,
  disabled,
  pending,
  onSubmit,
}: {
  block: SafeUiBlock
  disabled: boolean
  pending: boolean
  onSubmit: (values: Record<string, unknown>) => void
}) {
  const specs = useMemo(() => parseInputSpecs(block.fields), [block.fields])
  const [draft, setDraft] = useState<InputDraft>(() => defaultDraft(specs))
  const validation = validateDraft(specs, draft)
  const id = useId()
  return (
    <div className="pm-stack">
      <InputForm
        specs={specs}
        draft={draft}
        errors={validation.errors}
        disabled={disabled || pending}
        canRefill={false}
        onRefill={() => {}}
        onChange={(key, value) => setDraft((current) => ({ ...current, [key]: value }))}
        idPrefix={id}
        label={text(block.formId)}
        lead={null}
      />
      <div className="pm-page__actions">
        <ActionButton
          variant="primary"
          disabled={!validation.valid || disabled}
          pending={pending}
          pendingLabel={t('declarative.actionPending')}
          reason={!validation.valid ? t('task.inputs.invalid') : disabled ? t('declarative.actionForbidden') : ''}
          onClick={() => {
            if (validation.payload) onSubmit(validation.payload)
          }}
        >
          {text(block.submitLabel || t('declarative.submit'))}
        </ActionButton>
      </div>
    </div>
  )
}

export function DeclarativeBlockRenderer(props: DeclarativeBlockRendererProps) {
  const documents = useMemo(
    () => props.documents ?? normalizeUiBlockDocuments({ sectionId: 'default', mode: 'replace', blocks: props.blocks ?? [] }),
    [props.blocks, props.documents],
  )
  const permissions = props.permissions ?? props.detail?.permissions ?? []
  const actionIds = props.actionIds ?? props.detail?.actionIds ?? []
  // doc/03 §28.4：声明式 media 块只携带本机 path，可用时经
  // resolve_plugin_media 换取带滑动 TTL 的 pm-media URL；调用方显式传入的
  // resolveMedia 优先（iframe 桥 / 测试注入），端口缺命令则保持诚实空态。
  const resolveMedia = useMemo(() => {
    if (props.resolveMedia) return props.resolveMedia
    const command = props.port?.resolvePluginMedia
    const registrationId = props.detail?.registrationId
    if (!command || !registrationId) return undefined
    return (path: string) => command(registrationId, path)
  }, [props.resolveMedia, props.port, props.detail])
  const enabledViewIds = props.enabledViewIds ?? props.detail?.contributions.sidebarPages
    .filter((view) => props.detail?.enabledSlots.sidebarPages[view.id] !== false)
    .map((view) => view.id) ?? []
  const [pending, setPending] = useState<string | null>(null)
  const [notice, setNotice] = useState<{ tone: 'info' | 'error' | 'success'; message: string } | null>(null)
  const aliveRef = useRef(true)
  const runsRef = useRef(new Set<string>())
  useEffect(() => {
    aliveRef.current = true
    return () => {
      aliveRef.current = false
      for (const runId of runsRef.current) void props.port?.cancelPluginAction?.(runId).catch(() => {})
      runsRef.current.clear()
    }
  }, [props.port])

  const invoke = async (actionId: string, payload: Record<string, unknown>) => {
    if (!props.port || !props.detail) {
      setNotice({ tone: 'error', message: notWired('pm.action.start').message })
      return
    }
    if (!permissions.includes('actions') || !actionIds.includes(actionId)) {
      setNotice({ tone: 'error', message: t('declarative.actionForbidden') })
      return
    }
    setPending(actionId)
    setNotice(null)
    try {
      const started = await startPluginAction(
        props.port,
        props.detail,
        actionId,
        props.slot ?? 'declarative',
        payload,
        props.targetRegistrationId ?? null,
      )
      runsRef.current.add(started.id)
      const completed = await waitForPluginAction(
        props.port,
        props.detail.registrationId,
        started,
        () => !aliveRef.current,
      )
      runsRef.current.delete(started.id)
      if (!aliveRef.current) return
      props.onActionComplete?.(completed)
      setNotice({
        tone: completed.state === 'succeeded' ? 'success' : 'error',
        message: t(`plugin.actionState.${completed.state}`),
      })
    } catch (cause) {
      if (!aliveRef.current) return
      setNotice({ tone: 'error', message: cause instanceof Error ? cause.message : String(cause) })
    } finally {
      if (aliveRef.current) setPending(null)
    }
  }

  const runAction = async (action: Record<string, unknown>) => {
    const kind = text(action.kind)
    if (kind === 'invoke_action') {
      await invoke(text(action.actionId), asRecord(action.payload ?? {}))
      return
    }
    if (kind === 'copy_text') {
      try {
        if (!navigator.clipboard?.writeText) throw new Error(t('common.copyUnsupported'))
        await navigator.clipboard.writeText(text(action.text).slice(0, 16 * 1024))
        setNotice({ tone: 'success', message: t('common.copied') })
      } catch (cause) {
        setNotice({ tone: 'error', message: cause instanceof Error ? cause.message : String(cause) })
      }
      return
    }
    if (kind === 'open_view') {
      const viewId = text(action.viewId)
      if (!enabledViewIds.includes(viewId)) {
        setNotice({ tone: 'error', message: t('declarative.viewForbidden') })
        return
      }
      if (props.onOpenView) props.onOpenView(viewId)
      else if (props.detail && props.navigate) props.navigate(pluginViewPath(props.detail.registrationId, viewId))
      else setNotice({ tone: 'error', message: notWired('open_view').message })
      return
    }
    if (kind === 'run_task') {
      if (!permissions.includes('capabilities')) {
        setNotice({ tone: 'error', message: t('declarative.capabilityForbidden') })
        return
      }
      try {
        if (!props.onRunTask) throw notWired('声明式 run_task（目标 ACL 与插件主体审计）')
        await props.onRunTask(text(action.targetId), asRecord(action.inputs ?? {}))
      } catch (cause) {
        setNotice({ tone: 'error', message: cause instanceof Error ? cause.message : String(cause) })
      }
      return
    }
    if (kind === 'open_url') {
      if (!permissions.includes('host.open')) {
        setNotice({ tone: 'error', message: t('declarative.hostForbidden') })
        return
      }
      const url = safeHttpUrl(action.url)
      if (!url) {
        setNotice({ tone: 'error', message: t('declarative.urlInvalid') })
        return
      }
      try {
        if (!props.onOpenUrl) throw notWired('host.openExternalUrl')
        await props.onOpenUrl(url)
      } catch (cause) {
        setNotice({ tone: 'error', message: cause instanceof Error ? cause.message : String(cause) })
      }
    }
  }

  const renderBlock = (block: SafeUiBlock, index: number): ReactNode => {
    if (block.invalid) {
      return (
        <div className="pm-notice" data-tone="warning" role="status">
          <strong>
            {t('declarative.invalidBlock', { position: (block.position ?? index) + 1 })}
            {' · '}{block.code ?? 'InvalidUiBlocks'}
          </strong>
          {block.detail ? <span className="pm-meta">{block.detail}</span> : null}
        </div>
      )
    }
    switch (block.kind) {
      case 'heading':
        return createElement(`h${Number(block.level)}`, { className: 'pm-declarative__heading' }, text(block.text))
      case 'text':
        return <p className="pm-declarative__text" data-tone={text(block.tone || 'default')}>{text(block.text)}</p>
      case 'markdown':
        return <SafeMarkdown content={text(block.content)} />
      case 'alert':
        return (
          <InlineNotice tone={text(block.level) as 'info' | 'warning' | 'error' | 'success'}>
            {block.title ? <strong>{text(block.title)}</strong> : null}
            <span>{text(block.message)}</span>
          </InlineNotice>
        )
      case 'kv':
        return (
          <div className="pm-stack pm-stack--tight">
            {block.title ? <h3 className="pm-card__title">{text(block.title)}</h3> : null}
            <KeyValueList items={(block.items as Record<string, unknown>[]).map((item) => ({ label: text(item.label), value: scalar(item.value) }))} />
          </div>
        )
      case 'stats':
        return (
          <dl className="pm-summary-grid">
            {(block.items as Record<string, unknown>[]).map((item, itemIndex) => (
              <div className="pm-summary" data-tone={text(item.tone || 'default')} key={itemIndex}>
                <dt className="pm-summary__label">{text(item.label)}</dt>
                <dd className="pm-summary__value pm-tabular">
                  {scalar(item.value)}{item.unit ? <small className="pm-declarative__unit">{text(item.unit)}</small> : null}
                </dd>
              </div>
            ))}
          </dl>
        )
      case 'table':
        return <TableBlock block={block} />
      case 'chart':
        return <ChartBlock block={block} />
      case 'media-gallery':
        return (
          <div className="pm-declarative__mediaGrid" data-columns={Number(block.columns ?? 3)}>
            {(block.items as Record<string, unknown>[]).map((item, itemIndex) => (
              <MediaItem
                key={`${text(item.path)}-${itemIndex}`}
                item={item}
                allowed={permissions.includes('media.read')}
                resolveMedia={resolveMedia}
              />
            ))}
          </div>
        )
      case 'form': {
        const onSubmit = asRecord(block.onSubmit)
        const canSubmit = onSubmit.kind === 'invoke_action'
          ? permissions.includes('actions') && actionIds.includes(text(onSubmit.targetId))
          : permissions.includes('capabilities')
        return (
          <DeclarativeForm
            block={block}
            disabled={!canSubmit}
            pending={pending !== null}
            onSubmit={(values) => {
              const payload = onSubmit.kind === 'invoke_action'
                ? { formId: text(block.formId), values }
                : values
              void runAction(onSubmit.kind === 'invoke_action'
                ? { kind: 'invoke_action', actionId: onSubmit.targetId, payload }
                : { kind: 'run_task', targetId: onSubmit.targetId, inputs: payload })
            }}
          />
        )
      }
      case 'actions':
        return (
          <div className="pm-page__actions">
            {(block.items as Record<string, unknown>[]).map((item, itemIndex) => {
              const action = asRecord(item.action)
              const kind = text(action.kind)
              const allowed = kind === 'invoke_action'
                ? permissions.includes('actions') && actionIds.includes(text(action.actionId))
                : kind === 'run_task'
                  ? permissions.includes('capabilities')
                  : kind === 'open_url'
                    ? permissions.includes('host.open') && safeHttpUrl(action.url) !== null
                    : kind === 'open_view'
                      ? enabledViewIds.includes(text(action.viewId))
                      : kind === 'copy_text'
              const reason = kind === 'open_view'
                ? t('declarative.viewForbidden')
                : kind === 'run_task'
                  ? t('declarative.capabilityForbidden')
                  : kind === 'open_url'
                    ? t('declarative.hostForbidden')
                    : t('declarative.actionForbidden')
              return (
                <span data-variant={text(item.variant || 'secondary')} key={itemIndex}>
                  <ActionButton
                    variant={item.variant === 'primary' || item.variant === 'danger' ? item.variant : 'secondary'}
                    disabled={!allowed}
                    reason={allowed ? '' : reason}
                    pending={pending === text(action.actionId)}
                    onClick={() => { void runAction(action) }}
                  >
                    {text(item.label)}
                  </ActionButton>
                </span>
              )
            })}
          </div>
        )
      default:
        return <Mono>{t('declarative.unknownBlock')}</Mono>
    }
  }

  return (
    <div className="pm-declarative">
      {notice ? <InlineNotice tone={notice.tone}>{notice.message}</InlineNotice> : null}
      {documents.map((document) => (
        <section className="pm-declarative__section" data-section-id={document.sectionId} key={document.sectionId}>
          {document.blocks.map((block, index) => (
            <div className="pm-declarative__block" data-ui-block={block.invalid ? 'invalid' : block.kind} key={`${document.sectionId}-${index}`}>
              {renderBlock(block, index)}
            </div>
          ))}
        </section>
      ))}
    </div>
  )
}
