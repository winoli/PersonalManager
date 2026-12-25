/**
 * 任务详情页（doc/04 §4.3，当前纵切范围）：
 * - 页头：状态、类型、可用性/信任、活动执行数、下次计划与运行/停止操作。
 * - 运行：调用真实 `runTask`；回执可复制；超时或可重试失败显示“提交结果待确认”，
 *   重试沿用同一幂等键，“另起一次运行”才换新键；声明了输入参数的任务禁用并说明原因。
 * - 当前执行：每个活动 Execution 独立卡片，可单独停止；多个活动执行时提供“全部停止”；
 *   `queuedOne` 单独展示并可取消排队（结果以返回的请求状态为准）。
 * - 最近执行结果：按需读取 `getExecutionDetail` 展开尝试、产物与结构化事件。
 * - 历史、日志、设置、协议诊断等尚未接入，页面明确说明，不显示示例数据。
 */
import { useCallback, useRef, useState } from 'react'
import { Play, Square } from 'lucide-react'

import type {
  ExecutionDetail,
  ExecutionResultDto,
  RequestReceipt,
  TaskDetail,
} from '@/api/client'
import { formatDateTime, isoTitle, t } from '@/i18n'

import { describeFailure } from './errors'
import { ExecutionDetailView } from './ExecutionDetail'
import { ExecutionFacts } from './execution'
import {
  actionAvailability,
  describeSchedule,
  executionLabel,
  executionTone,
  failureLabel,
  kindLabel,
  outcomeLabel,
  outcomeTone,
  requestStatusLabel,
  summaryLabel,
  summaryTone,
  triggerLabel,
} from './labels'
import type { PagesPort } from './port'
import { formatSpan } from './time'
import {
  ActionButton,
  CopyButton,
  InlineNotice,
  KeyValueList,
  LoadingState,
  Mono,
  PageErrorState,
  RefreshNotice,
  Section,
  StatusBadge,
  type KeyValueItem,
} from './ui'
import { useNow } from './useNow'
import { usePageResource } from './usePageResource'

export interface TaskPageProps {
  port: PagesPort
  registrationId: string
  refreshToken: number
}

type StopErrorSource = 'header' | 'card' | 'all'

interface StopError {
  target: string
  source: StopErrorSource
  message: string
}

interface QueuedOutcome {
  tone: 'success' | 'warning' | 'error'
  message: string
}

interface UncertainSubmission {
  key: string
  message: string
}

function taskRevision(detail: TaskDetail): number {
  return detail.revision
}

function newIdempotencyKey(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID()
  }
  return `run-${Date.now()}-${Math.random().toString(36).slice(2)}`
}

function principalText(type: string, id: string): string {
  const trimmedType = type.trim()
  const trimmedId = id.trim()
  if (trimmedType && trimmedId) return `${trimmedType} · ${trimmedId}`
  return trimmedType || trimmedId || t('common.dash')
}

function executionResultItems(result: ExecutionResultDto): KeyValueItem[] {
  const items: KeyValueItem[] = [
    { label: t('task.receiptExecutionId'), value: <Mono>{result.executionId}</Mono> },
    { label: t('task.receiptRequestId'), value: <Mono>{result.requestId}</Mono> },
  ]
  if (result.startedAt) {
    items.push({
      label: t('task.startedAt'),
      value: (
        <span className="pm-tabular" title={isoTitle(result.startedAt)}>
          {formatDateTime(result.startedAt)}
        </span>
      ),
    })
  }
  if (result.finishedAt) {
    items.push({
      label: t('task.endedAt'),
      value: (
        <span className="pm-tabular" title={isoTitle(result.finishedAt)}>
          {formatDateTime(result.finishedAt)}
        </span>
      ),
    })
  }
  const span = formatSpan(result.startedAt, result.finishedAt)
  if (span) {
    items.push({ label: t('task.elapsedLabel'), value: <span className="pm-tabular">{span}</span> })
  }
  if (result.exitCode !== null) {
    items.push({ label: t('task.exitCode'), value: <span className="pm-tabular">{result.exitCode}</span> })
  }
  if (result.failureReason) {
    items.push({ label: t('task.failureReason'), value: failureLabel(result.failureReason) })
  }
  if (result.summary) {
    items.push({ label: t('task.resultSummary'), value: result.summary })
  }
  return items
}

export function TaskPage({ port, registrationId, refreshToken }: TaskPageProps) {
  const load = useCallback(() => port.getTaskDetail(registrationId), [port, registrationId])
  const resource = usePageResource(load, { refreshToken, getRevision: taskRevision })
  const detail = resource.data

  const ticking = detail !== null && (detail.activeExecutions.length > 0 || detail.nextRetryAt !== null)
  const now = useNow(ticking)

  const [runPending, setRunPending] = useState(false)
  const [runError, setRunError] = useState<string | null>(null)
  const [uncertain, setUncertain] = useState<UncertainSubmission | null>(null)
  const [receipt, setReceipt] = useState<RequestReceipt | null>(null)

  const [stoppingIds, setStoppingIds] = useState<readonly string[]>([])
  const [stopError, setStopError] = useState<StopError | null>(null)
  const [stopAllPending, setStopAllPending] = useState(false)
  const [stopAllMessage, setStopAllMessage] = useState<string | null>(null)

  const [cancelPending, setCancelPending] = useState(false)
  const [queuedOutcome, setQueuedOutcome] = useState<QueuedOutcome | null>(null)

  const [expandedId, setExpandedId] = useState<string | null>(null)
  const [execDetail, setExecDetail] = useState<ExecutionDetail | null>(null)
  const [execDetailError, setExecDetailError] = useState<string | null>(null)
  const [execDetailLoading, setExecDetailLoading] = useState(false)
  const detailRequestRef = useRef(0)

  const submitRun = async (key: string) => {
    setRunPending(true)
    setRunError(null)
    setReceipt(null)
    try {
      const result = await port.runTask(registrationId, null, key)
      setUncertain(null)
      setReceipt(result)
      resource.reload()
    } catch (cause) {
      const failure = describeFailure(cause)
      if (failure.uncertain) {
        setUncertain({ key, message: failure.message })
      } else {
        setUncertain(null)
        setRunError(t('task.runError', { message: failure.message }))
      }
    } finally {
      setRunPending(false)
    }
  }

  const loadExecutionDetail = async (executionId: string) => {
    const request = ++detailRequestRef.current
    setExpandedId(executionId)
    setExecDetail(null)
    setExecDetailError(null)
    setExecDetailLoading(true)
    try {
      const result = await port.getExecutionDetail(executionId)
      if (request !== detailRequestRef.current) return
      setExecDetail(result)
    } catch (cause) {
      if (request !== detailRequestRef.current) return
      setExecDetailError(
        t('task.executionDetailError', { message: describeFailure(cause).message }),
      )
    } finally {
      if (request === detailRequestRef.current) setExecDetailLoading(false)
    }
  }

  if (resource.status === 'loading' && !detail) {
    return (
      <div className="pm-page">
        <LoadingState label={t('task.loading')} />
      </div>
    )
  }

  if (!detail) {
    return (
      <div className="pm-page">
        <PageErrorState
          title={t('task.loadErrorTitle')}
          body={t('task.loadErrorBody', {
            id: registrationId,
            message: resource.error ?? t('common.dash'),
          })}
          onRetry={resource.reload}
        />
      </div>
    )
  }

  const runAction = actionAvailability(detail.allowedActions, 'run')
  const stopExecutionAction = actionAvailability(detail.allowedActions, 'stopExecution')
  const stopAllAction = actionAvailability(detail.allowedActions, 'stopAll')
  const cancelQueuedAction = actionAvailability(detail.allowedActions, 'cancelQueued')
  const hasInputSpecs = detail.inputSpecs.length > 0
  const singleExecution = detail.activeExecutions.length === 1 ? detail.activeExecutions[0] : null
  const runDisabled = hasInputSpecs || !runAction.allowed || uncertain !== null
  const runBlockReason = hasInputSpecs
    ? t('task.runDisabledParamInputs')
    : !runAction.allowed
      ? runAction.reason
      : uncertain !== null
        ? t('task.runDisabledPending')
        : ''

  const handleRun = () => {
    if (runDisabled || runPending) return
    void submitRun(newIdempotencyKey())
  }

  const handleRetrySame = () => {
    if (!uncertain || runPending) return
    void submitRun(uncertain.key)
  }

  const handleStartNew = () => {
    if (runPending) return
    void submitRun(newIdempotencyKey())
  }

  const stopOne = async (executionId: string, source: 'header' | 'card') => {
    if (stoppingIds.includes(executionId)) return
    setStopError(null)
    setStoppingIds((previous) => [...previous, executionId])
    try {
      await port.stopExecution(executionId)
      resource.reload()
    } catch (cause) {
      setStopError({
        target: executionId,
        source,
        message: t('task.stopError', { message: describeFailure(cause).message }),
      })
    } finally {
      setStoppingIds((previous) => previous.filter((id) => id !== executionId))
    }
  }

  const stopAll = async () => {
    if (stopAllPending) return
    setStopError(null)
    setStopAllMessage(null)
    setStopAllPending(true)
    try {
      await port.stopTaskExecutions(registrationId)
      setStopAllMessage(t('task.stopAllDone'))
      resource.reload()
    } catch (cause) {
      setStopError({
        target: 'all',
        source: 'all',
        message: t('task.stopAllError', { message: describeFailure(cause).message }),
      })
    } finally {
      setStopAllPending(false)
    }
  }

  const cancelQueued = async (requestId: string) => {
    if (cancelPending) return
    setCancelPending(true)
    setQueuedOutcome(null)
    try {
      const view = await port.cancelQueuedRequest(requestId)
      if (view.status === 'cancelled') {
        setQueuedOutcome({
          tone: 'success',
          message: t('task.cancelQueuedDone', { requestId }),
        })
      } else {
        setQueuedOutcome({
          tone: 'warning',
          message: t('task.cancelQueuedSettled', {
            requestId,
            status: requestStatusLabel(view.status),
          }),
        })
      }
    } catch (cause) {
      setQueuedOutcome({
        tone: 'error',
        message: t('task.cancelQueuedError', { message: describeFailure(cause).message }),
      })
    } finally {
      setCancelPending(false)
      resource.reload()
    }
  }

  const toggleExecutionDetail = (executionId: string) => {
    if (expandedId === executionId) {
      detailRequestRef.current += 1
      setExpandedId(null)
      setExecDetail(null)
      setExecDetailError(null)
      setExecDetailLoading(false)
      return
    }
    void loadExecutionDetail(executionId)
  }

  const schedule = detail.schedule
  const scheduleItems: KeyValueItem[] = []
  if (schedule.spec) {
    scheduleItems.push({ label: t('task.scheduleRule'), value: describeSchedule(schedule.spec) })
  }
  if (schedule.lastOccurrenceUtc) {
    scheduleItems.push({
      label: t('task.scheduleLastLabel'),
      value: (
        <span className="pm-tabular" title={isoTitle(schedule.lastOccurrenceUtc)}>
          {formatDateTime(schedule.lastOccurrenceUtc)}
        </span>
      ),
    })
  }
  if (schedule.nextOccurrenceUtc) {
    scheduleItems.push({
      label: t('task.scheduleNextLabel'),
      value: (
        <span className="pm-tabular" title={isoTitle(schedule.nextOccurrenceUtc)}>
          {formatDateTime(schedule.nextOccurrenceUtc)}
        </span>
      ),
    })
  }

  const receiptItems: KeyValueItem[] = receipt
    ? [
        {
          label: t('task.receiptRequestId'),
          value: (
            <span className="pm-row pm-row--tight">
              <Mono>{receipt.requestId}</Mono>
              <CopyButton value={receipt.requestId} label={t('task.copyRequestId')} />
            </span>
          ),
        },
        ...(receipt.executionId
          ? [
              {
                label: t('task.receiptExecutionId'),
                value: (
                  <span className="pm-row pm-row--tight">
                    <Mono>{receipt.executionId}</Mono>
                    <CopyButton value={receipt.executionId} label={t('task.copyExecutionId')} />
                  </span>
                ),
              },
            ]
          : []),
      ]
    : []

  const queued = detail.queuedOne
  const recentResult = detail.recentResult

  return (
    <div className="pm-page">
      <RefreshNotice message={resource.refreshError} />

      <header className="pm-page__header" aria-label={t('task.headerLabel')}>
        <div className="pm-row pm-row--wrap">
          <StatusBadge label={summaryLabel(detail.summaryKind)} tone={summaryTone(detail.summaryKind)} />
          <StatusBadge label={kindLabel(detail.kind)} tone="neutral" />
          <StatusBadge
            label={
              detail.available
                ? t('task.availability.available')
                : t('task.availability.unavailable')
            }
            tone={detail.available ? 'success' : 'neutral'}
          />
          <StatusBadge
            label={detail.trusted ? t('task.trusted') : t('task.untrusted')}
            tone={detail.trusted ? 'success' : 'warning'}
          />
        </div>
        <Mono>{detail.packagePath}</Mono>
        <div className="pm-row pm-row--wrap">
          <span className="pm-meta pm-tabular">
            {t('task.activeCount', { count: detail.activeExecutions.length })}
          </span>
          <span className="pm-meta">
            {schedule.nextOccurrenceUtc
              ? t('task.nextSchedule', { time: formatDateTime(schedule.nextOccurrenceUtc) })
              : t('task.noNextSchedule')}
          </span>
        </div>
        <div className="pm-page__actions">
          <ActionButton
            variant="primary"
            onClick={handleRun}
            disabled={runDisabled}
            reason={runBlockReason}
            pending={runPending}
            pendingLabel={t('task.runningAction')}
            icon={<Play size={14} strokeWidth={1.75} aria-hidden="true" />}
          >
            {t('task.run')}
          </ActionButton>
          {singleExecution ? (
            <ActionButton
              onClick={() => void stopOne(singleExecution.executionId, 'header')}
              disabled={!stopExecutionAction.allowed}
              reason={stopExecutionAction.reason}
              pending={stoppingIds.includes(singleExecution.executionId)}
              pendingLabel={t('task.stopPending')}
              icon={<Square size={14} strokeWidth={1.75} aria-hidden="true" />}
            >
              {t('task.stopExecution')}
            </ActionButton>
          ) : null}
          {detail.activeExecutions.length > 1 ? (
            <ActionButton
              variant="danger"
              onClick={() => void stopAll()}
              disabled={!stopAllAction.allowed}
              reason={stopAllAction.reason}
              pending={stopAllPending}
              pendingLabel={t('task.stopPending')}
            >
              {t('task.stopAll')}
            </ActionButton>
          ) : null}
        </div>
        {hasInputSpecs ? (
          <p className="pm-page__stateText">{t('task.runDisabledParamInputs')}</p>
        ) : null}
        {runError ? <InlineNotice tone="error">{runError}</InlineNotice> : null}
        {stopError?.source === 'header' ? (
          <InlineNotice tone="error">{stopError.message}</InlineNotice>
        ) : null}
        {stopError?.source === 'all' ? (
          <InlineNotice tone="error">{stopError.message}</InlineNotice>
        ) : null}
        {stopAllMessage ? <InlineNotice tone="info">{stopAllMessage}</InlineNotice> : null}
      </header>

      {uncertain ? (
        <section
          className="pm-notice"
          data-tone="warning"
          role="alert"
          aria-label={t('task.unconfirmedTitle')}
        >
          <h2 className="pm-page__sectionTitle">{t('task.unconfirmedTitle')}</h2>
          <p className="pm-page__text">
            {t('task.unconfirmedBody', { message: uncertain.message })}
          </p>
          <div className="pm-page__actions">
            <ActionButton
              variant="primary"
              onClick={handleRetrySame}
              pending={runPending}
              pendingLabel={t('task.runningAction')}
            >
              {t('task.retrySameSubmission')}
            </ActionButton>
            <ActionButton onClick={handleStartNew} disabled={runPending}>
              {t('task.startNewRun')}
            </ActionButton>
          </div>
        </section>
      ) : null}

      {receipt ? (
        <section className="pm-card" aria-label={t('task.receiptTitle')}>
          <div className="pm-section__head">
            <h2 className="pm-page__sectionTitle">{t('task.receiptTitle')}</h2>
            <StatusBadge
              label={outcomeLabel(receipt.outcome)}
              tone={outcomeTone(receipt.outcome)}
            />
          </div>
          <KeyValueList items={receiptItems} />
          {receipt.executionId ? null : (
            <p className="pm-page__stateText">{t('task.receiptNoExecution')}</p>
          )}
        </section>
      ) : null}

      <Section title={t('task.currentTitle')}>
        {queued ? (
          <div className="pm-card" aria-label={t('task.queuedTitle')}>
            <div className="pm-section__head">
              <h3 className="pm-card__title">{t('task.queuedTitle')}</h3>
              <StatusBadge label={requestStatusLabel('queued')} tone="waiting" />
            </div>
            <KeyValueList
              items={[
                { label: t('task.receiptRequestId'), value: <Mono>{queued.requestId}</Mono> },
                {
                  label: t('task.queuedAt'),
                  value: (
                    <span className="pm-tabular" title={isoTitle(queued.queuedAt)}>
                      {formatDateTime(queued.queuedAt)}
                    </span>
                  ),
                },
                { label: t('task.trigger'), value: triggerLabel(queued.triggerType) },
                {
                  label: t('task.principal'),
                  value: principalText(queued.principalType, queued.principalId),
                },
                ...(queued.inputsSummary
                  ? [{ label: t('task.inputsSummary'), value: <Mono>{queued.inputsSummary}</Mono> }]
                  : []),
              ]}
            />
            <div className="pm-page__actions">
              <ActionButton
                onClick={() => void cancelQueued(queued.requestId)}
                disabled={!cancelQueuedAction.allowed}
                reason={cancelQueuedAction.reason}
                pending={cancelPending}
                pendingLabel={t('task.cancelQueuedPending')}
              >
                {t('task.cancelQueued')}
              </ActionButton>
            </div>
          </div>
        ) : null}
        {queuedOutcome ? (
          <InlineNotice tone={queuedOutcome.tone}>{queuedOutcome.message}</InlineNotice>
        ) : null}
        {detail.activeExecutions.length === 0 && !queued ? (
          <div className="pm-page__state" data-state="empty">
            <p className="pm-page__text">{t('task.currentEmpty')}</p>
            <p className="pm-page__stateText">{t('task.currentEmptyHint')}</p>
          </div>
        ) : (
          detail.activeExecutions.map((card) => (
            <article
              key={card.executionId}
              className="pm-card"
              aria-label={t('task.executionCardLabel', { executionId: card.executionId })}
            >
              <ExecutionFacts card={card} now={now} />
              <div className="pm-page__actions">
                <ActionButton
                  size="sm"
                  onClick={() => void stopOne(card.executionId, 'card')}
                  disabled={!stopExecutionAction.allowed}
                  reason={stopExecutionAction.reason}
                  pending={stoppingIds.includes(card.executionId)}
                  pendingLabel={t('task.stopPending')}
                  icon={<Square size={14} strokeWidth={1.75} aria-hidden="true" />}
                >
                  {t('task.stopExecution')}
                </ActionButton>
              </div>
              {stopError?.source === 'card' && stopError.target === card.executionId ? (
                <InlineNotice tone="error">{stopError.message}</InlineNotice>
              ) : null}
            </article>
          ))
        )}
      </Section>

      <Section title={t('task.scheduleTitle')}>
        <div className="pm-row pm-row--wrap">
          <StatusBadge
            label={
              schedule.spec
                ? schedule.enabled
                  ? t('task.scheduleEnabled')
                  : t('task.scheduleDisabled')
                : t('task.scheduleNone')
            }
            tone={schedule.spec ? (schedule.enabled ? 'success' : 'neutral') : 'neutral'}
          />
        </div>
        <KeyValueList items={scheduleItems} />
      </Section>

      <Section title={t('task.resultTitle')}>
        {recentResult ? (
          <div className="pm-stack">
            <div className="pm-row pm-row--wrap">
              <StatusBadge
                label={executionLabel(recentResult.status)}
                tone={executionTone(recentResult.status)}
              />
              <span className="pm-meta">{t('task.attempt', { attempt: recentResult.attempt })}</span>
            </div>
            <KeyValueList items={executionResultItems(recentResult)} />
            <div className="pm-page__actions">
              <ActionButton
                size="sm"
                onClick={() => toggleExecutionDetail(recentResult.executionId)}
              >
                {expandedId === recentResult.executionId
                  ? t('task.hideExecutionDetail')
                  : t('task.showExecutionDetail')}
              </ActionButton>
            </div>
            {expandedId === recentResult.executionId ? (
              <div className="pm-card" aria-label={t('task.showExecutionDetail')}>
                {execDetailLoading ? (
                  <LoadingState label={t('task.executionDetailLoading')} />
                ) : null}
                {execDetailError ? <InlineNotice tone="error">{execDetailError}</InlineNotice> : null}
                {execDetail ? <ExecutionDetailView detail={execDetail} /> : null}
              </div>
            ) : null}
          </div>
        ) : (
          <div className="pm-page__state" data-state="empty">
            <p className="pm-page__text">{t('task.resultEmpty')}</p>
            <p className="pm-page__stateText">{t('task.resultEmptyHint')}</p>
          </div>
        )}
      </Section>

      <Section title={t('task.notWiredTitle')}>
        <p className="pm-page__text">{t('task.notWiredBody')}</p>
      </Section>
    </div>
  )
}
