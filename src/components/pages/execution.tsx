/**
 * 执行卡片共用的字段展示（概览页的当前运行与任务详情页的活动执行）。
 * 所有字段均直接来自 `ExecutionCard` 读模型，不推演状态。
 */
import type { ExecutionCard } from '@/api/client'
import { formatDateTime, isoTitle, t } from '@/i18n'

import { executionLabel, executionTone, failureLabel, triggerLabel } from './labels'
import { formatCountdown, formatElapsed } from './time'
import { KeyValueList, Mono, ProgressMeter, StatusBadge, type KeyValueItem } from './ui'

function principalText(card: ExecutionCard): string | null {
  const type = card.principalType ?? ''
  const id = card.principalId ?? ''
  if (!type && !id) return null
  if (type && id) return `${type} · ${id}`
  return type || id
}

export function ExecutionFacts({
  card,
  now,
  showExecutionIds = true,
}: {
  card: ExecutionCard
  now: number
  showExecutionIds?: boolean
}) {
  const elapsed = card.finishedAt ? null : formatElapsed(card.startedAt, now)
  const retryCountdown = formatCountdown(card.nextRetryAt, now)
  const items: KeyValueItem[] = []

  if (card.startedAt) {
    items.push({
      label: t('task.startedAt'),
      value: (
        <span title={isoTitle(card.startedAt)}>
          <span className="pm-tabular">{formatDateTime(card.startedAt)}</span>
          {elapsed ? (
            <span className="pm-meta"> · {t('time.elapsed', { duration: elapsed })}</span>
          ) : null}
        </span>
      ),
    })
  }
  if (card.finishedAt) {
    items.push({
      label: t('task.endedAt'),
      value: (
        <span className="pm-tabular" title={isoTitle(card.finishedAt)}>
          {formatDateTime(card.finishedAt)}
        </span>
      ),
    })
  }
  items.push({
    label: t('task.attemptLabel'),
    value: <span className="pm-tabular">{card.attempt}</span>,
  })
  items.push({
    label: t('task.trigger'),
    value: triggerLabel(card.triggerType),
  })
  const principal = principalText(card)
  if (principal) {
    items.push({ label: t('task.principal'), value: principal })
  }
  if (card.nextRetryAt) {
    items.push({
      label: t('task.nextRetry'),
      value: (
        <span title={isoTitle(card.nextRetryAt)}>
          <span className="pm-tabular">{formatDateTime(card.nextRetryAt)}</span>
          {retryCountdown ? (
            <span className="pm-meta"> · {t('time.retryIn', { duration: retryCountdown })}</span>
          ) : null}
        </span>
      ),
    })
  }
  const stageText = [card.stage?.phase, card.stage?.message].filter(Boolean).join(' · ')
  if (stageText) {
    items.push({ label: t('task.stage'), value: stageText })
  }
  if (card.exitCode !== null) {
    items.push({ label: t('task.exitCode'), value: <span className="pm-tabular">{card.exitCode}</span> })
  }
  if (card.failureReason) {
    items.push({ label: t('task.failureReason'), value: failureLabel(card.failureReason) })
  }
  if (card.inputsSummary) {
    items.push({ label: t('task.inputsSummary'), value: <Mono>{card.inputsSummary}</Mono> })
  }
  if (card.runId) {
    items.push({ label: t('task.runId'), value: <Mono>{card.runId}</Mono> })
  }
  if (showExecutionIds) {
    items.push({ label: t('task.receiptExecutionId'), value: <Mono>{card.executionId}</Mono> })
  }

  return (
    <div className="pm-stack pm-stack--tight">
      <div className="pm-row">
        <StatusBadge label={executionLabel(card.status)} tone={executionTone(card.status)} />
      </div>
      {card.progress ? (
        <div className="pm-stack pm-stack--tight">
          <ProgressMeter
            current={card.progress.current}
            total={card.progress.total}
            label={t('task.progress')}
          />
          {card.progress.message ? (
            <p className="pm-page__text">{card.progress.message}</p>
          ) : null}
        </div>
      ) : null}
      <KeyValueList items={items} />
    </div>
  )
}
