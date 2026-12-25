/**
 * 服务详情页（doc/04 §4.4，当前纵切范围）：
 * - 页头：服务状态、运行时长、主访问地址与复制/打开、启动/停止/重新启动。
 * - 启停重启严格按 `allowedActions` 启用，禁用时保留按钮并给出原因；
 *   操作受理与否都重新调用 `getServiceDetail` 取权威状态，不把“已受理”显示为“已就绪”。
 * - 当前会话、自动恢复、就绪地址、最近会话与只读策略摘要均来自服务详情读模型。
 * - 历史分页、日志、设置、协议诊断、取消自动恢复等尚未接入，页面明确说明。
 */
import { useCallback, useState } from 'react'
import { ExternalLink, Play, RotateCw, Square } from 'lucide-react'

import type { ServiceDetail, ServiceSessionDto } from '@/api/client'
import { formatDateTime, isoTitle, t } from '@/i18n'

import { describeFailure } from './errors'
import {
  actionAvailability,
  serviceStateLabel,
  serviceStateTone,
  triggerLabel,
} from './labels'
import type { PagesPort } from './port'
import { formatCountdown, formatElapsed } from './time'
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

export interface ServicePageProps {
  port: PagesPort
  registrationId: string
  refreshToken: number
}

type ServiceActionName = 'start' | 'stop' | 'restart'

function serviceRevision(detail: ServiceDetail): number {
  return detail.revision
}

function sessionItems(session: ServiceSessionDto): KeyValueItem[] {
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

export function ServicePage({ port, registrationId, refreshToken }: ServicePageProps) {
  const load = useCallback(() => port.getServiceDetail(registrationId), [port, registrationId])
  const resource = usePageResource(load, { refreshToken, getRevision: serviceRevision })
  const detail = resource.data

  const ticking =
    detail !== null &&
    (detail.currentSession?.startedAt != null || detail.nextRestartAt != null)
  const now = useNow(ticking)

  const [pendingAction, setPendingAction] = useState<ServiceActionName | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [actionDone, setActionDone] = useState<string | null>(null)

  if (resource.status === 'loading' && !detail) {
    return (
      <div className="pm-page">
        <LoadingState label={t('service.loading')} />
      </div>
    )
  }

  if (!detail) {
    return (
      <div className="pm-page">
        <PageErrorState
          title={t('service.loadErrorTitle')}
          body={t('service.loadErrorBody', {
            id: registrationId,
            message: resource.error ?? t('common.dash'),
          })}
          onRetry={resource.reload}
        />
      </div>
    )
  }

  const actionLabel = (action: ServiceActionName): string => {
    switch (action) {
      case 'start':
        return t('service.start')
      case 'stop':
        return t('service.stop')
      case 'restart':
        return t('service.restart')
    }
  }

  const actionPendingLabel = (action: ServiceActionName): string => {
    switch (action) {
      case 'start':
        return t('service.startPending')
      case 'stop':
        return t('service.stopPending')
      case 'restart':
        return t('service.restartPending')
    }
  }

  const runAction = async (action: ServiceActionName) => {
    if (pendingAction) return
    const label = actionLabel(action)
    setPendingAction(action)
    setActionError(null)
    setActionDone(null)
    try {
      if (action === 'start') {
        await port.startService(registrationId)
      } else if (action === 'stop') {
        await port.stopService(registrationId)
      } else {
        await port.restartService(registrationId)
      }
      setActionDone(t('service.actionDone', { action: label }))
    } catch (cause) {
      setActionError(
        t('service.actionError', { action: label, message: describeFailure(cause).message }),
      )
    } finally {
      setPendingAction(null)
      // 无论成败都以重新读取的服务详情为准（doc/04 §4.4）。
      resource.reload()
    }
  }

  const startAction = actionAvailability(detail.allowedActions, 'start')
  const stopAction = actionAvailability(detail.allowedActions, 'stop')
  const restartAction = actionAvailability(detail.allowedActions, 'restart')

  const elapsed = detail.currentSession?.startedAt
    ? formatElapsed(detail.currentSession.startedAt, now)
    : null
  const nextRestart = formatCountdown(detail.nextRestartAt, now)

  const recoveryVisible =
    detail.recoveryChain !== null ||
    detail.restartAttempt > 0 ||
    detail.nextRestartAt !== null ||
    detail.state === 'waiting_restart'

  const recoveryItems: KeyValueItem[] = [
    { label: t('service.restartAttempt'), value: <span className="pm-tabular">{detail.restartAttempt}</span> },
    {
      label: t('service.restartBudgetUsed'),
      value: <span className="pm-tabular">{detail.restartBudgetUsed}</span>,
    },
    {
      label: t('service.remainingRestarts'),
      value: <span className="pm-tabular">{detail.remainingRestarts}</span>,
    },
  ]
  if (detail.nextRestartAt) {
    recoveryItems.push({
      label: t('service.nextRestart'),
      value: (
        <span title={isoTitle(detail.nextRestartAt)}>
          <span className="pm-tabular">{formatDateTime(detail.nextRestartAt)}</span>
          {nextRestart ? (
            <span className="pm-meta">
              {' '}
              · {t('dashboard.serviceRestartCountdown', { countdown: nextRestart })}
            </span>
          ) : null}
        </span>
      ),
    })
  }

  const policyItems: KeyValueItem[] = [
    {
      label: t('service.policyAutoStart'),
      value: detail.policy.autoStart ? t('common.yes') : t('common.no'),
    },
    {
      label: t('service.policyReadyTimeout'),
      value: <span className="pm-tabular">{detail.policy.readyTimeoutSeconds}</span>,
    },
    {
      label: t('service.policyMaxRestarts'),
      value: <span className="pm-tabular">{detail.policy.maxRestarts}</span>,
    },
    {
      label: t('service.policyAutoRestart'),
      value: detail.policy.autoRestartEnabled ? t('common.yes') : t('common.no'),
    },
    {
      label: t('service.policyBackoff'),
      value: (
        <span className="pm-tabular">{detail.policy.restartBackoffSeconds.join(', ') || t('common.none')}</span>
      ),
    },
    {
      label: t('service.policyStableReset'),
      value: <span className="pm-tabular">{detail.policy.stableResetSeconds}</span>,
    },
    {
      label: t('service.policyStopGrace'),
      value: <span className="pm-tabular">{detail.policy.stopGraceSeconds}</span>,
    },
  ]

  const recentSessions = detail.recentSessions
  const fallbackSession = recentSessions.length === 0 ? detail.lastSession : null

  return (
    <div className="pm-page">
      <RefreshNotice message={resource.refreshError} />

      <header className="pm-page__header" aria-label={t('service.headerLabel')}>
        <div className="pm-row pm-row--wrap">
          <StatusBadge label={serviceStateLabel(detail.state)} tone={serviceStateTone(detail.state)} />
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
          {elapsed ? (
            <span className="pm-meta pm-tabular">{t('time.elapsed', { duration: elapsed })}</span>
          ) : (
            <span className="pm-meta">{t('service.notRunning')}</span>
          )}
        </div>
        <Mono>{detail.packagePath}</Mono>
        <div className="pm-row pm-row--wrap">
          <span className="pm-meta">
            {detail.policy.autoStart ? t('service.autoStartOn') : t('service.autoStartOff')}
          </span>
          <span className="pm-meta">
            {detail.policy.autoRestartEnabled
              ? t('service.autoRestartOn')
              : t('service.autoRestartOff')}
          </span>
        </div>

        <div className="pm-stack pm-stack--tight">
          <h2 className="pm-page__sectionTitle">{t('service.addressTitle')}</h2>
          {detail.readyUrl ? (
            <div className="pm-row pm-row--wrap">
              <Mono>{detail.readyUrl}</Mono>
              <CopyButton value={detail.readyUrl} label={t('service.copyAddress')} />
              <a
                className="pm-button pm-button--secondary"
                href={detail.readyUrl}
                target="_blank"
                rel="noopener noreferrer"
              >
                <ExternalLink size={14} strokeWidth={1.75} aria-hidden="true" />
                <span>{t('service.openWeb')}</span>
              </a>
            </div>
          ) : (
            <p className="pm-page__stateText">{t('service.noAddress')}</p>
          )}
        </div>

        <div className="pm-page__actions">
          <ActionButton
            variant="primary"
            onClick={() => void runAction('start')}
            disabled={!startAction.allowed}
            reason={startAction.reason}
            pending={pendingAction === 'start'}
            pendingLabel={actionPendingLabel('start')}
            icon={<Play size={14} strokeWidth={1.75} aria-hidden="true" />}
          >
            {t('service.start')}
          </ActionButton>
          <ActionButton
            onClick={() => void runAction('stop')}
            disabled={!stopAction.allowed}
            reason={stopAction.reason}
            pending={pendingAction === 'stop'}
            pendingLabel={actionPendingLabel('stop')}
            icon={<Square size={14} strokeWidth={1.75} aria-hidden="true" />}
          >
            {t('service.stop')}
          </ActionButton>
          <ActionButton
            onClick={() => void runAction('restart')}
            disabled={!restartAction.allowed}
            reason={restartAction.reason}
            pending={pendingAction === 'restart'}
            pendingLabel={actionPendingLabel('restart')}
            icon={<RotateCw size={14} strokeWidth={1.75} aria-hidden="true" />}
          >
            {t('service.restart')}
          </ActionButton>
        </div>
        {actionError ? <InlineNotice tone="error">{actionError}</InlineNotice> : null}
        {actionDone ? <InlineNotice tone="info">{actionDone}</InlineNotice> : null}
      </header>

      <Section title={t('service.currentSessionTitle')}>
        {detail.currentSession ? (
          <KeyValueList items={sessionItems(detail.currentSession)} />
        ) : (
          <div className="pm-page__state" data-state="empty">
            <p className="pm-page__text">{t('service.currentSessionEmpty')}</p>
          </div>
        )}
      </Section>

      {recoveryVisible ? (
        <Section title={t('service.recoveryTitle')}>
          <KeyValueList items={recoveryItems} />
          {detail.state === 'waiting_restart' ? (
            <p className="pm-page__stateText">{t('service.waitingRestartHint')}</p>
          ) : null}
        </Section>
      ) : null}

      {detail.readyLinks.length > 0 ? (
        <Section title={t('service.readyLinks')}>
          <ul className="pm-list">
            {detail.readyLinks.map((link, index) => (
              <li key={`${link.url}-${index}`} className="pm-list__row pm-row pm-row--wrap">
                <span className="pm-card__subtitle">{link.label}</span>
                <Mono>{link.url}</Mono>
                <CopyButton value={link.url} label={t('service.copyAddress')} />
                <a
                  className="pm-button pm-button--secondary pm-button--sm"
                  href={link.url}
                  target="_blank"
                  rel="noopener noreferrer"
                  aria-label={t('service.openLink', { label: link.label })}
                >
                  <ExternalLink size={14} strokeWidth={1.75} aria-hidden="true" />
                  <span>{t('service.openWeb')}</span>
                </a>
              </li>
            ))}
          </ul>
        </Section>
      ) : null}

      <Section title={t('service.recentSessionsTitle')}>
        {recentSessions.length === 0 && fallbackSession === null ? (
          <div className="pm-page__state" data-state="empty">
            <p className="pm-page__text">{t('service.recentSessionsEmpty')}</p>
          </div>
        ) : recentSessions.length === 0 && fallbackSession ? (
          <div className="pm-card">
            <div className="pm-section__head">
              <h3 className="pm-card__title">{t('service.lastSessionTitle')}</h3>
              <StatusBadge
                label={serviceStateLabel(fallbackSession.state)}
                tone={serviceStateTone(fallbackSession.state)}
              />
            </div>
            <KeyValueList items={sessionItems(fallbackSession)} />
          </div>
        ) : (
          <ul className="pm-list">
            {recentSessions.map((session) => (
              <li key={session.sessionId} className="pm-list__row pm-stack pm-stack--tight">
                <div className="pm-row pm-row--wrap">
                  <StatusBadge
                    label={serviceStateLabel(session.state)}
                    tone={serviceStateTone(session.state)}
                  />
                </div>
                <KeyValueList items={sessionItems(session)} />
              </li>
            ))}
          </ul>
        )}
      </Section>

      <Section title={t('service.policyTitle')}>
        <KeyValueList items={policyItems} />
      </Section>

      <Section title={t('service.notWiredTitle')}>
        <p className="pm-page__text">{t('service.notWiredBody')}</p>
      </Section>
    </div>
  )
}
