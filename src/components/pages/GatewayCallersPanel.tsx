/**
 * AI 网关 · 外部调用方管理（doc/01 §6.12、doc/04 §4.10）。
 *
 * 一次性 Bearer Token 仅在创建/轮换响应中展示，关闭提示后不在界面或状态中保留；
 * 列表仅显示 tokenPrefix / hasToken。启停、轮换、吊销、删除全部经真实 IPC 并回读列表。
 */
import { useRef, useState, type FormEvent } from 'react'

import type { ExternalCallerView } from '@/api/client'
import { describeFailure } from '@/components/pages/errors'
import type { PagesPort } from '@/components/pages/port'
import {
  ActionButton,
  CopyButton,
  InlineNotice,
  LoadingState,
  StatusBadge,
} from '@/components/pages/ui'
import { formatDateTime, t } from '@/i18n'

import {
  emptyExternalCallerDraft,
  externalCallerToDraft,
  validateExternalCallerDraft,
  type ExternalCallerFieldErrors,
  type ExternalCallerFormState,
  type QuotaFormState,
  type ReloadOutcome,
} from './gatewayModel'

interface Notice {
  tone: 'success' | 'info' | 'warning' | 'error'
  message: string
}

interface CallerEditorState {
  callerId: string | null
  draft: ExternalCallerFormState
}

interface TokenDialogState {
  token: string
  title: string
}

export interface GatewayCallersPanelProps {
  port: PagesPort
  callers: readonly ExternalCallerView[]
  loading: boolean
  loaded: boolean
  error: string | null
  aliases: readonly string[]
  onReload: () => Promise<ReloadOutcome<ExternalCallerView[]>>
}

function updateQuota(
  draft: ExternalCallerFormState,
  patch: Partial<QuotaFormState>,
): ExternalCallerFormState {
  return { ...draft, quota: { ...draft.quota, ...patch } }
}

export function GatewayCallersPanel({
  port,
  callers,
  loading,
  loaded,
  error,
  aliases,
  onReload,
}: GatewayCallersPanelProps) {
  const [editor, setEditor] = useState<CallerEditorState | null>(null)
  const [fieldErrors, setFieldErrors] = useState<ExternalCallerFieldErrors>({})
  const [notice, setNotice] = useState<Notice | null>(null)
  const [saving, setSaving] = useState(false)
  const [rowBusy, setRowBusy] = useState<{
    id: string
    kind: 'toggle' | 'rotate' | 'revoke' | 'delete'
  } | null>(null)
  const [tokenDialog, setTokenDialog] = useState<TokenDialogState | null>(null)

  const savingRef = useRef(false)
  const rowLockRef = useRef<Set<string>>(new Set())

  const closeEditor = () => {
    setEditor(null)
    setFieldErrors({})
  }

  const openCreate = () => {
    setNotice(null)
    setFieldErrors({})
    setEditor({ callerId: null, draft: emptyExternalCallerDraft() })
  }

  const openEdit = (caller: ExternalCallerView) => {
    setNotice(null)
    setFieldErrors({})
    setEditor({ callerId: caller.id, draft: externalCallerToDraft(caller) })
  }

  const updateDraft = (next: ExternalCallerFormState) => {
    setEditor((previous) => (previous ? { ...previous, draft: next } : previous))
    setFieldErrors({})
    setNotice(null)
  }

  const toggleAllowed = (alias: string, checked: boolean) => {
    if (!editor) return
    const current = editor.draft.quota.allowedModels
    const next = checked
      ? current.includes(alias)
        ? current
        : [...current, alias]
      : current.filter((item) => item !== alias)
    const defaultModel = next.includes(editor.draft.quota.defaultModel)
      ? editor.draft.quota.defaultModel
      : ''
    updateDraft(updateQuota(editor.draft, { allowedModels: next, defaultModel }))
  }

  const handleSave = async () => {
    if (savingRef.current || !editor) return
    const result = validateExternalCallerDraft(editor.draft)
    if (!result.ok) {
      setFieldErrors(result.errors)
      setNotice(null)
      return
    }
    const callerId = editor.callerId
    savingRef.current = true
    setSaving(true)
    setNotice(null)
    setFieldErrors({})
    try {
      if (callerId) {
        await port.updateExternalCaller(callerId, result.input)
      } else {
        const created = await port.createExternalCaller(result.input)
        setTokenDialog({ token: created.token, title: t('gateway.callers.tokenOnceTitle') })
      }
      closeEditor()
      const reload = await onReload()
      if (reload.ok) {
        setNotice({ tone: 'success', message: t('gateway.callers.saved') })
      } else {
        setNotice({
          tone: 'warning',
          message: t('gateway.callers.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('gateway.callers.saveError', { message: describeFailure(cause).message }),
      })
    } finally {
      savingRef.current = false
      setSaving(false)
    }
  }

  const handleToggle = async (caller: ExternalCallerView) => {
    if (rowLockRef.current.has(caller.id)) return
    rowLockRef.current.add(caller.id)
    setRowBusy({ id: caller.id, kind: 'toggle' })
    setNotice(null)
    const nextEnabled = !caller.enabled
    try {
      await port.setExternalCallerEnabled(caller.id, nextEnabled)
      const reload = await onReload()
      if (reload.ok) {
        setNotice({
          tone: 'success',
          message: nextEnabled
            ? t('gateway.callers.enabledDone')
            : t('gateway.callers.disabledDone'),
        })
      } else {
        setNotice({
          tone: 'warning',
          message: t('gateway.callers.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t(nextEnabled ? 'gateway.callers.enableError' : 'gateway.callers.disableError', {
          message: describeFailure(cause).message,
        }),
      })
    } finally {
      rowLockRef.current.delete(caller.id)
      setRowBusy((current) => (current?.id === caller.id ? null : current))
    }
  }

  const handleRotate = async (caller: ExternalCallerView) => {
    if (rowLockRef.current.has(caller.id)) return
    rowLockRef.current.add(caller.id)
    setRowBusy({ id: caller.id, kind: 'rotate' })
    setNotice(null)
    try {
      const rotated = await port.rotateExternalCallerToken(caller.id)
      setTokenDialog({ token: rotated.token, title: t('gateway.callers.tokenOnceTitle') })
      const reload = await onReload()
      if (reload.ok) {
        setNotice({ tone: 'success', message: t('gateway.callers.rotatedDone') })
      } else {
        setNotice({
          tone: 'warning',
          message: t('gateway.callers.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('gateway.callers.rotateError', { message: describeFailure(cause).message }),
      })
    } finally {
      rowLockRef.current.delete(caller.id)
      setRowBusy((current) => (current?.id === caller.id ? null : current))
    }
  }

  const handleRevoke = async (caller: ExternalCallerView) => {
    if (rowLockRef.current.has(caller.id)) return
    rowLockRef.current.add(caller.id)
    setRowBusy({ id: caller.id, kind: 'revoke' })
    setNotice(null)
    try {
      await port.revokeExternalCallerToken(caller.id)
      const reload = await onReload()
      if (reload.ok) {
        setNotice({ tone: 'success', message: t('gateway.callers.revokedDone') })
      } else {
        setNotice({
          tone: 'warning',
          message: t('gateway.callers.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('gateway.callers.revokeError', { message: describeFailure(cause).message }),
      })
    } finally {
      rowLockRef.current.delete(caller.id)
      setRowBusy((current) => (current?.id === caller.id ? null : current))
    }
  }

  const handleDelete = async (caller: ExternalCallerView) => {
    if (rowLockRef.current.has(caller.id)) return
    rowLockRef.current.add(caller.id)
    setRowBusy({ id: caller.id, kind: 'delete' })
    setNotice(null)
    try {
      await port.deleteExternalCaller(caller.id)
      if (editor?.callerId === caller.id) closeEditor()
      const reload = await onReload()
      if (reload.ok) {
        setNotice({ tone: 'success', message: t('gateway.callers.deletedDone') })
      } else {
        setNotice({
          tone: 'warning',
          message: t('gateway.callers.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('gateway.callers.deleteError', { message: describeFailure(cause).message }),
      })
    } finally {
      rowLockRef.current.delete(caller.id)
      setRowBusy((current) => (current?.id === caller.id ? null : current))
    }
  }

  const fieldError = (key: keyof ExternalCallerFieldErrors) => {
    const message = fieldErrors[key]
    if (!message) return null
    return (
      <p className="pm-field__error" id={`pm-gateway-caller-${key}-error`} role="alert">
        {message}
      </p>
    )
  }

  const describedBy = (key: keyof ExternalCallerFieldErrors): string | undefined =>
    fieldErrors[key] ? `pm-gateway-caller-${key}-error` : undefined

  const renderEditor = () => {
    if (!editor) return null
    const { draft, callerId } = editor
    const editing = callerId !== null
    const title = editing
      ? t('gateway.caller.form.editTitle')
      : t('gateway.caller.form.createTitle')
    const availableAliases = [
      ...new Set([...aliases, ...draft.quota.allowedModels]),
    ]
    return (
      <form
        className="pm-card pm-card--nested pm-stack pm-gateway-form"
        aria-label={title}
        onSubmit={(event: FormEvent) => {
          event.preventDefault()
          void handleSave()
        }}
        noValidate
      >
        <h4 className="pm-card__title">{title}</h4>
        <div className="pm-gateway-form__grid">
          <div className="pm-field">
            <label className="pm-field__label" htmlFor="pm-gateway-caller-name">
              {t('gateway.caller.field.name')}
            </label>
            <input
              id="pm-gateway-caller-name"
              className="pm-input"
              type="text"
              value={draft.name}
              autoComplete="off"
              disabled={saving}
              aria-invalid={fieldErrors.name ? true : undefined}
              aria-describedby={describedBy('name')}
              onChange={(event) => updateDraft({ ...draft, name: event.target.value })}
            />
            {fieldError('name')}
          </div>
          <div className="pm-field">
            <label className="pm-field__label" htmlFor="pm-gateway-caller-control-rpm">
              {t('gateway.caller.field.controlRpm')}
            </label>
            <input
              id="pm-gateway-caller-control-rpm"
              className="pm-input"
              type="number"
              min={1}
              max={1000000}
              step={1}
              value={draft.controlRpmLimit}
              disabled={saving}
              aria-invalid={fieldErrors.controlRpmLimit ? true : undefined}
              aria-describedby={describedBy('controlRpmLimit')}
              onChange={(event) =>
                updateDraft({ ...draft, controlRpmLimit: event.target.value })
              }
            />
            {fieldError('controlRpmLimit')}
          </div>
        </div>

        <label className="pm-check">
          <input
            type="checkbox"
            className="pm-radio"
            checked={draft.enabled}
            disabled={saving}
            onChange={(event) => updateDraft({ ...draft, enabled: event.target.checked })}
          />
          <span>{t('gateway.caller.field.enabled')}</span>
        </label>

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
                    checked={draft.quota.allowedModels.includes(alias)}
                    disabled={saving}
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
          <label className="pm-field__label" htmlFor="pm-gateway-caller-default-model">
            {t('gateway.quota.defaultModel')}
          </label>
          <select
            id="pm-gateway-caller-default-model"
            className="pm-select"
            value={draft.quota.defaultModel}
            disabled={saving}
            aria-invalid={fieldErrors.defaultModel ? true : undefined}
            aria-describedby={describedBy('defaultModel')}
            onChange={(event) =>
              updateDraft(updateQuota(draft, { defaultModel: event.target.value }))
            }
          >
            <option value="">{t('gateway.quota.defaultModelNone')}</option>
            {availableAliases
              .filter((alias) => draft.quota.allowedModels.includes(alias))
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
            <label className="pm-field__label" htmlFor="pm-gateway-caller-concurrent">
              {t('gateway.quota.maxConcurrent')}
            </label>
            <input
              id="pm-gateway-caller-concurrent"
              className="pm-input"
              type="number"
              min={1}
              max={64}
              step={1}
              value={draft.quota.maxConcurrentStreams}
              disabled={saving}
              aria-invalid={fieldErrors.maxConcurrentStreams ? true : undefined}
              aria-describedby={describedBy('maxConcurrentStreams')}
              onChange={(event) =>
                updateDraft(
                  updateQuota(draft, { maxConcurrentStreams: event.target.value }),
                )
              }
            />
            {fieldError('maxConcurrentStreams')}
          </div>
          <div className="pm-field">
            <label className="pm-field__label" htmlFor="pm-gateway-caller-rpm">
              {t('gateway.quota.rpmLimit')}
            </label>
            <input
              id="pm-gateway-caller-rpm"
              className="pm-input"
              type="number"
              min={0}
              step={1}
              value={draft.quota.rpmLimit}
              disabled={saving}
              aria-invalid={fieldErrors.rpmLimit ? true : undefined}
              aria-describedby={describedBy('rpmLimit')}
              onChange={(event) =>
                updateDraft(updateQuota(draft, { rpmLimit: event.target.value }))
              }
            />
            {fieldError('rpmLimit')}
          </div>
          <div className="pm-field">
            <label className="pm-field__label" htmlFor="pm-gateway-caller-daily-requests">
              {t('gateway.quota.dailyRequestLimit')}
            </label>
            <input
              id="pm-gateway-caller-daily-requests"
              className="pm-input"
              type="number"
              min={0}
              step={1}
              value={draft.quota.dailyRequestLimit}
              disabled={saving}
              aria-invalid={fieldErrors.dailyRequestLimit ? true : undefined}
              aria-describedby={describedBy('dailyRequestLimit')}
              onChange={(event) =>
                updateDraft(updateQuota(draft, { dailyRequestLimit: event.target.value }))
              }
            />
            {fieldError('dailyRequestLimit')}
          </div>
          <div className="pm-field">
            <label className="pm-field__label" htmlFor="pm-gateway-caller-daily-tokens">
              {t('gateway.quota.dailyTokenLimit')}
            </label>
            <input
              id="pm-gateway-caller-daily-tokens"
              className="pm-input"
              type="number"
              min={0}
              step={1}
              value={draft.quota.dailyTokenLimit}
              disabled={saving}
              aria-invalid={fieldErrors.dailyTokenLimit ? true : undefined}
              aria-describedby={describedBy('dailyTokenLimit')}
              onChange={(event) =>
                updateDraft(updateQuota(draft, { dailyTokenLimit: event.target.value }))
              }
            />
            {fieldError('dailyTokenLimit')}
          </div>
          <div className="pm-field">
            <label className="pm-field__label" htmlFor="pm-gateway-caller-max-tokens">
              {t('gateway.quota.maxTokensPerRequest')}
            </label>
            <input
              id="pm-gateway-caller-max-tokens"
              className="pm-input"
              type="number"
              min={1}
              max={1000000}
              step={1}
              value={draft.quota.maxTokensPerRequest}
              disabled={saving}
              aria-invalid={fieldErrors.maxTokensPerRequest ? true : undefined}
              aria-describedby={describedBy('maxTokensPerRequest')}
              onChange={(event) =>
                updateDraft(updateQuota(draft, { maxTokensPerRequest: event.target.value }))
              }
            />
            {fieldError('maxTokensPerRequest')}
          </div>
        </div>
        <p className="pm-field__hint">{t('gateway.quota.unlimitedHint')}</p>

        <div className="pm-page__actions">
          <ActionButton
            variant="primary"
            onClick={() => void handleSave()}
            pending={saving}
            pendingLabel={t('gateway.caller.form.saving')}
            disabled={saving}
          >
            {t('gateway.caller.form.save')}
          </ActionButton>
          <ActionButton onClick={closeEditor} disabled={saving}>
            {t('gateway.caller.form.cancel')}
          </ActionButton>
        </div>
      </form>
    )
  }

  return (
    <section
      className="pm-card pm-stack pm-gateway-panel"
      aria-labelledby="pm-gateway-callers-title"
    >
      <div className="pm-section__head pm-gateway-panel__head">
        <div className="pm-gateway-panel__heading">
          <h3 id="pm-gateway-callers-title" className="pm-page__sectionTitle">
            {t('gateway.access.callersTitle')}
          </h3>
          <p className="pm-page__text">{t('gateway.access.callersLead')}</p>
        </div>
        <ActionButton
          onClick={openCreate}
          disabled={saving || (loading && !loaded)}
          pending={false}
        >
          {t('gateway.access.newCaller')}
        </ActionButton>
      </div>

      {notice ? (
        <InlineNotice tone={notice.tone} role={notice.tone === 'error' ? 'alert' : 'status'}>
          {notice.message}
        </InlineNotice>
      ) : null}

      {tokenDialog ? (
        <div
          className="pm-notice"
          data-tone="warning"
          role="dialog"
          aria-modal="true"
          aria-label={tokenDialog.title}
        >
          <strong>{tokenDialog.title}</strong>
          <p>{t('gateway.callers.tokenOnceBody')}</p>
          <code className="pm-code" aria-label={t('gateway.callers.tokenOnceLabel')}>
            {tokenDialog.token}
          </code>
          <div className="pm-page__actions">
            <CopyButton
              value={tokenDialog.token}
              label={t('gateway.callers.tokenCopy')}
              size="md"
            />
            <ActionButton variant="primary" onClick={() => setTokenDialog(null)}>
              {t('gateway.callers.tokenClose')}
            </ActionButton>
          </div>
        </div>
      ) : null}

      {loading && !loaded ? <LoadingState label={t('gateway.access.loadingCallers')} /> : null}

      {error ? (
        <div className="pm-stack pm-stack--tight">
          <InlineNotice tone="error">
            {t('gateway.access.loadErrorCallers', { message: error })}
          </InlineNotice>
          <div className="pm-page__actions">
            <ActionButton size="sm" onClick={() => void onReload()} disabled={loading}>
              {t('gateway.access.retry')}
            </ActionButton>
          </div>
        </div>
      ) : null}

      {renderEditor()}

      {loaded && !loading && !error && callers.length === 0 ? (
        <p className="pm-page__stateText">{t('gateway.access.emptyCallers')}</p>
      ) : null}

      {callers.length > 0 ? (
        <div className="pm-gateway-list">
          {callers.map((caller) => {
            const busy = rowBusy?.id === caller.id
            const unlimited = t('gateway.callers.unlimited')
            const quotaText = t('gateway.callers.quota', {
              models:
                caller.allowedModels.length > 0
                  ? caller.allowedModels.join('、')
                  : t('gateway.callers.modelsNone'),
              concurrent: caller.maxConcurrentStreams,
              rpm: caller.rpmLimit === 0 ? unlimited : caller.rpmLimit,
              requests: caller.dailyRequestLimit === 0 ? unlimited : caller.dailyRequestLimit,
              tokens: caller.dailyTokenLimit === 0 ? unlimited : caller.dailyTokenLimit,
              maxTokens: caller.maxTokensPerRequest,
            })
            return (
              <article
                key={caller.id}
                className="pm-card pm-card--nested pm-gateway-item"
                aria-label={caller.name}
              >
                <div className="pm-section__head">
                  <div className="pm-row pm-row--wrap">
                    <h4 className="pm-card__title">{caller.name}</h4>
                    <StatusBadge
                      label={
                        caller.enabled
                          ? t('gateway.callers.enabled')
                          : t('gateway.callers.disabled')
                      }
                      tone={caller.enabled ? 'success' : 'neutral'}
                    />
                    <StatusBadge
                      label={
                        caller.hasToken
                          ? t('gateway.callers.tokenSet', { prefix: caller.tokenPrefix })
                          : t('gateway.callers.tokenRevoked')
                      }
                      tone={caller.hasToken ? 'info' : 'warning'}
                    />
                    {caller.credentialsRedacted ? (
                      <StatusBadge label={t('gateway.provider.redacted')} tone="info" />
                    ) : null}
                  </div>
                </div>
                <p className="pm-meta">
                  {t('gateway.callers.controlRpm', { rpm: caller.controlRpmLimit })}
                </p>
                <p className="pm-meta">
                  {t('gateway.callers.lastActive', {
                    time: caller.lastActiveAt
                      ? formatDateTime(caller.lastActiveAt)
                      : t('gateway.callers.never'),
                  })}
                </p>
                <p className="pm-meta">{quotaText}</p>
                <div className="pm-page__actions">
                  <ActionButton
                    size="sm"
                    onClick={() => openEdit(caller)}
                    disabled={saving || busy}
                  >
                    {t('gateway.callers.edit')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    onClick={() => void handleToggle(caller)}
                    pending={busy && rowBusy?.kind === 'toggle'}
                    pendingLabel={
                      caller.enabled
                        ? t('gateway.callers.disablePending')
                        : t('gateway.callers.enablePending')
                    }
                    disabled={saving || busy}
                  >
                    {caller.enabled ? t('gateway.callers.disable') : t('gateway.callers.enable')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    onClick={() => void handleRotate(caller)}
                    pending={busy && rowBusy?.kind === 'rotate'}
                    pendingLabel={t('gateway.callers.rotating')}
                    disabled={saving || busy}
                  >
                    {t('gateway.callers.rotate')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    onClick={() => void handleRevoke(caller)}
                    pending={busy && rowBusy?.kind === 'revoke'}
                    pendingLabel={t('gateway.callers.revoking')}
                    disabled={!caller.hasToken || saving || busy}
                  >
                    {t('gateway.callers.revoke')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    variant="danger"
                    onClick={() => void handleDelete(caller)}
                    pending={busy && rowBusy?.kind === 'delete'}
                    pendingLabel={t('gateway.callers.deleting')}
                    disabled={saving || busy}
                  >
                    {t('gateway.callers.delete')}
                  </ActionButton>
                </div>
              </article>
            )
          })}
        </div>
      ) : null}
    </section>
  )
}
