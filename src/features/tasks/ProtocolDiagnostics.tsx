/**
 * 协议诊断展示区（doc/03 §21、doc/04 §15.3）：
 * - 展示真实收集的协议警告（未知事件、字段越界、非法 JSON 等），
 *   按运行 / 尝试聚合；
 * - 每条警告可展开原始诊断载荷（后端诊断通道不含脚本输入等敏感内容）；
 * - 数据为空时给出诚实的空态说明，不显示示例数据。
 */
import { useState } from 'react'

import { formatDateTime, isoTitle, t } from '@/i18n'

import {
  groupProtocolWarnings,
  normalizeProtocolWarnings,
  type NormalizedProtocolWarning,
} from '@/shared/ui/protocolModel'
import { StatusBadge } from '@/shared/ui/ui'

function payloadText(payload: unknown): string {
  if (payload === null || payload === undefined) return t('common.dash')
  if (typeof payload === 'string') return payload
  try {
    return JSON.stringify(payload, null, 2)
  } catch {
    return String(payload)
  }
}

function WarningRow({
  warning,
  expanded,
  onToggle,
}: {
  warning: NormalizedProtocolWarning
  expanded: boolean
  onToggle: () => void
}) {
  return (
    <div className="pm-stack pm-stack--tight">
      <div className="pm-row pm-row--wrap">
        {warning.code ? <StatusBadge label={warning.code} tone="warning" /> : null}
        {warning.seq !== null ? (
          <span className="pm-meta pm-tabular">#{warning.seq}</span>
        ) : null}
        {warning.createdAt ? (
          <span className="pm-meta pm-tabular" title={isoTitle(warning.createdAt)}>
            {formatDateTime(warning.createdAt)}
          </span>
        ) : null}
      </div>
      <p className="pm-page__text">{warning.message}</p>
      <div className="pm-page__actions">
        <button
          type="button"
          className="pm-link-button"
          onClick={onToggle}
          aria-expanded={expanded}
        >
          {expanded ? t('protocol.collapseRaw') : t('protocol.expandRaw')}
        </button>
      </div>
      {expanded ? (
        <pre className="pm-code pm-code--block">{payloadText(warning.raw)}</pre>
      ) : null}
    </div>
  )
}

/**
 * 协议诊断列表。`warnings` 是后端原样返回的 `unknown[]`
 * （`getExecutionDetail.protocolWarnings` 等字段）。
 */
export function ProtocolDiagnostics({ warnings }: { warnings: readonly unknown[] | null | undefined }) {
  const normalized = normalizeProtocolWarnings(warnings)
  const groups = groupProtocolWarnings(normalized)
  const [expanded, setExpanded] = useState<Record<string, boolean>>({})

  const toggle = (key: string) => {
    setExpanded((previous) => ({ ...previous, [key]: !previous[key] }))
  }

  if (normalized.length === 0) {
    return (
      <section className="pm-stack pm-stack--tight" aria-label={t('protocol.title')}>
        <h3 className="pm-card__title">{t('protocol.title')}</h3>
        <p className="pm-page__stateText">{t('protocol.emptyNotWired')}</p>
      </section>
    )
  }

  return (
    <section className="pm-stack pm-stack--tight" aria-label={t('protocol.title')}>
      <div className="pm-section__head">
        <h3 className="pm-card__title">{t('protocol.title')}</h3>
        <span className="pm-meta pm-tabular">{t('protocol.count', { count: normalized.length })}</span>
      </div>
      <p className="pm-page__stateText">{t('protocol.rawNote')}</p>
      <ul className="pm-list">
        {groups.map((group) => {
          const label =
            group.runId === null
              ? t('protocol.groupUnknown')
              : group.attemptNo !== null
                ? t('protocol.groupRunAttempt', { runId: group.runId, attempt: group.attemptNo })
                : t('protocol.groupRun', { runId: group.runId })
          return (
            <li
              key={group.key}
              className="pm-list__row pm-stack pm-stack--tight"
              aria-label={label}
            >
              <span className="pm-card__subtitle">{label}</span>
              {group.warnings.map((warning) => (
                <WarningRow
                  key={warning.key}
                  warning={warning}
                  expanded={expanded[warning.key] === true}
                  onToggle={() => toggle(warning.key)}
                />
              ))}
            </li>
          )
        })}
      </ul>
    </section>
  )
}
