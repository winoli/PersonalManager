/**
 * 单个执行的详情展开区：尝试记录、产物与结构化事件。
 * 数据来自 `getExecutionDetail`；声明式 ui.blocks 与协议警告尚未持久化/接入，
 * 这里只展示后端实际返回的字段，不填充示例数据。
 */
import type { AttemptDto, ExecutionDetail } from '@/api/client'
import { formatDateTime, isoTitle, t } from '@/i18n'

import { attemptLabel, attemptTone, failureLabel } from '@/shared/ui/labels'
import { ProtocolDiagnostics } from './ProtocolDiagnostics'
import { StructuredEvents } from '@/shared/ui/StructuredEvents'
import { formatSpan } from '@/shared/ui/time'
import { ActionButton, KeyValueList, Mono, StatusBadge, type KeyValueItem } from '@/shared/ui/ui'

function attemptItems(attempt: AttemptDto): KeyValueItem[] {
  const items: KeyValueItem[] = [
    {
      label: t('task.runId'),
      value: <Mono>{attempt.runId || attempt.attemptId}</Mono>,
    },
  ]
  if (attempt.startedAt) {
    items.push({
      label: t('task.startedAt'),
      value: (
        <span className="pm-tabular" title={isoTitle(attempt.startedAt)}>
          {formatDateTime(attempt.startedAt)}
        </span>
      ),
    })
  }
  if (attempt.finishedAt) {
    items.push({
      label: t('task.endedAt'),
      value: (
        <span className="pm-tabular" title={isoTitle(attempt.finishedAt)}>
          {formatDateTime(attempt.finishedAt)}
        </span>
      ),
    })
  }
  const span = formatSpan(attempt.startedAt, attempt.finishedAt)
  if (span) {
    items.push({ label: t('task.elapsedLabel'), value: <span className="pm-tabular">{span}</span> })
  }
  if (attempt.exitCode !== null) {
    items.push({ label: t('task.exitCode'), value: <span className="pm-tabular">{attempt.exitCode}</span> })
  }
  if (attempt.failureReason) {
    items.push({ label: t('task.failureReason'), value: failureLabel(attempt.failureReason) })
  }
  if (attempt.summary) {
    items.push({ label: t('task.resultSummary'), value: attempt.summary })
  }
  return items
}

export function ExecutionDetailView({
  detail,
  onSelectLog,
}: {
  detail: ExecutionDetail
  /** 选择某个运行的日志；未提供时不显示“查看日志”按钮。 */
  onSelectLog?: (runId: string) => void
}) {
  return (
    <div className="pm-stack">
      <div className="pm-stack pm-stack--tight">
        <h3 className="pm-card__title">{t('task.attemptsTitle')}</h3>
        {detail.attempts.length === 0 ? (
          <p className="pm-page__stateText">{t('task.attemptsEmpty')}</p>
        ) : (
          detail.attempts.map((attempt) => {
            const runId = attempt.runId
            return (
              <article
                key={attempt.attemptId}
                className="pm-card pm-card--nested"
                aria-label={t('task.attempt', { attempt: attempt.attemptNo })}
              >
                <div className="pm-row pm-row--wrap">
                  <span className="pm-card__subtitle">{t('task.attempt', { attempt: attempt.attemptNo })}</span>
                  <StatusBadge label={attemptLabel(attempt.state)} tone={attemptTone(attempt.state)} />
                  {attempt.resultsTruncated ? (
                    <StatusBadge label={t('task.artifactTruncated')} tone="warning" />
                  ) : null}
                </div>
                <KeyValueList items={attemptItems(attempt)} />
                <p className="pm-page__stateText">
                  {attempt.logAvailable ? t('task.logAvailable') : t('task.logCleared')}
                </p>
                {attempt.logAvailable && runId && onSelectLog ? (
                  <div className="pm-page__actions">
                    <ActionButton size="sm" onClick={() => onSelectLog(runId)}>
                      {t('history.viewLog')}
                    </ActionButton>
                  </div>
                ) : null}
              </article>
            )
          })
        )}
      </div>

      <div className="pm-stack pm-stack--tight">
        <h3 className="pm-card__title">{t('task.artifactsTitle')}</h3>
        {detail.artifacts.length === 0 ? (
          <p className="pm-page__stateText">{t('task.artifactsEmpty')}</p>
        ) : (
          <ul className="pm-list">
            {detail.artifacts.map((artifact) => (
              <li key={artifact.id} className="pm-list__row pm-stack pm-stack--tight">
                <div className="pm-row pm-row--wrap">
                  <span className="pm-card__subtitle">
                    {artifact.label || artifact.kind}
                  </span>
                  <StatusBadge label={artifact.kind} tone="neutral" />
                  {!artifact.available ? (
                    <StatusBadge label={t('task.artifactUnavailable')} tone="warning" />
                  ) : null}
                  {artifact.truncated ? (
                    <StatusBadge label={t('task.artifactTruncated')} tone="warning" />
                  ) : null}
                </div>
                {artifact.description ? (
                  <p className="pm-page__text">{artifact.description}</p>
                ) : null}
                <Mono>{artifact.path}</Mono>
                <span className="pm-meta pm-tabular" title={isoTitle(artifact.createdAt)}>
                  {formatDateTime(artifact.createdAt)}
                </span>
              </li>
            ))}
          </ul>
        )}
      </div>

      <StructuredEvents events={detail.structuredEvents} />
      <ProtocolDiagnostics warnings={detail.protocolWarnings} />
    </div>
  )
}
