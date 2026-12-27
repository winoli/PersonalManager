/**
 * AI 网关 · 调用审计台账（doc/01 §6.11、doc/04 §4.10）。
 *
 * 只展示后端审计元数据（时间、调用方、入口、动作/目标、上游、耗时、Token、状态码、
 * 错误码），不包含对话正文；按 id 倒序游标分页（beforeId），筛选变化会重置游标。
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'

import type {
  ExternalCallerView,
  GatewayAuditRecord,
  GatewayEntryType,
} from '@/api/client'
import { describeFailure } from '@/components/pages/errors'
import type { PagesPort } from '@/components/pages/port'
import {
  ActionButton,
  InlineNotice,
  LoadingState,
  StatusBadge,
} from '@/components/pages/ui'
import { formatDateTime, isoTitle, t } from '@/i18n'

import {
  AUDIT_PAGE_SIZE,
  auditEntryTypeLabel,
  auditPrincipalTypeLabel,
  auditStatusTone,
  auditTokensText,
  auditUpstreamText,
  buildGatewayAuditQuery,
  emptyAuditFilter,
  type AuditFilterState,
  type RegistrationOption,
} from './gatewayModel'

interface AuditError {
  kind: 'load' | 'more'
  message: string
}

export interface GatewayAuditPanelProps {
  port: PagesPort
  callers: readonly ExternalCallerView[]
  registrations: readonly RegistrationOption[]
}

const ENTRY_TYPES: readonly GatewayEntryType[] = ['ai_proxy', 'http_api', 'mcp', 'plugin_bridge']

export function GatewayAuditPanel({
  port,
  callers,
  registrations,
}: GatewayAuditPanelProps) {
  const [filter, setFilter] = useState<AuditFilterState>(emptyAuditFilter)
  const [records, setRecords] = useState<GatewayAuditRecord[]>([])
  const [loadingMode, setLoadingMode] = useState<'load' | 'more' | null>('load')
  const [error, setError] = useState<AuditError | null>(null)
  const [hasMore, setHasMore] = useState(false)

  const filterRef = useRef<AuditFilterState>(emptyAuditFilter())
  const requestRef = useRef(0)
  const loadingMoreRef = useRef(false)

  const loadAudit = useCallback(
    async (
      nextFilter: AuditFilterState,
      beforeId: number | null,
      mode: 'load' | 'more',
    ): Promise<{ ok: boolean; message?: string }> => {
      const request = ++requestRef.current
      if (mode === 'more') loadingMoreRef.current = true
      setLoadingMode(mode)
      setError(null)
      try {
        const page = await port.getGatewayAudit(
          buildGatewayAuditQuery(nextFilter, AUDIT_PAGE_SIZE, beforeId),
        )
        if (request !== requestRef.current) return { ok: true }
        if (mode === 'more') {
          setRecords((previous) => {
            const seen = new Set(previous.map((record) => record.id))
            const merged = [...previous]
            for (const record of page) {
              if (!seen.has(record.id)) {
                seen.add(record.id)
                merged.push(record)
              }
            }
            return merged
          })
        } else {
          setRecords(page)
        }
        setHasMore(page.length === AUDIT_PAGE_SIZE)
        return { ok: true }
      } catch (cause) {
        const message = describeFailure(cause).message
        if (request === requestRef.current) {
          setError({ kind: mode === 'more' ? 'more' : 'load', message })
        }
        return { ok: false, message }
      } finally {
        if (request === requestRef.current) {
          loadingMoreRef.current = false
          setLoadingMode(null)
        }
      }
    },
    [port],
  )

  useEffect(() => {
    void loadAudit(emptyAuditFilter(), null, 'load')
    return () => {
      requestRef.current += 1
    }
  }, [loadAudit])

  const changeFilter = (patch: Partial<AuditFilterState>) => {
    const next = { ...filterRef.current, ...patch }
    filterRef.current = next
    setFilter(next)
    void loadAudit(next, null, 'load')
  }

  const refresh = () => {
    void loadAudit(filterRef.current, null, 'load')
  }

  const loadMore = () => {
    if (loadingMoreRef.current || loadingMode !== null) return
    const last = records[records.length - 1]
    if (!last) return
    void loadAudit(filterRef.current, last.id, 'more')
  }

  const principalOptions = useMemo(() => {
    const seen = new Set<string>()
    const options: { id: string; label: string }[] = []
    for (const caller of callers) {
      if (seen.has(caller.id)) continue
      seen.add(caller.id)
      options.push({ id: caller.id, label: `${caller.name}（${caller.id}）` })
    }
    for (const registration of registrations) {
      if (seen.has(registration.id)) continue
      seen.add(registration.id)
      options.push({ id: registration.id, label: `${registration.name}（${registration.id}）` })
    }
    if (filter.principalId && !seen.has(filter.principalId)) {
      options.push({ id: filter.principalId, label: filter.principalId })
    }
    return options
  }, [callers, filter.principalId, registrations])

  const callerName = (principalId: string) =>
    callers.find((caller) => caller.id === principalId)?.name ?? null
  const registrationName = (registrationId: string) =>
    registrations.find((registration) => registration.id === registrationId)?.name ?? null

  const principalDisplay = (record: GatewayAuditRecord): string => {
    if (record.principalType === 'external_caller') {
      const name = callerName(record.principalId)
      return name ? `${name}（${record.principalId}）` : record.principalId
    }
    if (record.principalType === 'system') return t('gateway.principal.system')
    const name = registrationName(record.principalId)
    return name ? `${name}（${record.principalId}）` : record.principalId
  }

  const targetDisplay = (record: GatewayAuditRecord): string => {
    if (record.targetModel && record.targetModel.trim().length > 0) {
      return record.targetModel
    }
    if (record.targetRegistrationId) {
      const name = registrationName(record.targetRegistrationId)
      return name
        ? `${t('gateway.audit.targetRegistration', { id: name })}（${record.targetRegistrationId}）`
        : t('gateway.audit.targetRegistration', { id: record.targetRegistrationId })
    }
    return t('common.dash')
  }

  const filtered = filter.principalId !== '' || filter.entryType !== '' || filter.onlyErrors
  const loading = loadingMode !== null
  const refreshing = loading && records.length > 0

  return (
    <section
      className="pm-card pm-stack pm-gateway-panel"
      aria-labelledby="pm-gateway-audit-title"
    >
      <div className="pm-section__head pm-gateway-panel__head">
        <div className="pm-gateway-panel__heading">
          <h3 id="pm-gateway-audit-title" className="pm-page__sectionTitle">
            {t('gateway.audit.title')}
          </h3>
          <p className="pm-page__text">{t('gateway.audit.lead')}</p>
        </div>
        <ActionButton
          onClick={refresh}
          pending={refreshing}
          pendingLabel={t('gateway.audit.refreshing')}
          disabled={loading}
        >
          {t('gateway.audit.refresh')}
        </ActionButton>
      </div>

      <div className="pm-gateway-filters">
        <div className="pm-field">
          <label className="pm-field__label" htmlFor="pm-gateway-audit-principal">
            {t('gateway.audit.principal')}
          </label>
          <select
            id="pm-gateway-audit-principal"
            className="pm-select"
            value={filter.principalId}
            onChange={(event) => changeFilter({ principalId: event.target.value })}
          >
            <option value="">{t('gateway.audit.allPrincipals')}</option>
            {principalOptions.map((option) => (
              <option key={option.id} value={option.id}>
                {option.label}
              </option>
            ))}
          </select>
        </div>
        <div className="pm-field">
          <label className="pm-field__label" htmlFor="pm-gateway-audit-entry">
            {t('gateway.audit.entryType')}
          </label>
          <select
            id="pm-gateway-audit-entry"
            className="pm-select"
            value={filter.entryType}
            onChange={(event) =>
              changeFilter({ entryType: event.target.value as AuditFilterState['entryType'] })
            }
          >
            <option value="">{t('gateway.audit.allEntryTypes')}</option>
            {ENTRY_TYPES.map((entryType) => (
              <option key={entryType} value={entryType}>
                {auditEntryTypeLabel(entryType)}
              </option>
            ))}
          </select>
        </div>
        <label className="pm-check pm-check--inline">
          <input
            type="checkbox"
            checked={filter.onlyErrors}
            onChange={(event) => changeFilter({ onlyErrors: event.target.checked })}
          />
          <span>{t('gateway.audit.onlyErrors')}</span>
        </label>
      </div>

      {error?.kind === 'load' ? (
        <div className="pm-stack pm-stack--tight">
          <InlineNotice tone="error">
            {t('gateway.audit.loadError', { message: error.message })}
          </InlineNotice>
          {records.length === 0 ? (
            <div className="pm-page__actions">
              <ActionButton size="sm" onClick={refresh} disabled={loading}>
                {t('gateway.audit.retry')}
              </ActionButton>
            </div>
          ) : null}
        </div>
      ) : null}
      {error?.kind === 'more' ? (
        <InlineNotice tone="error">
          {t('gateway.audit.loadMoreError', { message: error.message })}
        </InlineNotice>
      ) : null}

      {loading && records.length === 0 ? (
        <LoadingState label={t('gateway.audit.loading')} />
      ) : null}

      <p className="pm-meta" aria-live="polite">
        {t('gateway.audit.count', { count: records.length })}
      </p>

      {!loading && !error && records.length === 0 ? (
        <p className="pm-page__stateText">
          {filtered ? t('gateway.audit.emptyFiltered') : t('gateway.audit.empty')}
        </p>
      ) : null}

      {records.length > 0 ? (
        <div className="pm-gateway-tableWrap">
          <table className="pm-gateway-audit-table" aria-label={t('gateway.audit.tableLabel')}>
            <thead>
              <tr>
                <th scope="col">{t('gateway.audit.colTime')}</th>
                <th scope="col">{t('gateway.audit.colPrincipal')}</th>
                <th scope="col">{t('gateway.audit.colEntry')}</th>
                <th scope="col">{t('gateway.audit.colAction')}</th>
                <th scope="col">{t('gateway.audit.colUpstream')}</th>
                <th scope="col">{t('gateway.audit.colDuration')}</th>
                <th scope="col">{t('gateway.audit.colTokens')}</th>
                <th scope="col">{t('gateway.audit.colStatus')}</th>
              </tr>
            </thead>
            <tbody>
              {records.map((record) => (
                <tr
                  key={record.id}
                  aria-label={t('gateway.audit.rowLabel', { id: record.id })}
                >
                  <td className="pm-tabular" title={isoTitle(record.createdAt)}>
                    {formatDateTime(record.createdAt)}
                  </td>
                  <td>
                    <span className="pm-meta">
                      {auditPrincipalTypeLabel(record.principalType)}
                    </span>{' '}
                    <span>{principalDisplay(record)}</span>
                  </td>
                  <td>{auditEntryTypeLabel(record.entryType)}</td>
                  <td>
                    <span className="pm-code">{record.action}</span>{' '}
                    <span>{targetDisplay(record)}</span>
                  </td>
                  <td>{auditUpstreamText(record)}</td>
                  <td className="pm-tabular">
                    {record.durationMs === null
                      ? t('common.dash')
                      : t('gateway.audit.durationValue', { duration: record.durationMs })}
                  </td>
                  <td className="pm-tabular">{auditTokensText(record)}</td>
                  <td>
                    <StatusBadge
                      label={String(record.statusCode)}
                      tone={auditStatusTone(record.statusCode)}
                    />
                    {record.errorCode ? (
                      <span className="pm-meta">
                        {t('gateway.audit.errorCode', { code: record.errorCode })}
                      </span>
                    ) : null}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : null}

      {hasMore ? (
        <div className="pm-page__actions">
          <ActionButton
            size="sm"
            onClick={loadMore}
            pending={loadingMode === 'more'}
            pendingLabel={t('gateway.audit.loadingMore')}
            disabled={loading}
          >
            {t('gateway.audit.loadMore')}
          </ActionButton>
        </div>
      ) : null}
    </section>
  )
}
