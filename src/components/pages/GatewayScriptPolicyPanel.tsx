/**
 * AI 网关 · 脚本 AI 策略（doc/01 §6.11、doc/04 §4.7/§4.10）。
 *
 * 按登记项读取/保存 ScriptAiPolicy；默认模型必须属于允许列表，启用时至少允许
 * 一个逻辑模型；所有写入经真实 IPC，成功后重新读取该登记项策略。
 */
import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from 'react'

import type { ScriptAiPolicy } from '@/api/client'
import { describeFailure } from '@/components/pages/errors'
import type { PagesPort } from '@/components/pages/port'
import {
  ActionButton,
  InlineNotice,
  LoadingState,
} from '@/components/pages/ui'
import { formatDateTime, t } from '@/i18n'

import {
  buildScriptAiPolicy,
  scriptPolicyToForm,
  type QuotaFormErrors,
  type QuotaFormState,
  type RegistrationOption,
  type ScriptAiPolicyFormState,
} from './gatewayModel'

interface Notice {
  tone: 'success' | 'warning' | 'error'
  message: string
}

export interface GatewayScriptPolicyPanelProps {
  port: PagesPort
  registrations: readonly RegistrationOption[]
  aliases: readonly string[]
}

function updateQuota(
  form: ScriptAiPolicyFormState,
  patch: Partial<QuotaFormState>,
): ScriptAiPolicyFormState {
  return { ...form, quota: { ...form.quota, ...patch } }
}

export function GatewayScriptPolicyPanel({
  port,
  registrations,
  aliases,
}: GatewayScriptPolicyPanelProps) {
  const firstRegistration = registrations[0]?.id ?? ''
  const [selectedId, setSelectedId] = useState(firstRegistration)
  const [manualId, setManualId] = useState('')
  const [policy, setPolicy] = useState<ScriptAiPolicy | null>(null)
  const [form, setForm] = useState<ScriptAiPolicyFormState>(() => scriptPolicyToForm(null))
  const [fieldErrors, setFieldErrors] = useState<QuotaFormErrors>({})
  const [notice, setNotice] = useState<Notice | null>(null)
  const [loading, setLoading] = useState(Boolean(firstRegistration))
  const [loadError, setLoadError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [deleting, setDeleting] = useState(false)

  const requestRef = useRef(0)
  const savingRef = useRef(false)
  const deletingRef = useRef(false)

  useEffect(() => {
    if (!selectedId && firstRegistration) setSelectedId(firstRegistration)
  }, [firstRegistration, selectedId])

  const loadPolicy = useCallback(
    async (registrationId: string) => {
      const request = ++requestRef.current
      const id = registrationId.trim()
      if (!id) {
        setPolicy(null)
        setForm(scriptPolicyToForm(null))
        setLoading(false)
        setLoadError(null)
        return
      }
      setLoading(true)
      setLoadError(null)
      setNotice(null)
      try {
        const loaded = await port.getScriptAiPolicy(id)
        if (request !== requestRef.current) return
        setPolicy(loaded)
        setForm(scriptPolicyToForm(loaded))
        setFieldErrors({})
      } catch (cause) {
        if (request !== requestRef.current) return
        setPolicy(null)
        setLoadError(describeFailure(cause).message)
      } finally {
        if (request === requestRef.current) setLoading(false)
      }
    },
    [port],
  )

  useEffect(() => {
    if (selectedId) void loadPolicy(selectedId)
    return () => {
      requestRef.current += 1
    }
  }, [selectedId, loadPolicy])

  const availableAliases = useMemo(() => {
    const set = new Set<string>(aliases)
    for (const model of form.quota.allowedModels) set.add(model)
    return [...set]
  }, [aliases, form.quota.allowedModels])

  const toggleAllowed = (alias: string, checked: boolean) => {
    const current = form.quota.allowedModels
    const next = checked
      ? current.includes(alias)
        ? current
        : [...current, alias]
      : current.filter((item) => item !== alias)
    const defaultModel = next.includes(form.quota.defaultModel) ? form.quota.defaultModel : ''
    setForm((previous) => updateQuota(previous, { allowedModels: next, defaultModel }))
    setFieldErrors({})
    setNotice(null)
  }

  const handleSave = async () => {
    if (savingRef.current || !selectedId) return
    const result = buildScriptAiPolicy(selectedId, form)
    if (!result.ok) {
      setFieldErrors(result.errors)
      setNotice(null)
      return
    }
    savingRef.current = true
    setSaving(true)
    setNotice(null)
    setFieldErrors({})
    const registrationId = selectedId
    try {
      const saved = await port.saveScriptAiPolicy(result.policy)
      setPolicy(saved)
      setForm(scriptPolicyToForm(saved))
      try {
        const latest = await port.getScriptAiPolicy(registrationId)
        setPolicy(latest)
        setForm(scriptPolicyToForm(latest))
        setNotice({ tone: 'success', message: t('gateway.policies.saved') })
      } catch (cause) {
        setNotice({
          tone: 'warning',
          message: t('gateway.policies.reloadError', {
            message: describeFailure(cause).message,
          }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('gateway.policies.saveError', { message: describeFailure(cause).message }),
      })
    } finally {
      savingRef.current = false
      setSaving(false)
    }
  }

  const handleDelete = async () => {
    if (deletingRef.current || !selectedId) return
    deletingRef.current = true
    setDeleting(true)
    setNotice(null)
    try {
      await port.deleteScriptAiPolicy(selectedId)
      await loadPolicy(selectedId)
      setNotice({ tone: 'success', message: t('gateway.policies.deletedDone') })
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('gateway.policies.deleteError', {
          message: describeFailure(cause).message,
        }),
      })
    } finally {
      deletingRef.current = false
      setDeleting(false)
    }
  }

  const fieldError = (key: keyof QuotaFormErrors) => {
    const message = fieldErrors[key]
    if (!message) return null
    return (
      <p className="pm-field__error" id={`pm-gateway-policy-${key}-error`} role="alert">
        {message}
      </p>
    )
  }

  const describedBy = (key: keyof QuotaFormErrors): string | undefined =>
    fieldErrors[key] ? `pm-gateway-policy-${key}-error` : undefined

  const manualSubmit = () => {
    const id = manualId.trim()
    if (!id) return
    setSelectedId(id)
    if (id === selectedId) void loadPolicy(id)
  }

  return (
    <section
      className="pm-card pm-stack pm-gateway-panel"
      aria-labelledby="pm-gateway-policies-title"
    >
      <div className="pm-gateway-panel__heading">
        <h3 id="pm-gateway-policies-title" className="pm-page__sectionTitle">
          {t('gateway.policies.title')}
        </h3>
        <p className="pm-page__text">{t('gateway.policies.lead')}</p>
      </div>

      {registrations.length > 0 ? (
        <div className="pm-field">
          <label className="pm-field__label" htmlFor="pm-gateway-policy-registration">
            {t('gateway.policies.selectLabel')}
          </label>
          <select
            id="pm-gateway-policy-registration"
            className="pm-select"
            value={selectedId}
            disabled={saving || deleting}
            onChange={(event) => {
              setFieldErrors({})
              setSelectedId(event.target.value)
            }}
          >
            {registrations.map((registration) => (
              <option key={registration.id} value={registration.id}>
                {registration.name}（{registration.id}）
              </option>
            ))}
          </select>
        </div>
      ) : (
        <div className="pm-stack pm-stack--tight">
          <p className="pm-field__hint">{t('gateway.policies.emptyRegistrations')}</p>
          <div className="pm-row pm-row--wrap">
            <div className="pm-field">
              <label className="pm-field__label" htmlFor="pm-gateway-policy-manual">
                {t('gateway.policies.manualLabel')}
              </label>
              <input
                id="pm-gateway-policy-manual"
                className="pm-input"
                type="text"
                value={manualId}
                placeholder={t('gateway.policies.manualPlaceholder')}
                autoComplete="off"
                disabled={saving || deleting}
                onChange={(event) => setManualId(event.target.value)}
              />
            </div>
            <ActionButton onClick={manualSubmit} disabled={saving || deleting || !manualId.trim()}>
              {t('gateway.policies.manualLoad')}
            </ActionButton>
          </div>
        </div>
      )}

      {notice ? (
        <InlineNotice tone={notice.tone} role={notice.tone === 'error' ? 'alert' : 'status'}>
          {notice.message}
        </InlineNotice>
      ) : null}

      {loading ? <LoadingState label={t('gateway.policies.loading')} /> : null}

      {loadError && !loading ? (
        <div className="pm-stack pm-stack--tight">
          <InlineNotice tone="error">
            {t('gateway.policies.loadError', { message: loadError })}
          </InlineNotice>
          <div className="pm-page__actions">
            <ActionButton size="sm" onClick={() => void loadPolicy(selectedId)}>
              {t('gateway.policies.retry')}
            </ActionButton>
          </div>
        </div>
      ) : null}

      {!loading && !loadError && selectedId ? (
        <>
          {policy ? (
            <p className="pm-meta">
              {t('gateway.policies.updatedAt', {
                time: formatDateTime(policy.updatedAt),
              })}
            </p>
          ) : (
            <p className="pm-page__stateText">{t('gateway.policies.none')}</p>
          )}

          <form
            className="pm-stack pm-gateway-form"
            aria-label={t('gateway.policies.title')}
            onSubmit={(event: FormEvent) => {
              event.preventDefault()
              void handleSave()
            }}
            noValidate
          >
            <label className="pm-check">
              <input
                type="checkbox"
                className="pm-radio"
                checked={form.enabled}
                disabled={saving || deleting}
                onChange={(event) => {
                  setForm((previous) => ({ ...previous, enabled: event.target.checked }))
                  setFieldErrors({})
                  setNotice(null)
                }}
              />
              <span>{t('gateway.policies.enabled')}</span>
            </label>
            <p className="pm-field__hint">{t('gateway.quota.policyEnabledHint')}</p>

            <div className="pm-field">
              <span className="pm-field__label">{t('gateway.quota.allowedModels')}</span>
              <p className="pm-field__hint">{t('gateway.quota.allowedModelsHint')}</p>
              {availableAliases.length === 0 ? (
                <p className="pm-field__hint">{t('gateway.quota.noAliases')}</p>
              ) : (
                <div
                  className="pm-gateway-models"
                  role="group"
                  aria-label={t('gateway.quota.allowedModels')}
                >
                  {availableAliases.map((alias) => (
                    <label key={alias} className="pm-check pm-check--inline">
                      <input
                        type="checkbox"
                        checked={form.quota.allowedModels.includes(alias)}
                        disabled={saving || deleting}
                        onChange={(event) => toggleAllowed(alias, event.target.checked)}
                      />
                      <span>{alias}</span>
                    </label>
                  ))}
                </div>
              )}
              {fieldError('allowedModels')}
            </div>

            <div className="pm-field">
              <label className="pm-field__label" htmlFor="pm-gateway-policy-default-model">
                {t('gateway.quota.defaultModel')}
              </label>
              <select
                id="pm-gateway-policy-default-model"
                className="pm-select"
                value={form.quota.defaultModel}
                disabled={saving || deleting}
                aria-invalid={fieldErrors.defaultModel ? true : undefined}
                aria-describedby={describedBy('defaultModel')}
                onChange={(event) => {
                  setForm((previous) =>
                    updateQuota(previous, { defaultModel: event.target.value }),
                  )
                  setFieldErrors({})
                  setNotice(null)
                }}
              >
                <option value="">{t('gateway.quota.defaultModelNone')}</option>
                {availableAliases
                  .filter((alias) => form.quota.allowedModels.includes(alias))
                  .map((alias) => (
                    <option key={alias} value={alias}>
                      {alias}
                    </option>
                  ))}
              </select>
              <p className="pm-field__hint">{t('gateway.quota.defaultModelHint')}</p>
              {fieldError('defaultModel')}
            </div>

            <div className="pm-gateway-form__grid">
              <div className="pm-field">
                <label className="pm-field__label" htmlFor="pm-gateway-policy-concurrent">
                  {t('gateway.quota.maxConcurrent')}
                </label>
                <input
                  id="pm-gateway-policy-concurrent"
                  className="pm-input"
                  type="number"
                  min={1}
                  max={64}
                  step={1}
                  value={form.quota.maxConcurrentStreams}
                  disabled={saving || deleting}
                  aria-invalid={fieldErrors.maxConcurrentStreams ? true : undefined}
                  aria-describedby={describedBy('maxConcurrentStreams')}
                  onChange={(event) => {
                    setForm((previous) =>
                      updateQuota(previous, { maxConcurrentStreams: event.target.value }),
                    )
                    setFieldErrors({})
                  }}
                />
                {fieldError('maxConcurrentStreams')}
              </div>
              <div className="pm-field">
                <label className="pm-field__label" htmlFor="pm-gateway-policy-rpm">
                  {t('gateway.quota.rpmLimit')}
                </label>
                <input
                  id="pm-gateway-policy-rpm"
                  className="pm-input"
                  type="number"
                  min={0}
                  step={1}
                  value={form.quota.rpmLimit}
                  disabled={saving || deleting}
                  aria-invalid={fieldErrors.rpmLimit ? true : undefined}
                  aria-describedby={describedBy('rpmLimit')}
                  onChange={(event) => {
                    setForm((previous) =>
                      updateQuota(previous, { rpmLimit: event.target.value }),
                    )
                    setFieldErrors({})
                  }}
                />
                {fieldError('rpmLimit')}
              </div>
              <div className="pm-field">
                <label className="pm-field__label" htmlFor="pm-gateway-policy-daily-requests">
                  {t('gateway.quota.dailyRequestLimit')}
                </label>
                <input
                  id="pm-gateway-policy-daily-requests"
                  className="pm-input"
                  type="number"
                  min={0}
                  step={1}
                  value={form.quota.dailyRequestLimit}
                  disabled={saving || deleting}
                  aria-invalid={fieldErrors.dailyRequestLimit ? true : undefined}
                  aria-describedby={describedBy('dailyRequestLimit')}
                  onChange={(event) => {
                    setForm((previous) =>
                      updateQuota(previous, { dailyRequestLimit: event.target.value }),
                    )
                    setFieldErrors({})
                  }}
                />
                {fieldError('dailyRequestLimit')}
              </div>
              <div className="pm-field">
                <label className="pm-field__label" htmlFor="pm-gateway-policy-daily-tokens">
                  {t('gateway.quota.dailyTokenLimit')}
                </label>
                <input
                  id="pm-gateway-policy-daily-tokens"
                  className="pm-input"
                  type="number"
                  min={0}
                  step={1}
                  value={form.quota.dailyTokenLimit}
                  disabled={saving || deleting}
                  aria-invalid={fieldErrors.dailyTokenLimit ? true : undefined}
                  aria-describedby={describedBy('dailyTokenLimit')}
                  onChange={(event) => {
                    setForm((previous) =>
                      updateQuota(previous, { dailyTokenLimit: event.target.value }),
                    )
                    setFieldErrors({})
                  }}
                />
                {fieldError('dailyTokenLimit')}
              </div>
              <div className="pm-field">
                <label className="pm-field__label" htmlFor="pm-gateway-policy-max-tokens">
                  {t('gateway.quota.maxTokensPerRequest')}
                </label>
                <input
                  id="pm-gateway-policy-max-tokens"
                  className="pm-input"
                  type="number"
                  min={1}
                  max={1000000}
                  step={1}
                  value={form.quota.maxTokensPerRequest}
                  disabled={saving || deleting}
                  aria-invalid={fieldErrors.maxTokensPerRequest ? true : undefined}
                  aria-describedby={describedBy('maxTokensPerRequest')}
                  onChange={(event) => {
                    setForm((previous) =>
                      updateQuota(previous, { maxTokensPerRequest: event.target.value }),
                    )
                    setFieldErrors({})
                  }}
                />
                {fieldError('maxTokensPerRequest')}
              </div>
            </div>
            <p className="pm-field__hint">{t('gateway.quota.rangesHint')}</p>

            <div className="pm-page__actions">
              <ActionButton
                variant="primary"
                onClick={() => void handleSave()}
                pending={saving}
                pendingLabel={t('gateway.policies.saving')}
                disabled={saving || deleting}
              >
                {t('gateway.policies.save')}
              </ActionButton>
              {policy ? (
                <ActionButton
                  variant="danger"
                  onClick={() => void handleDelete()}
                  pending={deleting}
                  pendingLabel={t('gateway.policies.deleting')}
                  disabled={saving || deleting}
                >
                  {t('gateway.policies.delete')}
                </ActionButton>
              ) : null}
            </div>
          </form>
        </>
      ) : null}
    </section>
  )
}
