/**
 * /history/removed/:registrationId 只读归档页（doc/04 §4.9、doc/01 §6.14）：
 * - 归档快照：挂载时单次调用 `getArchivedRegistrationDetail`（P1-1 1.4），
 *   展示名称、类型、Manifest ID、版本、原始路径、移除时间与创建/更新时间；
 *   不再前端循环翻页扫描全局活动。
 * - 历史摘要：复用现有历史 IPC（请求 / 执行 / 服务会话 / 插件动作运行），
 *   只读展示；`logAvailable` 为 false 显示日志已清理，不显示加载错误。
 * - 归档原因与活动：后端返回的活动分页；`加载更多` 按 `nextCursor`
 *   续读（activityCursor），null 表示没有更多，分页失败真实报错可重试。
 * - 重新登记入口：跳转 /scripts/register，按真实归档路径预填目录。
 * - 登记项不存在或未移除（not_found）显示诚实错误态；读取失败可重试。
 * - 不显示任何运行、启动或设置操作。
 */
import { useCallback, useEffect, useRef, useState } from 'react'

import type {
  ActivityItem,
  ArchivedRegistrationDetail,
  ExecutionHistoryPage,
  PluginActionRunView,
  RegistrationKind,
  RequestHistoryPage,
  ServiceSessionHistoryPage,
} from '@/api/client'
import { formatDateTime, isoTitle, t, type MessageKey } from '@/i18n'

import { describeFailure } from '@/shared/ui/errors'
import {
  activitySeverityLabel,
  activitySeverityTone,
  executionLabel,
  executionTone,
  kindLabel,
  requestStatusLabel,
  requestStatusTone,
  serviceStateLabel,
  serviceStateTone,
} from '@/shared/ui/labels'
import { ManagedLogPanel } from '@/shared/ui/ManagedLog'
import type { PagesPort } from '@/shared/ui/port'
import {
  ActionButton,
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
import { usePageResource } from '@/shared/ui/usePageResource'

const HISTORY_LIMIT = 10
const ACTION_RUN_LIMIT = 20

interface HistoryState {
  requestHistory: RequestHistoryPage | null
  executionHistory: ExecutionHistoryPage | null
  sessionHistory: ServiceSessionHistoryPage | null
  actionRuns: PluginActionRunView[] | null
  error: string | null
}

function detailRevision(detail: ArchivedRegistrationDetail): number {
  return detail.revision
}

function timeValue(value: string | null): KeyValueItem['value'] {
  return (
    <span className="pm-tabular" title={isoTitle(value)}>
      {value ? formatDateTime(value) : t('common.dash')}
    </span>
  )
}

export interface RemovedArchivePageProps {
  port: PagesPort
  registrationId: string
  navigate: (path: string) => void
  refreshToken: number
}

export function RemovedArchivePage({
  port,
  registrationId,
  navigate,
  refreshToken,
}: RemovedArchivePageProps) {
  const notFoundRef = useRef(false)
  const load = useCallback(async (): Promise<ArchivedRegistrationDetail> => {
    notFoundRef.current = false
    try {
      return await port.getArchivedRegistrationDetail(registrationId)
    } catch (cause) {
      if (describeFailure(cause).code === 'not_found') notFoundRef.current = true
      throw cause
    }
  }, [port, registrationId])
  const resource = usePageResource(load, { refreshToken, getRevision: detailRevision })
  const detail = resource.data

  // 活动分页：首屏来自详情快照；「加载更多」以 nextCursor 续读并累加。
  const [activities, setActivities] = useState<ActivityItem[]>([])
  const [nextCursor, setNextCursor] = useState<number | null>(null)
  const [loadingMore, setLoadingMore] = useState(false)
  const [loadMoreError, setLoadMoreError] = useState<string | null>(null)

  useEffect(() => {
    if (!detail) return
    setActivities(detail.activities)
    setNextCursor(detail.nextCursor)
    setLoadMoreError(null)
  }, [detail])

  // 历史摘要：按详情里的 kind 复用现有历史 IPC（任务 / 服务 / 插件）。
  const [history, setHistory] = useState<HistoryState | null>(null)
  const [historyLoading, setHistoryLoading] = useState(false)

  useEffect(() => {
    if (!detail) return
    let alive = true
    setHistoryLoading(true)
    setHistory(null)
    void (async () => {
      let requestHistory: RequestHistoryPage | null = null
      let executionHistory: ExecutionHistoryPage | null = null
      let sessionHistory: ServiceSessionHistoryPage | null = null
      let actionRuns: PluginActionRunView[] | null = null
      const failures: string[] = []
      if (detail.kind === 'task') {
        const [requests, executions] = await Promise.allSettled([
          port.getTaskRequestHistory(registrationId, { limit: HISTORY_LIMIT }),
          port.getExecutionHistory(registrationId, { limit: HISTORY_LIMIT }),
        ])
        if (requests.status === 'fulfilled') requestHistory = requests.value
        else failures.push(describeFailure(requests.reason).message)
        if (executions.status === 'fulfilled') executionHistory = executions.value
        else failures.push(describeFailure(executions.reason).message)
      } else if (detail.kind === 'service') {
        try {
          sessionHistory = await port.getServiceSessionHistory(registrationId, {
            limit: HISTORY_LIMIT,
          })
        } catch (cause) {
          failures.push(describeFailure(cause).message)
        }
      } else if (detail.kind === 'plugin' && port.listPluginActionRuns) {
        try {
          actionRuns = await port.listPluginActionRuns(registrationId, ACTION_RUN_LIMIT)
        } catch (cause) {
          failures.push(describeFailure(cause).message)
        }
      }
      if (!alive) return
      setHistory({
        requestHistory,
        executionHistory,
        sessionHistory,
        actionRuns,
        error: failures.length > 0 ? failures.join('；') : null,
      })
      setHistoryLoading(false)
    })()
    return () => {
      alive = false
    }
  }, [detail, port, registrationId])

  const handleLoadMore = async () => {
    if (loadingMore || nextCursor === null) return
    setLoadingMore(true)
    setLoadMoreError(null)
    try {
      const page = await port.getArchivedRegistrationDetail(registrationId, nextCursor)
      setActivities((previous) => [...previous, ...page.activities])
      setNextCursor(page.nextCursor)
    } catch (cause) {
      setLoadMoreError(describeFailure(cause).message)
    } finally {
      setLoadingMore(false)
    }
  }

  const [logRunId, setLogRunId] = useState<string | null>(null)
  const [logSessionId, setLogSessionId] = useState<string | null>(null)

  if (resource.status === 'loading' && !detail) {
    return (
      <div className="pm-page">
        <LoadingState label={t('removed.loading')} />
      </div>
    )
  }

  if (!detail) {
    const notFound = resource.status === 'error' && notFoundRef.current
    return (
      <div className="pm-page">
        <PageErrorState
          title={notFound ? t('removed.notFoundTitle') : t('removed.loadErrorTitle')}
          body={
            notFound
              ? t('removed.notFoundBody', { id: registrationId })
              : t('removed.loadErrorBody', {
                  id: registrationId,
                  message: resource.error ?? t('common.dash'),
                })
          }
          onRetry={resource.reload}
        />
      </div>
    )
  }

  const snapshotItems: KeyValueItem[] = [
    {
      label: t('removed.snapshotName'),
      value: detail.name.length > 0 ? detail.name : <Mono>{registrationId}</Mono>,
    },
    { label: t('removed.snapshotKind'), value: kindLabel(detail.kind) },
    { label: t('removed.snapshotManifestId'), value: <Mono>{detail.manifestId}</Mono> },
  ]
  if (detail.version) {
    snapshotItems.push({ label: t('removed.snapshotVersion'), value: detail.version })
  }
  snapshotItems.push({
    label: t('removed.snapshotPath'),
    value: <Mono>{detail.path}</Mono>,
  })
  snapshotItems.push({ label: t('removed.snapshotRemovedAt'), value: timeValue(detail.removedAt) })
  snapshotItems.push({ label: t('removed.snapshotCreatedAt'), value: timeValue(detail.createdAt) })
  snapshotItems.push({ label: t('removed.snapshotUpdatedAt'), value: timeValue(detail.updatedAt) })
  if (detail.icon) {
    snapshotItems.push({ label: t('removed.snapshotIcon'), value: detail.icon })
  }
  if (detail.description) {
    snapshotItems.push({ label: t('removed.snapshotDescription'), value: detail.description })
  }

  const kind: RegistrationKind = detail.kind
  const registerQuery = new URLSearchParams()
  registerQuery.set('kind', kind)
  if (detail.path.length > 0) registerQuery.set('directory', detail.path)
  const registerPath = `/scripts/register?${registerQuery.toString()}`

  const historyReady = history !== null
  const executions = history?.executionHistory?.items ?? []
  const requests = history?.requestHistory?.items ?? []
  const sessions = history?.sessionHistory?.items ?? []
  const runs = history?.actionRuns ?? []
  // 请求历史里的尝试记录带有 logAvailable；执行摘要按 runId 对齐使用。
  const requestLogState = new Map<string, boolean>()
  for (const request of requests) {
    for (const attempt of request.execution?.attempts ?? []) {
      requestLogState.set(attempt.runId, attempt.logAvailable)
    }
  }

  return (
    <div className="pm-page">
      <RefreshNotice message={resource.refreshError} />

      <Section title={t('removed.snapshotTitle')}>
        <KeyValueList items={snapshotItems} />
      </Section>

      {history?.error ? <InlineNotice tone="error">{history.error}</InlineNotice> : null}
      {historyLoading ? <LoadingState label={t('removed.historyLoading')} /> : null}
      {historyReady && kind === 'task' ? (
        <Section title={t('history.requestTitle')}>
            {requests.length === 0 ? (
              <p className="pm-page__stateText">{t('history.requestsEmpty')}</p>
            ) : (
              <ul className="pm-list">
                {requests.map((item) => (
                  <li
                    key={item.requestId}
                    className="pm-list__row pm-row pm-row--wrap"
                    aria-label={t('history.requestRowLabel', { requestId: item.requestId })}
                  >
                    <Mono>{item.requestId}</Mono>
                    <StatusBadge
                      label={requestStatusLabel(item.status)}
                      tone={requestStatusTone(item.status)}
                    />
                    <span className="pm-meta pm-tabular" title={isoTitle(item.createdAt)}>
                      {formatDateTime(item.createdAt)}
                    </span>
                    {item.inputsSummary ? <Mono>{item.inputsSummary}</Mono> : null}
                  </li>
                ))}
              </ul>
            )}
        </Section>
      ) : null}
      {historyReady && kind === 'task' ? (
        <Section title={t('history.executionTitle')}>
          {executions.length === 0 ? (
            <p className="pm-page__stateText">{t('history.executionsEmpty')}</p>
          ) : (
            <ul className="pm-list">
              {executions.map((item) => {
                const logState = item.runId !== null ? requestLogState.get(item.runId) : undefined
                // 未知时仍允许打开日志面板：面板会诚实显示“日志已清理”。
                const canOpenLog = item.runId !== null && logState !== false
                return (
                  <li
                    key={item.executionId}
                    className="pm-list__row pm-stack pm-stack--tight"
                    aria-label={t('history.executionRowLabel', { executionId: item.executionId })}
                  >
                    <div className="pm-row pm-row--wrap">
                      <Mono>{item.executionId}</Mono>
                      <StatusBadge
                        label={executionLabel(item.state)}
                        tone={executionTone(item.state)}
                      />
                      <span className="pm-meta pm-tabular" title={isoTitle(item.startedAt)}>
                        {item.startedAt ? formatDateTime(item.startedAt) : t('common.dash')}
                      </span>
                      <span className="pm-meta pm-tabular">
                        {t('history.exitCode', { code: item.exitCode ?? '—' })}
                      </span>
                      {logState !== undefined ? (
                        <StatusBadge
                          label={logState ? t('history.logStateAvailable') : t('history.logStateCleared')}
                          tone={logState ? 'neutral' : 'warning'}
                        />
                      ) : null}
                    </div>
                    {item.summary ? <p className="pm-page__text">{item.summary}</p> : null}
                    {canOpenLog && item.runId ? (
                      <div className="pm-page__actions">
                        <ActionButton size="sm" onClick={() => setLogRunId(item.runId)}>
                          {t('history.viewLog')}
                        </ActionButton>
                      </div>
                    ) : null}
                  </li>
                )
              })}
            </ul>
          )}
        </Section>
      ) : null}
      {historyReady && kind === 'service' ? (
        <Section title={t('history.sessionTitle')}>
          {sessions.length === 0 ? (
            <p className="pm-page__stateText">{t('history.sessionsEmpty')}</p>
          ) : (
            <ul className="pm-list">
              {sessions.map((item) => (
                <li
                  key={item.sessionId}
                  className="pm-list__row pm-stack pm-stack--tight"
                  aria-label={t('history.sessionRowLabel', { sessionId: item.sessionId })}
                >
                  <div className="pm-row pm-row--wrap">
                    <Mono>{item.sessionId}</Mono>
                    <StatusBadge
                      label={serviceStateLabel(item.state)}
                      tone={serviceStateTone(item.state)}
                    />
                    <span className="pm-meta pm-tabular" title={isoTitle(item.startedAt)}>
                      {item.startedAt ? formatDateTime(item.startedAt) : t('common.dash')}
                    </span>
                    <StatusBadge
                      label={item.logAvailable ? t('history.logStateAvailable') : t('history.logStateCleared')}
                      tone={item.logAvailable ? 'neutral' : 'warning'}
                    />
                  </div>
                  {item.summary ? <p className="pm-page__text">{item.summary}</p> : null}
                  {item.logAvailable ? (
                    <div className="pm-page__actions">
                      <ActionButton size="sm" onClick={() => setLogSessionId(item.sessionId)}>
                        {t('history.viewLog')}
                      </ActionButton>
                    </div>
                  ) : null}
                </li>
              ))}
            </ul>
          )}
        </Section>
      ) : null}
      {historyReady && kind === 'plugin' ? (
        <Section title={t('removed.actionRunsTitle')}>
          {runs.length === 0 ? (
            <p className="pm-page__stateText">{t('plugin.manage.noRuns')}</p>
          ) : (
            <ul className="pm-list">
              {runs.map((run) => {
                const runWarnings = Array.isArray(run.result?.warnings) ? run.result.warnings.length : 0
                return (
                  <li
                    key={run.id}
                    className="pm-list__row pm-row pm-row--wrap"
                    aria-label={t('plugin.manage.runRowLabel', { runId: run.id })}
                  >
                    <Mono>{run.id}</Mono>
                    <span className="pm-meta">{run.actionId}</span>
                    <span className="pm-meta">
                      {t(`plugin.actionState.${run.state}` as MessageKey)}
                    </span>
                    {runWarnings > 0 ? (
                      <span className="pm-meta">{t('removed.runWarnings', { count: runWarnings })}</span>
                    ) : null}
                  </li>
                )
              })}
            </ul>
          )}
        </Section>
      ) : null}

      <Section title={t('task.logTitle')}>
        {logRunId ? (
          <div className="pm-stack">
            <p className="pm-meta">{t('logPanel.currentRun', { runId: logRunId })}</p>
            <ManagedLogPanel key={logRunId} port={port} source={{ kind: 'run', runId: logRunId }} />
          </div>
        ) : logSessionId ? (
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
            <p className="pm-page__text">{t('logPanel.noSelectionRun')}</p>
          </div>
        )}
      </Section>

      <Section title={t('removed.activityTitle')}>
        {activities.length === 0 ? (
          <p className="pm-page__stateText">{t('removed.activityEmpty')}</p>
        ) : (
          <ul className="pm-list">
            {activities.map((item) => (
              <li
                key={item.id}
                className="pm-list__row pm-row pm-row--wrap"
              >
                <StatusBadge
                  label={activitySeverityLabel(item.severity)}
                  tone={activitySeverityTone(item.severity)}
                />
                <span className="pm-activity__message">{item.message}</span>
                <span className="pm-meta pm-tabular" title={isoTitle(item.createdAt)}>
                  {formatDateTime(item.createdAt)}
                </span>
              </li>
            ))}
          </ul>
        )}
        {loadMoreError ? <InlineNotice tone="error">{t('removed.loadMoreError', { message: loadMoreError })}</InlineNotice> : null}
        {nextCursor !== null ? (
          <div className="pm-page__actions">
            <ActionButton
              size="sm"
              onClick={() => void handleLoadMore()}
              pending={loadingMore}
              pendingLabel={t('removed.loadingMore')}
            >
              {t('removed.loadMore')}
            </ActionButton>
          </div>
        ) : null}
      </Section>

      <Section title={t('removed.registerTitle')}>
        <p className="pm-page__text">{t('removed.registerLead')}</p>
        <div className="pm-page__actions">
          <ActionButton variant="primary" onClick={() => navigate(registerPath)}>
            {t('removed.registerAction')}
          </ActionButton>
        </div>
        {detail.path.length > 0 ? (
          <p className="pm-page__stateText">{t('removed.registerPrefilled')}</p>
        ) : null}
      </Section>
    </div>
  )
}
