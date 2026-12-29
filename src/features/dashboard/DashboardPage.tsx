/**
 * 概览页（doc/04 §4.2，当前纵切范围）：
 * 摘要、当前运行（每个活动 Execution 一张卡片，可停止）、服务状态分区、
 * 插件小组件占位说明、下一批计划与最近活动（最多 10 条）。
 * 全部数据来自 `getDashboard` 读模型；全空时显示真实空态与添加入口。
 */
import { useCallback, useState } from 'react'
import { ExternalLink, Square } from 'lucide-react'

import type { DashboardSnapshot } from '@/api/client'
import type { ShellNavigationSnapshot } from '@/components/shell/contracts'
import { ROUTES, servicePath, taskPath } from '@/components/shell/router'
import { PluginDashboardWidgets } from '@/features/plugins/PluginDashboardWidgets'
import { formatDateTime, formatShortDateTime, isoTitle, t } from '@/i18n'

import { describeFailure } from '@/shared/ui/errors'
import { ExecutionFacts } from '@/shared/ui/execution'
import { openExternalUrl } from '@/shared/ui/openExternal'
import {
  DASHBOARD_SERVICE_GROUP_ORDER,
  activitySeverityLabel,
  activitySeverityTone,
  dashboardServiceGroup,
  dashboardServiceGroupLabel,
  describeSchedule,
  serviceStateLabel,
  serviceStateTone,
} from '@/shared/ui/labels'
import type { PagesPort } from '@/shared/ui/port'
import { formatCountdown } from '@/shared/ui/time'
import {
  ActionButton,
  CopyButton,
  InlineNotice,
  LoadingState,
  Mono,
  PageErrorState,
  RefreshNotice,
  Section,
  StatusBadge,
} from '@/shared/ui/ui'
import { useNow } from '@/shared/ui/useNow'
import { usePageResource } from '@/shared/ui/usePageResource'

export interface DashboardPageProps {
  port: PagesPort
  nav: ShellNavigationSnapshot | null
  navigate: (path: string) => void
  refreshToken: number
}

const RECENT_ACTIVITY_LIMIT = 10

function dashboardRevision(snapshot: DashboardSnapshot): number {
  return snapshot.revision
}

export function DashboardPage({ port, nav, navigate, refreshToken }: DashboardPageProps) {
  const load = useCallback(() => port.getDashboard(), [port])
  const resource = usePageResource(load, { refreshToken, getRevision: dashboardRevision })
  const snapshot = resource.data

  const ticking =
    snapshot !== null &&
    (snapshot.activeExecutions.length > 0 ||
      snapshot.services.some((service) => service.nextRestartAt !== null))
  const now = useNow(ticking)

  const [stoppingIds, setStoppingIds] = useState<readonly string[]>([])
  const [stopErrors, setStopErrors] = useState<Record<string, string>>({})

  if (resource.status === 'loading' && !snapshot) {
    return (
      <div className="pm-page">
        <LoadingState label={t('dashboard.loading')} />
      </div>
    )
  }

  if (!snapshot) {
    return (
      <div className="pm-page">
        <PageErrorState
          title={t('dashboard.loadErrorTitle')}
          body={t('dashboard.loadErrorBody', {
            message: resource.error ?? t('common.dash'),
          })}
          onRetry={resource.reload}
        />
      </div>
    )
  }

  const taskName = (registrationId: string): string => {
    const item = nav?.items.find(
      (candidate) => candidate.id === registrationId && candidate.kind === 'task',
    )
    return item?.name ?? registrationId
  }

  const stopExecution = async (executionId: string) => {
    if (stoppingIds.includes(executionId)) return
    setStopErrors((previous) => {
      if (!(executionId in previous)) return previous
      const next = { ...previous }
      delete next[executionId]
      return next
    })
    setStoppingIds((previous) => [...previous, executionId])
    try {
      await port.stopExecution(executionId)
      resource.reload()
    } catch (cause) {
      setStopErrors((previous) => ({
        ...previous,
        [executionId]: t('dashboard.stopError', { message: describeFailure(cause).message }),
      }))
    } finally {
      setStoppingIds((previous) => previous.filter((id) => id !== executionId))
    }
  }

  const lead = <p className="pm-page__lead">{t('dashboard.lead')}</p>

  const hasPluginCandidates = nav?.items.some((item) => item.kind === 'plugin') ?? false
  const isEmpty =
    !hasPluginCandidates &&
    snapshot.summary.activeTaskCount === 0 &&
    snapshot.summary.activeExecutionCount === 0 &&
    snapshot.summary.readyServiceCount === 0 &&
    snapshot.summary.attentionCount === 0 &&
    snapshot.summary.nextScheduledAt === null &&
    snapshot.activeExecutions.length === 0 &&
    snapshot.services.length === 0 &&
    snapshot.nextScheduled.length === 0 &&
    snapshot.recentActivity.length === 0 &&
    snapshot.dashboardWidgets.length === 0

  if (isEmpty) {
    return (
      <div className="pm-page">
        {lead}
        <div className="pm-page__state" data-state="empty">
          <h2 className="pm-page__title">{t('dashboard.emptyTitle')}</h2>
          <p className="pm-page__text">{t('dashboard.emptyBody')}</p>
          <div className="pm-page__actions">
            <ActionButton variant="primary" onClick={() => navigate(ROUTES.register)}>
              {t('dashboard.emptyAction')}
            </ActionButton>
          </div>
        </div>
      </div>
    )
  }

  const summary = snapshot.summary
  const groups = DASHBOARD_SERVICE_GROUP_ORDER.map((group) => ({
    group,
    items: snapshot.services.filter((service) => dashboardServiceGroup(service.state) === group),
  })).filter((entry) => entry.items.length > 0)
  const recent = snapshot.recentActivity.slice(0, RECENT_ACTIVITY_LIMIT)

  return (
    <div className="pm-page pm-page--wide">
      <div className="pm-page__top">
        {lead}
        <ActionButton variant="primary" onClick={() => navigate(ROUTES.register)}>
          {t('dashboard.add')}
        </ActionButton>
      </div>

      <RefreshNotice message={resource.refreshError} />

      <dl className="pm-summary-grid" aria-label={t('dashboard.summaryLabel')}>
        <div className="pm-summary">
          <dt className="pm-summary__label">{t('dashboard.summary.activeTasks')}</dt>
          <dd className="pm-summary__value pm-tabular">{summary.activeTaskCount}</dd>
        </div>
        <div className="pm-summary">
          <dt className="pm-summary__label">{t('dashboard.summary.activeExecutions')}</dt>
          <dd className="pm-summary__value pm-tabular">{summary.activeExecutionCount}</dd>
        </div>
        <div className="pm-summary">
          <dt className="pm-summary__label">{t('dashboard.summary.readyServices')}</dt>
          <dd className="pm-summary__value pm-tabular">{summary.readyServiceCount}</dd>
        </div>
        <div className="pm-summary" data-attention={summary.attentionCount > 0 ? 'true' : 'false'}>
          <dt className="pm-summary__label">{t('dashboard.summary.attention')}</dt>
          <dd className="pm-summary__value pm-tabular">{summary.attentionCount}</dd>
        </div>
        <div className="pm-summary">
          <dt className="pm-summary__label">{t('dashboard.summary.nextScheduled')}</dt>
          <dd className="pm-summary__value pm-summary__value--time pm-tabular">
            {summary.nextScheduledAt ? (
              <span title={isoTitle(summary.nextScheduledAt)}>
                {formatDateTime(summary.nextScheduledAt)}
              </span>
            ) : (
              t('dashboard.summary.noNextScheduled')
            )}
          </dd>
        </div>
      </dl>

      <Section title={t('dashboard.currentTitle')}>
        {snapshot.activeExecutions.length === 0 ? (
          <p className="pm-page__stateText">{t('dashboard.currentEmpty')}</p>
        ) : (
          snapshot.activeExecutions.map((card) => (
            <article
              key={card.executionId}
              className="pm-card"
              aria-label={t('task.executionCardLabel', { executionId: card.executionId })}
            >
              <div className="pm-section__head">
                <h3 className="pm-card__title">{taskName(card.registrationId)}</h3>
              </div>
              <ExecutionFacts card={card} now={now} showExecutionIds={false} />
              <div className="pm-page__actions">
                <ActionButton
                  size="sm"
                  onClick={() => void stopExecution(card.executionId)}
                  pending={stoppingIds.includes(card.executionId)}
                  pendingLabel={t('dashboard.stopPending')}
                  icon={<Square size={14} strokeWidth={1.75} aria-hidden="true" />}
                >
                  {t('dashboard.stopExecution')}
                </ActionButton>
                <button
                  type="button"
                  className="pm-link-button"
                  onClick={() => navigate(taskPath(card.registrationId))}
                >
                  {t('dashboard.openTask')}
                </button>
              </div>
              {stopErrors[card.executionId] ? (
                <InlineNotice tone="error">{stopErrors[card.executionId]}</InlineNotice>
              ) : null}
            </article>
          ))
        )}
      </Section>

      <Section title={t('dashboard.servicesTitle')}>
        {snapshot.services.length === 0 ? (
          <div className="pm-page__state" data-state="empty">
            <p className="pm-page__text">{t('dashboard.servicesEmpty')}</p>
            <div className="pm-page__actions">
              <ActionButton
                onClick={() => navigate(`${ROUTES.register}?kind=service`)}
              >
                {t('dashboard.addService')}
              </ActionButton>
            </div>
          </div>
        ) : (
          groups.map(({ group, items }) => (
            <div key={group} className="pm-stack pm-stack--tight">
              <h3 className="pm-card__title">
                <span>{dashboardServiceGroupLabel(group)}</span>{' '}
                <span className="pm-meta pm-tabular">{items.length}</span>
              </h3>
              <ul className="pm-list">
                {items.map((service) => {
                  const serviceReadyUrl = service.readyUrl
                  return (
                  <li key={service.registrationId} className="pm-list__row pm-row pm-row--wrap">
                    <button
                      type="button"
                      className="pm-link-button"
                      onClick={() => navigate(servicePath(service.registrationId))}
                    >
                      {service.name}
                    </button>
                    <StatusBadge
                      label={serviceStateLabel(service.state)}
                      tone={serviceStateTone(service.state)}
                    />
                    {serviceReadyUrl ? (
                      <>
                        <Mono>{serviceReadyUrl}</Mono>
                        <CopyButton
                          value={serviceReadyUrl}
                          label={t('service.copyAddress')}
                        />
                        <button
                          type="button"
                          role="link"
                          className="pm-button pm-button--secondary pm-button--sm"
                          onClick={() => void openExternalUrl(serviceReadyUrl)}
                          aria-label={t('service.openLink', { label: service.name })}
                        >
                          <ExternalLink size={14} strokeWidth={1.75} aria-hidden="true" />
                          <span>{t('service.openWeb')}</span>
                        </button>
                      </>
                    ) : null}
                    {service.nextRestartAt ? (
                      <span className="pm-meta pm-tabular" title={isoTitle(service.nextRestartAt)}>
                        {t('dashboard.serviceRestartCountdown', {
                          countdown: formatCountdown(service.nextRestartAt, now) ?? '00:00',
                        })}
                      </span>
                    ) : null}
                  </li>
                  )
                })}
              </ul>
            </div>
          ))
        )}
      </Section>

      <PluginDashboardWidgets navigation={nav} refreshToken={refreshToken} />

      <Section title={t('dashboard.scheduleTitle')}>
        {snapshot.nextScheduled.length === 0 ? (
          <p className="pm-page__stateText">{t('dashboard.scheduleEmpty')}</p>
        ) : (
          <ul className="pm-list">
            {snapshot.nextScheduled.map((schedule) => (
              <li
                key={`${schedule.registrationId}-${schedule.scheduleId}`}
                className="pm-list__row pm-row pm-row--wrap"
              >
                <button
                  type="button"
                  className="pm-link-button"
                  onClick={() => navigate(taskPath(schedule.registrationId))}
                >
                  {schedule.taskName}
                </button>
                <span className="pm-page__text">{describeSchedule(schedule.spec)}</span>
                <span className="pm-meta pm-tabular" title={isoTitle(schedule.nextOccurrenceUtc)}>
                  {schedule.nextOccurrenceUtc
                    ? t('dashboard.scheduleNext', { time: formatDateTime(schedule.nextOccurrenceUtc) })
                    : t('dashboard.summary.noNextScheduled')}
                </span>
              </li>
            ))}
          </ul>
        )}
      </Section>

      <Section
        title={t('dashboard.recentTitle')}
        actions={
          <button
            type="button"
            className="pm-link-button"
            onClick={() => navigate(ROUTES.activity)}
          >
            {t('dashboard.viewActivity')}
          </button>
        }
      >
        {recent.length === 0 ? (
          <p className="pm-page__stateText">{t('dashboard.recentEmpty')}</p>
        ) : (
          <ul className="pm-list">
            {recent.map((item) => (
              <li key={item.id} className="pm-list__row pm-activity__row">
                <StatusBadge
                  label={activitySeverityLabel(item.severity)}
                  tone={activitySeverityTone(item.severity)}
                />
                <span className="pm-activity__message">{item.message}</span>
                <span className="pm-meta pm-tabular" title={isoTitle(item.createdAt)}>
                  {formatShortDateTime(item.createdAt)}
                </span>
                {item.navigateTo ? (
                  <button
                    type="button"
                    className="pm-link-button"
                    onClick={() => navigate(item.navigateTo ?? ROUTES.activity)}
                    aria-label={t('activity.openTarget', { message: item.message })}
                  >
                    {t('activity.openTargetShort')}
                  </button>
                ) : null}
              </li>
            ))}
          </ul>
        )}
      </Section>
    </div>
  )
}
