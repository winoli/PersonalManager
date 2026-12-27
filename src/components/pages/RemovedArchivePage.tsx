/**
 * /history/removed/:registrationId 只读归档页（doc/04 §4.9、doc/01 §6.14）：
 * - 归档快照：从真实 `registration_archived` Activity 取显示名、类型、
 *   Manifest ID 与归档时间；版本 / 路径等需要归档快照读取命令的字段，
 *   后端尚未提供，明确说明且不显示推测数据。
 * - 历史摘要：复用现有历史 IPC（请求 / 执行 / 服务会话 / 插件动作运行），
 *   只读展示；`logAvailable` 为 false 显示日志已清理，不显示加载错误。
 * - 归档原因与活动：该登记项在全局活动中的真实记录。
 * - 重新登记入口：跳转 /scripts/register；目录可预填时预填，否则诚实说明。
 * - 不显示任何运行、启动或设置操作。
 */
import { useCallback, useState } from 'react'

import type {
  ActivityItem,
  ExecutionHistoryPage,
  PluginActionRunView,
  RegistrationKind,
  RequestHistoryPage,
  ServiceSessionHistoryPage,
} from '@/api/client'
import { formatDateTime, isoTitle, t, type MessageKey } from '@/i18n'

import { describeFailure } from './errors'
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
} from './labels'
import { ManagedLogPanel } from './ManagedLog'
import type { PagesPort } from './port'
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
} from './ui'
import { usePageResource } from './usePageResource'

const ACTIVITY_PAGE_SIZE = 100
const MAX_ACTIVITY_PAGES = 10
const HISTORY_LIMIT = 10
const ACTION_RUN_LIMIT = 20

interface RemovedArchiveData {
  archive: ActivityItem | null
  activities: ActivityItem[]
  kind: RegistrationKind | null
  requestHistory: RequestHistoryPage | null
  executionHistory: ExecutionHistoryPage | null
  sessionHistory: ServiceSessionHistoryPage | null
  actionRuns: PluginActionRunView[] | null
  historyError: string | null
}

function isRegistrationKind(value: unknown): value is RegistrationKind {
  return value === 'task' || value === 'service' || value === 'plugin'
}

function archivePayloadOf(item: ActivityItem | null): Record<string, unknown> | null {
  if (!item || typeof item.payload !== 'object' || item.payload === null) return null
  return item.payload as Record<string, unknown>
}

/** 翻页读取全局活动（包含已移除记录），收集该登记项的全部记录。 */
async function loadRelevantActivities(
  port: PagesPort,
  registrationId: string,
): Promise<{ items: ActivityItem[]; archive: ActivityItem | null }> {
  const items: ActivityItem[] = []
  let archive: ActivityItem | null = null
  let cursor: number | null = null
  for (let page = 0; page < MAX_ACTIVITY_PAGES; page += 1) {
    const result = await port.getActivityPage({
      includeRemoved: true,
      limit: ACTIVITY_PAGE_SIZE,
      ...(cursor !== null ? { beforeId: cursor } : {}),
    })
    for (const item of result.items) {
      if (item.registrationId !== registrationId && item.entityId !== registrationId) continue
      items.push(item)
      if (item.kind === 'registration_archived' && archive === null) archive = item
    }
    cursor = result.nextCursor
    if (cursor === null) break
  }
  return { items, archive }
}

async function loadArchiveData(port: PagesPort, registrationId: string): Promise<RemovedArchiveData> {
  const { items, archive } = await loadRelevantActivities(port, registrationId)

  let kind: RegistrationKind | null = null
  const payloadKind = archivePayloadOf(archive)?.kind
  if (isRegistrationKind(payloadKind)) {
    kind = payloadKind
  } else {
    for (const item of items) {
      if (isRegistrationKind(item.entityType)) {
        kind = item.entityType
        break
      }
    }
  }

  let requestHistory: RequestHistoryPage | null = null
  let executionHistory: ExecutionHistoryPage | null = null
  let sessionHistory: ServiceSessionHistoryPage | null = null
  let actionRuns: PluginActionRunView[] | null = null
  const failures: string[] = []
  if (kind === 'task') {
    const [requests, executions] = await Promise.allSettled([
      port.getTaskRequestHistory(registrationId, { limit: HISTORY_LIMIT }),
      port.getExecutionHistory(registrationId, { limit: HISTORY_LIMIT }),
    ])
    if (requests.status === 'fulfilled') requestHistory = requests.value
    else failures.push(describeFailure(requests.reason).message)
    if (executions.status === 'fulfilled') executionHistory = executions.value
    else failures.push(describeFailure(executions.reason).message)
  } else if (kind === 'service') {
    try {
      sessionHistory = await port.getServiceSessionHistory(registrationId, { limit: HISTORY_LIMIT })
    } catch (cause) {
      failures.push(describeFailure(cause).message)
    }
  } else if (kind === 'plugin') {
    if (port.listPluginActionRuns) {
      try {
        actionRuns = await port.listPluginActionRuns(registrationId, ACTION_RUN_LIMIT)
      } catch (cause) {
        failures.push(describeFailure(cause).message)
      }
    }
  }

  return {
    archive,
    activities: items,
    kind,
    requestHistory,
    executionHistory,
    sessionHistory,
    actionRuns,
    historyError: failures.length > 0 ? failures.join('；') : null,
  }
}

function archivedAt(item: ActivityItem) {
  return (
    <span className="pm-tabular" title={isoTitle(item.createdAt)}>
      {formatDateTime(item.createdAt)}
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
  const load = useCallback(
    () => loadArchiveData(port, registrationId),
    [port, registrationId],
  )
  const resource = usePageResource(load, { refreshToken })
  const data = resource.data

  const [logRunId, setLogRunId] = useState<string | null>(null)
  const [logSessionId, setLogSessionId] = useState<string | null>(null)

  if (resource.status === 'loading' && !data) {
    return (
      <div className="pm-page">
        <LoadingState label={t('removed.loading')} />
      </div>
    )
  }

  if (!data) {
    return (
      <div className="pm-page">
        <PageErrorState
          title={t('removed.loadErrorTitle')}
          body={t('removed.loadErrorBody', {
            id: registrationId,
            message: resource.error ?? t('common.dash'),
          })}
          onRetry={resource.reload}
        />
      </div>
    )
  }

  // 活动里完全没有该登记项的痕迹：诚实的“没有归档记录”空态。
  if (data.activities.length === 0) {
    return (
      <div className="pm-page">
        <div className="pm-page__state" data-state="empty">
          <h2 className="pm-page__title">{t('removed.notFoundTitle')}</h2>
          <p className="pm-page__text">{t('removed.notFoundBody', { id: registrationId })}</p>
          <div className="pm-page__actions">
            <ActionButton variant="primary" onClick={resource.reload}>
              {t('common.retry')}
            </ActionButton>
          </div>
        </div>
      </div>
    )
  }

  const payload = archivePayloadOf(data.archive)
  const snapshotItems = [
    {
      label: t('removed.snapshotName'),
      value:
        typeof payload?.name === 'string' && payload.name.length > 0 ? (
          payload.name
        ) : (
          <Mono>{registrationId}</Mono>
        ),
    },
    {
      label: t('removed.snapshotKind'),
      value: data.kind ? kindLabel(data.kind) : t('common.dash'),
    },
    {
      label: t('removed.snapshotManifestId'),
      value: typeof payload?.manifestId === 'string' ? <Mono>{payload.manifestId}</Mono> : t('common.dash'),
    },
    {
      label: t('removed.snapshotArchivedAt'),
      value: data.archive ? archivedAt(data.archive) : t('common.dash'),
    },
    {
      label: t('removed.snapshotClearKv'),
      value: payload?.clearKv === true ? t('common.yes') : t('common.no'),
    },
  ]

  const directory =
    typeof payload?.directory === 'string' && payload.directory.length > 0 ? payload.directory : null
  const registerQuery = new URLSearchParams()
  if (data.kind) registerQuery.set('kind', data.kind)
  if (directory) registerQuery.set('directory', directory)
  const registerPath = `/scripts/register${registerQuery.size > 0 ? `?${registerQuery.toString()}` : ''}`

  const executions = data.executionHistory?.items ?? []
  const requests = data.requestHistory?.items ?? []
  const sessions = data.sessionHistory?.items ?? []
  const runs = data.actionRuns ?? []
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
        {data.archive ? null : (
          <InlineNotice tone="warning">{t('removed.noArchiveActivity')}</InlineNotice>
        )}
        <p className="pm-page__stateText">{t('removed.snapshotMissing')}</p>
      </Section>

      {data.historyError ? <InlineNotice tone="error">{data.historyError}</InlineNotice> : null}
      {data.kind === null ? (
        <Section title={t('removed.historyTitle')}>
          <p className="pm-page__text">{t('removed.noArchiveActivity')}</p>
        </Section>
      ) : null}
      {data.kind === 'task' ? (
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
      {data.kind === 'task' ? (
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
      {data.kind === 'service' ? (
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
      {data.kind === 'plugin' ? (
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
        {data.activities.length === 0 ? (
          <p className="pm-page__stateText">{t('removed.activityEmpty')}</p>
        ) : (
          <ul className="pm-list">
            {data.activities.map((item) => (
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
      </Section>

      <Section title={t('removed.registerTitle')}>
        <p className="pm-page__text">{t('removed.registerLead')}</p>
        <div className="pm-page__actions">
          <ActionButton variant="primary" onClick={() => navigate(registerPath)}>
            {t('removed.registerAction')}
          </ActionButton>
        </div>
        <p className="pm-page__stateText">
          {directory ? t('removed.registerPrefilled') : t('removed.registerNote')}
        </p>
      </Section>
    </div>
  )
}
