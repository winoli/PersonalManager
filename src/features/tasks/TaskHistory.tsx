/**
 * 任务详情页的历史分区（doc/04 §4.3、§6.1）：
 * - 请求历史：按请求列一行，游标分页；展开详情按需读取 `getRequestDetail`，
 *   展示执行 ID 与各次尝试的运行 ID、退出码、耗时、摘要与日志状态；
 *   未创建执行的请求不显示退出码、耗时或日志按钮。
 * - 执行历史：按执行列一行，游标分页；展开详情展示本次冻结的输入参数摘要等字段；
 *   有 `runId` 时可从行内直接查看日志。
 * - 日志按钮只传递真实 `runId` 给日志面板，不接收任意路径。
 */
import { useRef, useState } from 'react'

import type {
  ExecutionHistoryItem,
  RequestHistoryAttempt,
  RequestHistoryItem,
} from '@/api/client'
import { formatDateTime, isoTitle, t } from '@/i18n'

import { describeFailure } from '@/shared/ui/errors'
import { HistorySection } from '@/shared/ui/HistorySection'
import {
  attemptLabel,
  attemptTone,
  executionLabel,
  executionTone,
  failureLabel,
  requestReasonLabel,
  requestStatusLabel,
  requestStatusTone,
  triggerLabel,
} from '@/shared/ui/labels'
import type { PagesPort } from '@/shared/ui/port'
import { formatDurationMs } from '@/shared/ui/time'
import {
  ActionButton,
  InlineNotice,
  KeyValueList,
  LoadingState,
  Mono,
  StatusBadge,
  type KeyValueItem,
} from '@/shared/ui/ui'
import { useHistoryList } from '@/shared/ui/useHistoryList'

export interface TaskHistoryProps {
  port: PagesPort
  registrationId: string
  reloadToken: number
  onSelectLog: (runId: string) => void
}

function principalText(type: string, id: string): string {
  const trimmedType = type.trim()
  const trimmedId = id.trim()
  if (trimmedType && trimmedId) return `${trimmedType} · ${trimmedId}`
  return trimmedType || trimmedId || t('common.dash')
}

function loggableRunId(attempts: readonly RequestHistoryAttempt[]): string | null {
  for (let index = attempts.length - 1; index >= 0; index -= 1) {
    const attempt = attempts[index]
    if (attempt && attempt.runId && attempt.logAvailable) return attempt.runId
  }
  return null
}

function attemptItems(attempt: RequestHistoryAttempt): KeyValueItem[] {
  const items: KeyValueItem[] = [
    { label: t('task.runId'), value: <Mono>{attempt.runId}</Mono> },
  ]
  if (attempt.exitCode !== null) {
    items.push({
      label: t('task.exitCode'),
      value: <span className="pm-tabular">{attempt.exitCode}</span>,
    })
  }
  if (attempt.durationMs !== null) {
    items.push({
      label: t('task.elapsedLabel'),
      value: <span className="pm-tabular">{formatDurationMs(attempt.durationMs)}</span>,
    })
  }
  if (attempt.summary) {
    items.push({ label: t('task.resultSummary'), value: attempt.summary })
  }
  if (attempt.failureReason) {
    items.push({ label: t('task.failureReason'), value: failureLabel(attempt.failureReason) })
  }
  return items
}

function RequestAttemptCard({
  attempt,
  onSelectLog,
}: {
  attempt: RequestHistoryAttempt
  onSelectLog: (runId: string) => void
}) {
  const label = t('task.attempt', { attempt: attempt.attemptNo })
  return (
    <article className="pm-card pm-card--nested" aria-label={label}>
      <div className="pm-row pm-row--wrap">
        <span className="pm-card__subtitle">{label}</span>
        <StatusBadge label={attemptLabel(attempt.state)} tone={attemptTone(attempt.state)} />
        {attempt.resultsTruncated ? (
          <StatusBadge label={t('task.resultsTruncated')} tone="warning" />
        ) : null}
      </div>
      <KeyValueList items={attemptItems(attempt)} />
      <div className="pm-row pm-row--wrap">
        <span className="pm-page__stateText">
          {attempt.logAvailable ? t('task.logAvailable') : t('task.logCleared')}
        </span>
        {attempt.runId && attempt.logAvailable ? (
          <ActionButton size="sm" onClick={() => onSelectLog(attempt.runId)}>
            {t('history.viewLog')}
          </ActionButton>
        ) : null}
      </div>
    </article>
  )
}

function RequestDetailBody({
  detail,
  onSelectLog,
}: {
  detail: RequestHistoryItem
  onSelectLog: (runId: string) => void
}) {
  const execution = detail.execution
  if (!execution) {
    return <p className="pm-page__stateText">{t('history.noExecution')}</p>
  }
  return (
    <div className="pm-stack pm-stack--tight">
      <div className="pm-row pm-row--wrap">
        <span className="pm-card__subtitle">{t('task.receiptExecutionId')}</span>
        <Mono>{execution.executionId}</Mono>
        <StatusBadge label={executionLabel(execution.state)} tone={executionTone(execution.state)} />
      </div>
      <h4 className="pm-card__subtitle">{t('history.attemptsTitle')}</h4>
      {execution.attempts.length === 0 ? (
        <p className="pm-page__stateText">{t('task.attemptsEmpty')}</p>
      ) : (
        execution.attempts.map((attempt) => (
          <RequestAttemptCard
            key={`${attempt.runId}-${attempt.attemptNo}`}
            attempt={attempt}
            onSelectLog={onSelectLog}
          />
        ))
      )}
    </div>
  )
}

type RequestDetailState =
  | { status: 'loading' }
  | { status: 'ready'; detail: RequestHistoryItem }
  | { status: 'error'; message: string }

export function TaskRequestHistory({
  port,
  registrationId,
  reloadToken,
  onSelectLog,
}: TaskHistoryProps) {
  const history = useHistoryList<RequestHistoryItem>({
    resetKey: registrationId,
    reloadToken,
    keyOf: (item) => item.requestId,
    loadPage: (beforeId) =>
      port.getTaskRequestHistory(registrationId, beforeId === null ? {} : { beforeId }),
  })

  const [details, setDetails] = useState<Record<string, RequestDetailState>>({})
  const detailSeqRef = useRef<Record<string, number>>({})

  const toggleDetail = (requestId: string) => {
    if (details[requestId]) {
      detailSeqRef.current[requestId] = (detailSeqRef.current[requestId] ?? 0) + 1
      setDetails((previous) => {
        const next = { ...previous }
        delete next[requestId]
        return next
      })
      return
    }
    const sequence = (detailSeqRef.current[requestId] ?? 0) + 1
    detailSeqRef.current[requestId] = sequence
    setDetails((previous) => ({ ...previous, [requestId]: { status: 'loading' } }))
    port.getRequestDetail(requestId).then(
      (detail) => {
        if (detailSeqRef.current[requestId] !== sequence) return
        setDetails((previous) => ({ ...previous, [requestId]: { status: 'ready', detail } }))
      },
      (cause: unknown) => {
        if (detailSeqRef.current[requestId] !== sequence) return
        setDetails((previous) => ({
          ...previous,
          [requestId]: {
            status: 'error',
            message: t('history.detailError', { message: describeFailure(cause).message }),
          },
        }))
      },
    )
  }

  return (
    <HistorySection
      title={t('history.requestTitle')}
      status={history.status}
      count={history.items.length}
      error={history.error}
      refreshError={history.refreshError}
      nextCursor={history.nextCursor}
      loadingMore={history.loadingMore}
      loadMoreError={history.loadMoreError}
      onReload={history.reload}
      onLoadMore={() => void history.loadMore()}
      emptyText={t('history.requestsEmpty')}
    >
      <ul className="pm-list">
        {history.items.map((item) => {
          const detailState = details[item.requestId]
          const execution = item.execution
          const runId = execution ? loggableRunId(execution.attempts) : null
          return (
            <li
              key={item.requestId}
              className="pm-list__row pm-stack pm-stack--tight"
              aria-label={t('history.requestRowLabel', { requestId: item.requestId })}
            >
              <div className="pm-row pm-row--wrap">
                <Mono>{item.requestId}</Mono>
                <StatusBadge
                  label={requestStatusLabel(item.status)}
                  tone={requestStatusTone(item.status)}
                />
                {execution ? (
                  <StatusBadge
                    label={executionLabel(execution.state)}
                    tone={executionTone(execution.state)}
                  />
                ) : null}
                {execution ? (
                  <span className="pm-meta pm-tabular">
                    {t('history.attemptCount', { count: execution.attemptCount })}
                  </span>
                ) : null}
                {execution && execution.durationMs !== null ? (
                  <span className="pm-meta pm-tabular">
                    {t('history.duration', { duration: formatDurationMs(execution.durationMs) })}
                  </span>
                ) : null}
                {execution && execution.exitCode !== null ? (
                  <span className="pm-meta pm-tabular">
                    {t('history.exitCode', { code: execution.exitCode })}
                  </span>
                ) : null}
                {item.reason ? (
                  <span className="pm-meta">
                    {t('history.reason', { reason: requestReasonLabel(item.reason) })}
                  </span>
                ) : null}
                <span className="pm-meta pm-tabular" title={isoTitle(item.createdAt)}>
                  {formatDateTime(item.createdAt)}
                </span>
              </div>
              {execution?.summary ? <p className="pm-page__text">{execution.summary}</p> : null}
              {!execution ? (
                <p className="pm-page__stateText">{t('history.noExecution')}</p>
              ) : null}
              <div className="pm-page__actions">
                <ActionButton size="sm" onClick={() => toggleDetail(item.requestId)}>
                  {detailState ? t('history.hideDetail') : t('history.viewDetail')}
                </ActionButton>
                {runId ? (
                  <ActionButton size="sm" onClick={() => onSelectLog(runId)}>
                    {t('history.viewLog')}
                  </ActionButton>
                ) : null}
              </div>
              {detailState ? (
                <section
                  className="pm-card pm-card--nested"
                  aria-label={t('history.requestDetailLabel', { requestId: item.requestId })}
                >
                  {detailState.status === 'loading' ? (
                    <LoadingState label={t('history.requestDetailLoading')} />
                  ) : null}
                  {detailState.status === 'error' ? (
                    <InlineNotice tone="error">{detailState.message}</InlineNotice>
                  ) : null}
                  {detailState.status === 'ready' ? (
                    <RequestDetailBody detail={detailState.detail} onSelectLog={onSelectLog} />
                  ) : null}
                </section>
              ) : null}
            </li>
          )
        })}
      </ul>
    </HistorySection>
  )
}

function executionItems(item: ExecutionHistoryItem): KeyValueItem[] {
  const items: KeyValueItem[] = []
  if (item.runId) {
    items.push({ label: t('task.runId'), value: <Mono>{item.runId}</Mono> })
  }
  items.push({ label: t('task.receiptRequestId'), value: <Mono>{item.requestId}</Mono> })
  items.push({ label: t('history.taskName'), value: item.taskName })
  items.push({ label: t('task.trigger'), value: triggerLabel(item.triggerType) })
  items.push({
    label: t('task.principal'),
    value: principalText(item.principalType, item.principalId),
  })
  if (item.startedAt) {
    items.push({
      label: t('task.startedAt'),
      value: (
        <span className="pm-tabular" title={isoTitle(item.startedAt)}>
          {formatDateTime(item.startedAt)}
        </span>
      ),
    })
  }
  if (item.finishedAt) {
    items.push({
      label: t('task.endedAt'),
      value: (
        <span className="pm-tabular" title={isoTitle(item.finishedAt)}>
          {formatDateTime(item.finishedAt)}
        </span>
      ),
    })
  }
  if (item.failureReason) {
    items.push({ label: t('task.failureReason'), value: failureLabel(item.failureReason) })
  }
  if (item.inputsSummary) {
    items.push({
      label: t('task.inputsSummary'),
      value: <Mono>{item.inputsSummary}</Mono>,
    })
  }
  return items
}

export function TaskExecutionHistory({
  port,
  registrationId,
  reloadToken,
  onSelectLog,
}: TaskHistoryProps) {
  const history = useHistoryList<ExecutionHistoryItem>({
    resetKey: registrationId,
    reloadToken,
    keyOf: (item) => item.executionId,
    loadPage: (beforeId) =>
      port.getExecutionHistory(registrationId, beforeId === null ? {} : { beforeId }),
  })
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set())

  const toggleDetail = (executionId: string) => {
    setExpanded((previous) => {
      const next = new Set(previous)
      if (next.has(executionId)) next.delete(executionId)
      else next.add(executionId)
      return next
    })
  }

  return (
    <HistorySection
      title={t('history.executionTitle')}
      status={history.status}
      count={history.items.length}
      error={history.error}
      refreshError={history.refreshError}
      nextCursor={history.nextCursor}
      loadingMore={history.loadingMore}
      loadMoreError={history.loadMoreError}
      onReload={history.reload}
      onLoadMore={() => void history.loadMore()}
      emptyText={t('history.executionsEmpty')}
    >
      <ul className="pm-list">
        {history.items.map((item) => {
          const isExpanded = expanded.has(item.executionId)
          const runId = item.runId
          return (
            <li
              key={item.executionId}
              className="pm-list__row pm-stack pm-stack--tight"
              aria-label={t('history.executionRowLabel', { executionId: item.executionId })}
            >
              <div className="pm-row pm-row--wrap">
                <Mono>{item.executionId}</Mono>
                <StatusBadge label={executionLabel(item.state)} tone={executionTone(item.state)} />
                <span className="pm-meta pm-tabular">
                  {t('history.attemptCount', { count: item.attemptCount })}
                </span>
                {item.durationMs !== null ? (
                  <span className="pm-meta pm-tabular">
                    {t('history.duration', { duration: formatDurationMs(item.durationMs) })}
                  </span>
                ) : null}
                {item.exitCode !== null ? (
                  <span className="pm-meta pm-tabular">
                    {t('history.exitCode', { code: item.exitCode })}
                  </span>
                ) : null}
                {item.failureReason ? (
                  <span className="pm-meta">
                    {t('history.reason', { reason: failureLabel(item.failureReason) })}
                  </span>
                ) : null}
                {item.startedAt ? (
                  <span className="pm-meta pm-tabular" title={isoTitle(item.startedAt)}>
                    {formatDateTime(item.startedAt)}
                  </span>
                ) : null}
              </div>
              {item.summary ? <p className="pm-page__text">{item.summary}</p> : null}
              <div className="pm-page__actions">
                <ActionButton size="sm" onClick={() => toggleDetail(item.executionId)}>
                  {isExpanded ? t('history.hideDetail') : t('history.viewDetail')}
                </ActionButton>
                {runId ? (
                  <ActionButton size="sm" onClick={() => onSelectLog(runId)}>
                    {t('history.viewLog')}
                  </ActionButton>
                ) : null}
              </div>
              {isExpanded ? (
                <section
                  className="pm-card pm-card--nested"
                  aria-label={t('history.executionDetailLabel', { executionId: item.executionId })}
                >
                  <KeyValueList items={executionItems(item)} />
                </section>
              ) : null}
            </li>
          )
        })}
      </ul>
    </HistorySection>
  )
}
