/**
 * 服务详情页（doc/04 §4.4，当前纵切范围）：
 * - 页头：服务状态、运行时长、主访问地址与复制/打开、启动/停止/重新启动。
 * - 启停重启严格按 `allowedActions` 启用，禁用时保留按钮并给出原因；
 *   操作受理与否都重新调用 `getServiceDetail` 取权威状态，不把“已受理”显示为“已就绪”。
 * - 当前会话、自动恢复、就绪地址与历史会话均来自服务详情读模型与真实历史 IPC。
 * - 历史会话：游标分页、按需读取会话详情与结构化事件；无历史时回退展示上次会话。
 * - 日志：受管日志面板查看当前会话或历史会话的真实日志（stdout / stderr 筛选、
 *   向前加载更早、刷新尾部、缺失与截断说明），不接受任意文件路径。
 * - 策略：可编辑随客户端启动、就绪超时、独立的自动重启开关、最大重启次数、重启退避、
 *   稳定重置窗口与停止宽限期；保存经真实 IPC 并回读权威详情，不触发启停，修改在下次
 *   启动或重启服务（自启在下次打开客户端）时生效。
 * - AI 网关访问策略、协议诊断、取消自动恢复等尚未接入，页面明确说明。
 */
import { useCallback, useEffect, useRef, useState } from 'react'
import { ExternalLink, Play, RotateCw, Square } from 'lucide-react'

import type { ServiceDetail } from '@/api/client'
import { formatDateTime, isoTitle, t } from '@/i18n'

import { describeFailure } from '@/shared/ui/errors'
import {
  actionAvailability,
  serviceStateLabel,
  serviceStateTone,
} from '@/shared/ui/labels'
import { ManagedLogPanel } from '@/shared/ui/ManagedLog'
import { openExternalUrl } from '@/shared/ui/openExternal'
import type { PagesPort } from '@/shared/ui/port'
import { ServicePolicyEditor } from './ServicePolicyEditor'
import { serviceSessionItems, ServiceSessionHistory } from './ServiceHistory'
import { formatCountdown, formatElapsed } from '@/shared/ui/time'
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
} from '@/shared/ui/ui'
import { useNow } from '@/shared/ui/useNow'
import { usePageResource } from '@/shared/ui/usePageResource'
import { PluginDetailExtensions } from '@/features/plugins/PluginDetailExtensions'

export interface ServicePageProps {
  port: PagesPort
  registrationId: string
  refreshToken: number
}

type ServiceActionName = 'start' | 'stop' | 'restart'

function serviceRevision(detail: ServiceDetail): number {
  return detail.revision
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

  const [logSessionId, setLogSessionId] = useState<string | null>(null)
  const [historyNonce, setHistoryNonce] = useState(0)

  // 点击「查看日志」后：平滑滚动定位到页底日志区，短暂高亮日志面板标题，
  // 并把焦点移到日志区标题，方便键盘与读屏用户感知定位结果。
  const logSectionRef = useRef<HTMLElement | null>(null)
  const logHeadingRef = useRef<HTMLHeadingElement | null>(null)
  const pendingLogScrollRef = useRef(false)
  const [logHighlight, setLogHighlight] = useState(false)

  const handleSelectLog = useCallback((sessionId: string) => {
    pendingLogScrollRef.current = true
    setLogSessionId(sessionId)
  }, [])

  useEffect(() => {
    if (logSessionId === null || !pendingLogScrollRef.current) return undefined
    pendingLogScrollRef.current = false
    logSectionRef.current?.scrollIntoView({ behavior: 'smooth', block: 'start' })
    setLogHighlight(true)
    logHeadingRef.current?.focus()
    const timer = window.setTimeout(() => setLogHighlight(false), 1500)
    return () => {
      window.clearTimeout(timer)
    }
  }, [logSessionId])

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
      setHistoryNonce((value) => value + 1)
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

  const currentSession = detail.currentSession
  const fallbackSession = detail.recentSessions[0] ?? detail.lastSession
  const readyUrl = detail.readyUrl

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
          {readyUrl ? (
            <div className="pm-row pm-row--wrap">
              <Mono>{readyUrl}</Mono>
              <CopyButton value={readyUrl} label={t('service.copyAddress')} />
              <button
                type="button"
                role="link"
                className="pm-button pm-button--secondary"
                onClick={() => void openExternalUrl(readyUrl)}
              >
                <ExternalLink size={14} strokeWidth={1.75} aria-hidden="true" />
                <span>{t('service.openWeb')}</span>
              </button>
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

      <PluginDetailExtensions targetRegistrationId={registrationId} targetKind="service" />

      <Section title={t('service.currentSessionTitle')}>
        {currentSession ? (
          <div className="pm-stack">
            <KeyValueList items={serviceSessionItems(currentSession)} />
            <div className="pm-page__actions">
              <ActionButton size="sm" onClick={() => handleSelectLog(currentSession.sessionId)}>
                {t('history.viewLog')}
              </ActionButton>
            </div>
          </div>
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
                <button
                  type="button"
                  role="link"
                  className="pm-button pm-button--secondary pm-button--sm"
                  onClick={() => void openExternalUrl(link.url)}
                  aria-label={t('service.openLink', { label: link.label })}
                >
                  <ExternalLink size={14} strokeWidth={1.75} aria-hidden="true" />
                  <span>{t('service.openWeb')}</span>
                </button>
              </li>
            ))}
          </ul>
        </Section>
      ) : null}

      <ServiceSessionHistory
        port={port}
        registrationId={registrationId}
        reloadToken={refreshToken + historyNonce}
        fallbackSession={fallbackSession}
        onSelectLog={handleSelectLog}
      />

      <section
        ref={logSectionRef}
        className="pm-section"
        aria-label={t('service.logTitle')}
        data-highlight={logHighlight ? 'log' : undefined}
      >
        <div className="pm-section__head">
          <h2
            ref={logHeadingRef}
            className="pm-page__sectionTitle"
            tabIndex={-1}
          >
            {t('service.logTitle')}
          </h2>
        </div>
        {logSessionId ? (
          <div className="pm-stack">
            <p className="pm-meta">{t('logPanel.currentSession', { sessionId: logSessionId })}</p>
            <ManagedLogPanel
              key={logSessionId}
              port={port}
              source={{ kind: 'service', sessionId: logSessionId }}
            />
          </div>
        ) : (
          <div className="pm-page__state" data-state="empty">
            <p className="pm-page__text">{t('logPanel.noSelectionService')}</p>
          </div>
        )}
      </section>

      {!detail.available || !detail.trusted ? (
        <InlineNotice tone="warning">{t('service.policy.lockedHint')}</InlineNotice>
      ) : null}

      <Section title={t('service.policyTitle')}>
        <ServicePolicyEditor
          port={port}
          registrationId={registrationId}
          policy={detail.policy}
          onChanged={resource.reload}
        />
      </Section>

      <Section title={t('protocol.title')}>
        <p className="pm-page__text">{t('protocol.serviceNotWiredBody')}</p>
      </Section>

      <Section title={t('service.notWiredTitle')}>
        <p className="pm-page__text">{t('service.notWiredBody')}</p>
      </Section>
    </div>
  )
}
