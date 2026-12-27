/**
 * AI 网关 · 登记项授权矩阵（doc/01 §6.12、doc/04 §4.10）。
 *
 * 外部调用方默认无任何登记项权限；勾选即通过真实 IPC 保存整行 read/trigger/stop，
 * 失败时不保留乐观状态并原样回显错误；移除授权删除整行。
 */
import { useCallback, useEffect, useRef, useState } from 'react'

import type { CallerScriptPermission } from '@/api/client'
import { describeFailure } from '@/components/pages/errors'
import type { PagesPort } from '@/components/pages/port'
import {
  ActionButton,
  InlineNotice,
  LoadingState,
} from '@/components/pages/ui'
import { t } from '@/i18n'

import {
  buildCallerPermissionInput,
  mergePermissionRows,
  permissionFlags,
  type PermissionFlags,
  type RegistrationOption,
} from './gatewayModel'

interface Notice {
  tone: 'success' | 'warning' | 'error'
  message: string
}

export interface GatewayPermissionMatrixProps {
  port: PagesPort
  callers: readonly { id: string; name: string }[]
  registrations: readonly RegistrationOption[]
}

const CAPABILITIES: readonly { key: keyof PermissionFlags; labelKey: 'gateway.permissions.colRead' | 'gateway.permissions.colTrigger' | 'gateway.permissions.colStop' }[] = [
  { key: 'read', labelKey: 'gateway.permissions.colRead' },
  { key: 'trigger', labelKey: 'gateway.permissions.colTrigger' },
  { key: 'stop', labelKey: 'gateway.permissions.colStop' },
]

export function GatewayPermissionMatrix({
  port,
  callers,
  registrations,
}: GatewayPermissionMatrixProps) {
  const [selectedCallerId, setSelectedCallerId] = useState(callers[0]?.id ?? '')
  const [permissions, setPermissions] = useState<CallerScriptPermission[]>([])
  const [loading, setLoading] = useState(false)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [notice, setNotice] = useState<Notice | null>(null)
  const [busyRegistration, setBusyRegistration] = useState<string | null>(null)

  const requestRef = useRef(0)
  const busyRef = useRef<Set<string>>(new Set())

  useEffect(() => {
    if (callers.length === 0) {
      setSelectedCallerId('')
      return
    }
    if (!callers.some((caller) => caller.id === selectedCallerId)) {
      setSelectedCallerId(callers[0].id)
    }
  }, [callers, selectedCallerId])

  const loadPermissions = useCallback(
    async (callerId: string): Promise<{ ok: boolean; message?: string }> => {
      const request = ++requestRef.current
      setLoading(true)
      setLoadError(null)
      try {
        const loaded = await port.listCallerScriptPermissions('external_caller', callerId)
        if (request !== requestRef.current) return { ok: true }
        setPermissions(loaded)
        return { ok: true }
      } catch (cause) {
        const message = describeFailure(cause).message
        if (request === requestRef.current) setLoadError(message)
        return { ok: false, message }
      } finally {
        if (request === requestRef.current) setLoading(false)
      }
    },
    [port],
  )

  useEffect(() => {
    if (!selectedCallerId) {
      setPermissions([])
      setLoading(false)
      return undefined
    }
    void loadPermissions(selectedCallerId)
    return () => {
      requestRef.current += 1
    }
  }, [loadPermissions, selectedCallerId])

  const existingPermission = (registrationId: string) =>
    permissions.find((permission) => permission.registrationId === registrationId)

  const handleToggle = async (
    row: RegistrationOption,
    capability: keyof PermissionFlags,
    checked: boolean,
  ) => {
    if (!selectedCallerId || busyRef.current.has(row.id)) return
    busyRef.current.add(row.id)
    setBusyRegistration(row.id)
    setNotice(null)
    const current = permissionFlags(existingPermission(row.id))
    const next = { ...current, [capability]: checked }
    try {
      await port.setCallerScriptPermission(
        buildCallerPermissionInput(selectedCallerId, row.id, next),
      )
      const reload = await loadPermissions(selectedCallerId)
      if (reload.ok) {
        setNotice({ tone: 'success', message: t('gateway.permissions.saved') })
      } else {
        setNotice({
          tone: 'warning',
          message: t('gateway.permissions.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('gateway.permissions.saveError', { message: describeFailure(cause).message }),
      })
    } finally {
      busyRef.current.delete(row.id)
      setBusyRegistration((current) => (current === row.id ? null : current))
    }
  }

  const handleRemove = async (row: RegistrationOption) => {
    if (!selectedCallerId || busyRef.current.has(row.id)) return
    busyRef.current.add(row.id)
    setBusyRegistration(row.id)
    setNotice(null)
    try {
      await port.deleteCallerScriptPermission('external_caller', selectedCallerId, row.id)
      const reload = await loadPermissions(selectedCallerId)
      if (reload.ok) {
        setNotice({ tone: 'success', message: t('gateway.permissions.removed') })
      } else {
        setNotice({
          tone: 'warning',
          message: t('gateway.permissions.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('gateway.permissions.removeError', {
          message: describeFailure(cause).message,
        }),
      })
    } finally {
      busyRef.current.delete(row.id)
      setBusyRegistration((current) => (current === row.id ? null : current))
    }
  }

  const rows = mergePermissionRows(registrations, permissions)

  return (
    <section
      className="pm-card pm-stack pm-gateway-panel"
      aria-labelledby="pm-gateway-permissions-title"
    >
      <div className="pm-gateway-panel__heading">
        <h3 id="pm-gateway-permissions-title" className="pm-page__sectionTitle">
          {t('gateway.permissions.title')}
        </h3>
        <p className="pm-page__text">{t('gateway.permissions.lead')}</p>
      </div>

      {notice ? (
        <InlineNotice tone={notice.tone} role={notice.tone === 'error' ? 'alert' : 'status'}>
          {notice.message}
        </InlineNotice>
      ) : null}

      {callers.length === 0 ? (
        <p className="pm-page__stateText">{t('gateway.permissions.emptyCallers')}</p>
      ) : (
        <>
          <div className="pm-field">
            <label className="pm-field__label" htmlFor="pm-gateway-permission-caller">
              {t('gateway.permissions.selectCaller')}
            </label>
            <select
              id="pm-gateway-permission-caller"
              className="pm-select"
              value={selectedCallerId}
              disabled={loading || busyRegistration !== null}
              onChange={(event) => {
                setNotice(null)
                setLoadError(null)
                setSelectedCallerId(event.target.value)
              }}
            >
              {callers.map((caller) => (
                <option key={caller.id} value={caller.id}>
                  {caller.name}（{caller.id}）
                </option>
              ))}
            </select>
          </div>

          {loading ? <LoadingState label={t('gateway.permissions.loading')} /> : null}

          {loadError && !loading ? (
            <div className="pm-stack pm-stack--tight">
              <InlineNotice tone="error">
                {t('gateway.permissions.loadError', { message: loadError })}
              </InlineNotice>
              <div className="pm-page__actions">
                <ActionButton
                  size="sm"
                  onClick={() => void loadPermissions(selectedCallerId)}
                >
                  {t('gateway.permissions.retry')}
                </ActionButton>
              </div>
            </div>
          ) : null}

          {!loading && !loadError && registrations.length === 0 ? (
            <p className="pm-page__stateText">{t('gateway.permissions.emptyRegistrations')}</p>
          ) : null}

          {!loading && !loadError && registrations.length > 0 ? (
            <div className="pm-gateway-tableWrap">
              <table className="pm-gateway-matrix" aria-label={t('gateway.permissions.title')}>
                <thead>
                  <tr>
                    <th scope="col">{t('gateway.permissions.colRegistration')}</th>
                    {CAPABILITIES.map((capability) => (
                      <th scope="col" key={capability.key}>
                        {t(capability.labelKey)}
                      </th>
                    ))}
                    <th scope="col">{t('gateway.permissions.colActions')}</th>
                  </tr>
                </thead>
                <tbody>
                  {rows.map((row) => {
                    const flags = permissionFlags(existingPermission(row.id))
                    const hasPermission = existingPermission(row.id) !== undefined
                    const busy = busyRegistration === row.id
                    return (
                      <tr key={row.id}>
                        <th scope="row">
                          <span>{row.name}</span>{' '}
                          <span className="pm-meta">{row.id}</span>
                        </th>
                        {CAPABILITIES.map((capability) => (
                          <td key={capability.key}>
                            <input
                              type="checkbox"
                              aria-label={`${row.name} ${t(capability.labelKey)}`}
                              checked={flags[capability.key]}
                              disabled={busy || loading}
                              onChange={(event) =>
                                void handleToggle(row, capability.key, event.target.checked)
                              }
                            />
                          </td>
                        ))}
                        <td>
                          {hasPermission ? (
                            <ActionButton
                              size="sm"
                              variant="danger"
                              onClick={() => void handleRemove(row)}
                              pending={busy}
                              pendingLabel={t('gateway.permissions.removing')}
                              disabled={busy || loading}
                            >
                              {t('gateway.permissions.remove')}
                            </ActionButton>
                          ) : null}
                        </td>
                      </tr>
                    )
                  })}
                </tbody>
              </table>
            </div>
          ) : null}
        </>
      )}
    </section>
  )
}
