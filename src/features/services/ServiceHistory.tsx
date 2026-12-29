/**
 * 服务详情页的「历史会话」分区（doc/04 §4.4、§6.1）：
 * - 按会话列一行，游标分页；无历史会话时可回退展示服务详情里的上次会话；
 * - 展开详情按需读取 `getServiceSessionDetail`，展示完整会话字段、服务定义 ID、
 *   日志状态与结构化事件；
 * - 只有 `logAvailable` 为真时才提供查看日志入口，且只传真实 `sessionId`。
 */
import { useRef, useState } from 'react'

import type {
  ServiceSessionDetail,
  ServiceSessionDto,
  ServiceSessionHistoryItem,
} from '@/api/client'
import { formatDateTime, isoTitle, t } from '@/i18n'

import { describeFailure } from '@/shared/ui/errors'
import { HistorySection } from '@/shared/ui/HistorySection'
import { serviceStateLabel, serviceStateTone, triggerLabel } from '@/shared/ui/labels'
import type { PagesPort } from '@/shared/ui/port'
import { StructuredEvents } from '@/shared/ui/StructuredEvents'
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

/** 会话键值项：当前会话、上次会话与历史会话详情共用同一组字段与文案。 */
export function serviceSessionItems(
  session: ServiceSessionDto | ServiceSessionHistoryItem,
): KeyValueItem[] {
  const items: KeyValueItem[] = [
    { label: t('service.sessionId'), value: <Mono>{session.sessionId}</Mono> },
  ]
  if (session.pid !== null) {
    items.push({
      label: t('service.pid'),
      value: <span className="pm-tabular">{session.pid}</span>,
    })
  }
  items.push({ label: t('service.trigger'), value: triggerLabel(session.triggerType) })
  if (session.callerId) {
    items.push({ label: t('service.caller'), value: session.callerId })
  }
  if (session.startedAt) {
    items.push({
      label: t('service.startedAt'),
      value: (
        <span className="pm-tabular" title={isoTitle(session.startedAt)}>
          {formatDateTime(session.startedAt)}
        </span>
      ),
    })
  }
  if (session.readyAt) {
    items.push({
      label: t('service.readyAt'),
      value: (
        <span className="pm-tabular" title={isoTitle(session.readyAt)}>
          {formatDateTime(session.readyAt)}
        </span>
      ),
    })
  }
  if (session.finishedAt) {
    items.push({
      label: t('service.finishedAt'),
      value: (
        <span className="pm-tabular" title={isoTitle(session.finishedAt)}>
          {formatDateTime(session.finishedAt)}
        </span>
      ),
    })
  }
  if (session.exitCode !== null) {
    items.push({
      label: t('service.sessionExitCode'),
      value: <span className="pm-tabular">{session.exitCode}</span>,
    })
  }
  if (session.readyMessage) {
    items.push({ label: t('service.readyMessage'), value: session.readyMessage })
  }
  if (session.summary) {
    items.push({ label: t('service.sessionSummary'), value: session.summary })
  }
  return items
}

export interface ServiceHistoryProps {
  port: PagesPort
  registrationId: string
  reloadToken: number
  fallbackSession: ServiceSessionDto | null
  onSelectLog: (sessionId: string) => void
}

type SessionDetailState =
  | { status: 'loading' }
  | { status: 'ready'; detail: ServiceSessionDetail }
  | { status: 'error'; message: string }

function SessionDetailBody({
  detail,
  onSelectLog,
}: {
  detail: ServiceSessionDetail
  onSelectLog: (sessionId: string) => void
}) {
  const session = detail.session
  const items: KeyValueItem[] = [
    ...serviceSessionItems(session),
    {
      label: t('history.serviceDefinitionId'),
      value: <Mono>{session.serviceDefinitionId}</Mono>,
    },
    {
      label: t('history.logState'),
      value: session.logAvailable ? t('history.logStateAvailable') : t('history.logStateCleared'),
    },
  ]
  return (
    <div className="pm-stack pm-stack--tight">
      <KeyValueList items={items} />
      {session.logAvailable ? (
        <div className="pm-page__actions">
          <ActionButton size="sm" onClick={() => onSelectLog(session.sessionId)}>
            {t('history.viewLog')}
          </ActionButton>
        </div>
      ) : null}
      <StructuredEvents events={detail.structuredEvents} />
    </div>
  )
}

export function ServiceSessionHistory({
  port,
  registrationId,
  reloadToken,
  fallbackSession,
  onSelectLog,
}: ServiceHistoryProps) {
  const history = useHistoryList<ServiceSessionHistoryItem>({
    resetKey: registrationId,
    reloadToken,
    keyOf: (item) => item.sessionId,
    loadPage: (beforeId) =>
      port.getServiceSessionHistory(registrationId, beforeId === null ? {} : { beforeId }),
  })

  const [details, setDetails] = useState<Record<string, SessionDetailState>>({})
  const detailSeqRef = useRef<Record<string, number>>({})

  const toggleDetail = (sessionId: string) => {
    if (details[sessionId]) {
      detailSeqRef.current[sessionId] = (detailSeqRef.current[sessionId] ?? 0) + 1
      setDetails((previous) => {
        const next = { ...previous }
        delete next[sessionId]
        return next
      })
      return
    }
    const sequence = (detailSeqRef.current[sessionId] ?? 0) + 1
    detailSeqRef.current[sessionId] = sequence
    setDetails((previous) => ({ ...previous, [sessionId]: { status: 'loading' } }))
    port.getServiceSessionDetail(sessionId).then(
      (detail) => {
        if (detailSeqRef.current[sessionId] !== sequence) return
        setDetails((previous) => ({ ...previous, [sessionId]: { status: 'ready', detail } }))
      },
      (cause: unknown) => {
        if (detailSeqRef.current[sessionId] !== sequence) return
        setDetails((previous) => ({
          ...previous,
          [sessionId]: {
            status: 'error',
            message: t('history.detailError', { message: describeFailure(cause).message }),
          },
        }))
      },
    )
  }

  const fallback =
    fallbackSession !== null ? (
      <div className="pm-card">
        <div className="pm-section__head">
          <h3 className="pm-card__title">{t('service.lastSessionTitle')}</h3>
          <StatusBadge
            label={serviceStateLabel(fallbackSession.state)}
            tone={serviceStateTone(fallbackSession.state)}
          />
        </div>
        <KeyValueList items={serviceSessionItems(fallbackSession)} />
      </div>
    ) : undefined

  return (
    <HistorySection
      title={t('history.sessionTitle')}
      status={history.status}
      count={history.items.length}
      error={history.error}
      refreshError={history.refreshError}
      nextCursor={history.nextCursor}
      loadingMore={history.loadingMore}
      loadMoreError={history.loadMoreError}
      onReload={history.reload}
      onLoadMore={() => void history.loadMore()}
      emptyText={t('history.sessionsEmpty')}
      empty={fallback}
    >
      <ul className="pm-list">
        {history.items.map((item) => {
          const detailState = details[item.sessionId]
          const timestamp = item.finishedAt ?? item.startedAt
          return (
            <li
              key={item.sessionId}
              className="pm-list__row pm-stack pm-stack--tight"
              aria-label={t('history.sessionRowLabel', { sessionId: item.sessionId })}
            >
              <div className="pm-row pm-row--wrap">
                <StatusBadge
                  label={serviceStateLabel(item.state)}
                  tone={serviceStateTone(item.state)}
                />
                <StatusBadge
                  label={
                    item.logAvailable ? t('history.logStateAvailable') : t('history.logStateCleared')
                  }
                  tone={item.logAvailable ? 'success' : 'neutral'}
                />
                <Mono>{item.sessionId}</Mono>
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
                <span className="pm-meta">{triggerLabel(item.triggerType)}</span>
                {timestamp ? (
                  <span className="pm-meta pm-tabular" title={isoTitle(timestamp)}>
                    {formatDateTime(timestamp)}
                  </span>
                ) : null}
              </div>
              {item.summary ? <p className="pm-page__text">{item.summary}</p> : null}
              <div className="pm-page__actions">
                <ActionButton size="sm" onClick={() => toggleDetail(item.sessionId)}>
                  {detailState ? t('history.hideDetail') : t('history.viewDetail')}
                </ActionButton>
                {item.logAvailable ? (
                  <ActionButton size="sm" onClick={() => onSelectLog(item.sessionId)}>
                    {t('history.viewLog')}
                  </ActionButton>
                ) : null}
              </div>
              {detailState ? (
                <section
                  className="pm-card pm-card--nested"
                  aria-label={t('history.sessionDetailLabel', { sessionId: item.sessionId })}
                >
                  {detailState.status === 'loading' ? (
                    <LoadingState label={t('history.sessionDetailLoading')} />
                  ) : null}
                  {detailState.status === 'error' ? (
                    <InlineNotice tone="error">{detailState.message}</InlineNotice>
                  ) : null}
                  {detailState.status === 'ready' ? (
                    <SessionDetailBody detail={detailState.detail} onSelectLog={onSelectLog} />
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
