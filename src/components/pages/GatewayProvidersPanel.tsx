/**
 * AI 网关 · 上游 Provider 管理（doc/01 §6.11、doc/04 §4.10）。
 *
 * API Key 只写不回显：视图仅含 hasApiKey；编辑时留空保持已存密钥、填写新值替换、
 * 显式清除发送 clearApiKey。所有写入经真实 IPC，成功后重新读取 Provider 列表。
 */
import { useRef, useState, type FormEvent } from 'react'

import type { AiProviderView, ProviderTestResult } from '@/api/client'
import { describeFailure } from '@/components/pages/errors'
import type { PagesPort } from '@/components/pages/port'
import {
  ActionButton,
  InlineNotice,
  LoadingState,
  StatusBadge,
} from '@/components/pages/ui'
import { t } from '@/i18n'

import {
  emptyProviderDraft,
  providerToDraft,
  providerToggleInput,
  validateProviderDraft,
  type ProviderFieldErrors,
  type ProviderFormState,
  type ReloadOutcome,
} from './gatewayModel'

interface Notice {
  tone: 'success' | 'info' | 'warning' | 'error'
  message: string
}

interface Feedback {
  tone: 'success' | 'warning' | 'error'
  message: string
}

interface EditorState {
  providerId: string | null
  existing: AiProviderView | null
  draft: ProviderFormState
}

export interface GatewayProvidersPanelProps {
  port: PagesPort
  providers: readonly AiProviderView[]
  loading: boolean
  loaded: boolean
  error: string | null
  onReload: () => Promise<ReloadOutcome<AiProviderView[]>>
}

function fieldId(key: string): string {
  return `pm-gateway-provider-${key.replace(/[^a-zA-Z0-9_-]/g, '-')}`
}

function testFeedback(result: ProviderTestResult): Feedback {
  if (result.ok) {
    return {
      tone: 'success',
      message: t('gateway.provider.testSuccess', {
        status: result.statusCode ?? t('common.dash'),
        latency: result.latencyMs,
      }),
    }
  }
  const reason =
    result.errorSummary && result.errorSummary.trim().length > 0
      ? result.errorSummary
      : result.statusCode !== null
        ? `HTTP ${result.statusCode}`
        : t('common.dash')
  // 摘要已包含 HTTP 状态时不再重复追加后缀。
  const status =
    result.statusCode !== null && reason !== `HTTP ${result.statusCode}`
      ? t('gateway.provider.testHttpSuffix', { status: result.statusCode })
      : ''
  return {
    tone: 'error',
    message: t('gateway.provider.testFailure', {
      reason,
      latency: result.latencyMs,
      status,
    }),
  }
}

export function GatewayProvidersPanel({
  port,
  providers,
  loading,
  loaded,
  error,
  onReload,
}: GatewayProvidersPanelProps) {
  const [editor, setEditor] = useState<EditorState | null>(null)
  const [fieldErrors, setFieldErrors] = useState<ProviderFieldErrors>({})
  const [notice, setNotice] = useState<Notice | null>(null)
  const [saving, setSaving] = useState(false)
  const [rowBusy, setRowBusy] = useState<{ id: string; kind: 'toggle' | 'delete' } | null>(null)
  const [testingIds, setTestingIds] = useState<readonly string[]>([])
  const [testResults, setTestResults] = useState<Record<string, Feedback>>({})

  const savingRef = useRef(false)
  const rowLockRef = useRef<Set<string>>(new Set())
  const testingLockRef = useRef<Set<string>>(new Set())

  const closeEditor = () => {
    setEditor(null)
    setFieldErrors({})
  }

  const openCreate = () => {
    setNotice(null)
    setFieldErrors({})
    setEditor({ providerId: null, existing: null, draft: emptyProviderDraft() })
  }

  const openEdit = (provider: AiProviderView) => {
    setNotice(null)
    setFieldErrors({})
    setEditor({
      providerId: provider.id,
      existing: provider,
      draft: providerToDraft(provider),
    })
  }

  const updateDraft = (patch: Partial<ProviderFormState>) => {
    setEditor((previous) =>
      previous ? { ...previous, draft: { ...previous.draft, ...patch } } : previous,
    )
    setFieldErrors({})
  }

  const handleSave = async () => {
    if (savingRef.current || !editor) return
    const result = validateProviderDraft(editor.draft, editor.existing)
    if (!result.ok) {
      setFieldErrors(result.errors)
      return
    }
    const providerId = editor.providerId
    savingRef.current = true
    setSaving(true)
    setNotice(null)
    setFieldErrors({})
    try {
      if (providerId) await port.updateAiProvider(providerId, result.input)
      else await port.createAiProvider(result.input)
      closeEditor()
      const reload = await onReload()
      if (reload.ok) {
        setNotice({ tone: 'success', message: t('gateway.providers.saved') })
      } else {
        setNotice({
          tone: 'warning',
          message: t('gateway.providers.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('gateway.providers.saveError', { message: describeFailure(cause).message }),
      })
    } finally {
      savingRef.current = false
      setSaving(false)
    }
  }

  const handleToggle = async (provider: AiProviderView) => {
    if (rowLockRef.current.has(provider.id)) return
    rowLockRef.current.add(provider.id)
    setRowBusy({ id: provider.id, kind: 'toggle' })
    setNotice(null)
    const nextEnabled = !provider.enabled
    try {
      await port.updateAiProvider(provider.id, providerToggleInput(provider, nextEnabled))
      const reload = await onReload()
      if (reload.ok) {
        setNotice({
          tone: 'success',
          message: nextEnabled
            ? t('gateway.providers.enabledDone')
            : t('gateway.providers.disabledDone'),
        })
      } else {
        setNotice({
          tone: 'warning',
          message: t('gateway.providers.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t(
          nextEnabled ? 'gateway.providers.enableError' : 'gateway.providers.disableError',
          { message: describeFailure(cause).message },
        ),
      })
    } finally {
      rowLockRef.current.delete(provider.id)
      setRowBusy((current) => (current?.id === provider.id ? null : current))
    }
  }

  const handleDelete = async (provider: AiProviderView) => {
    if (rowLockRef.current.has(provider.id)) return
    rowLockRef.current.add(provider.id)
    setRowBusy({ id: provider.id, kind: 'delete' })
    setNotice(null)
    try {
      await port.deleteAiProvider(provider.id)
      if (editor?.providerId === provider.id) closeEditor()
      const reload = await onReload()
      if (reload.ok) {
        setNotice({ tone: 'success', message: t('gateway.providers.deletedDone') })
      } else {
        setNotice({
          tone: 'warning',
          message: t('gateway.providers.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('gateway.providers.deleteError', { message: describeFailure(cause).message }),
      })
    } finally {
      rowLockRef.current.delete(provider.id)
      setRowBusy((current) => (current?.id === provider.id ? null : current))
    }
  }

  const handleTest = async (provider: AiProviderView) => {
    if (testingLockRef.current.has(provider.id)) return
    testingLockRef.current.add(provider.id)
    setTestingIds((current) => [...current, provider.id])
    setTestResults((current) => {
      const next = { ...current }
      delete next[provider.id]
      return next
    })
    try {
      const result = await port.testAiProvider(provider.id)
      setTestResults((current) => ({ ...current, [provider.id]: testFeedback(result) }))
    } catch (cause) {
      setTestResults((current) => ({
        ...current,
        [provider.id]: {
          tone: 'error',
          message: t('gateway.provider.testError', { message: describeFailure(cause).message }),
        },
      }))
    } finally {
      testingLockRef.current.delete(provider.id)
      setTestingIds((current) => current.filter((id) => id !== provider.id))
    }
  }

  const fieldError = (key: string) => {
    const message = fieldErrors[key]
    if (!message) return null
    return (
      <p className="pm-field__error" id={`${fieldId(key)}-error`} role="alert">
        {message}
      </p>
    )
  }

  const describedBy = (key: string): string | undefined =>
    fieldErrors[key] ? `${fieldId(key)}-error` : undefined

  const renderEditor = () => {
    if (!editor) return null
    const { draft, existing, providerId } = editor
    const editing = providerId !== null
    const title = editing
      ? t('gateway.provider.form.editTitle')
      : t('gateway.provider.form.createTitle')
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
        <div className="pm-section__head">
          <h4 className="pm-card__title">{title}</h4>
          {editing && existing?.hasApiKey ? (
            <span className="pm-meta">{t('gateway.provider.field.hasApiKey')}</span>
          ) : null}
        </div>

        <div className="pm-gateway-form__group" role="group" aria-label={t('gateway.provider.form.basicTitle')}>
          <div className="pm-gateway-form__grid">
            <div className="pm-field">
              <label className="pm-field__label" htmlFor={fieldId('name')}>
                {t('gateway.provider.field.name')}
              </label>
              <input
                id={fieldId('name')}
                className="pm-input"
                type="text"
                value={draft.name}
                autoComplete="off"
                disabled={saving}
                aria-invalid={fieldErrors.name ? true : undefined}
                aria-describedby={describedBy('name')}
                onChange={(event) => updateDraft({ name: event.target.value })}
              />
              {fieldError('name')}
            </div>
            <div className="pm-field">
              <label className="pm-field__label" htmlFor={fieldId('timeout')}>
                {t('gateway.provider.field.timeout')}
              </label>
              <input
                id={fieldId('timeout')}
                className="pm-input"
                type="number"
                min={1}
                max={300}
                step={1}
                value={draft.timeoutSeconds}
                disabled={saving}
                aria-invalid={fieldErrors.timeoutSeconds ? true : undefined}
                aria-describedby={describedBy('timeoutSeconds')}
                onChange={(event) => updateDraft({ timeoutSeconds: event.target.value })}
              />
              {fieldError('timeoutSeconds')}
            </div>
          </div>
          <div className="pm-field">
            <label className="pm-field__label" htmlFor={fieldId('baseUrl')}>
              {t('gateway.provider.field.baseUrl')}
            </label>
            <input
              id={fieldId('baseUrl')}
              className="pm-input"
              type="url"
              value={draft.baseUrl}
              placeholder="https://api.example.test/v1"
              autoComplete="off"
              spellCheck={false}
              disabled={saving}
              aria-invalid={fieldErrors.baseUrl ? true : undefined}
              aria-describedby={describedBy('baseUrl')}
              onChange={(event) => updateDraft({ baseUrl: event.target.value })}
            />
            {fieldError('baseUrl')}
          </div>
          <div className="pm-field">
            <label className="pm-field__label" htmlFor={fieldId('models')}>
              {t('gateway.provider.field.models')}
            </label>
            <textarea
              id={fieldId('models')}
              className="pm-input pm-config-json pm-gateway-textarea"
              rows={3}
              value={draft.modelsText}
              autoComplete="off"
              spellCheck={false}
              disabled={saving}
              aria-describedby={[
                fieldId('models-hint'),
                describedBy('models'),
              ]
                .filter(Boolean)
                .join(' ')}
              onChange={(event) => updateDraft({ modelsText: event.target.value })}
            />
            <p className="pm-field__hint" id={fieldId('models-hint')}>
              {t('gateway.provider.field.modelsHint')}
            </p>
            {fieldError('models')}
          </div>
          <label className="pm-check">
            <input
              type="checkbox"
              className="pm-radio"
              checked={draft.enabled}
              disabled={saving}
              onChange={(event) => updateDraft({ enabled: event.target.checked })}
            />
            <span>{t('gateway.provider.field.enabled')}</span>
          </label>
        </div>

        <div
          className="pm-gateway-form__group"
          role="group"
          aria-label={t('gateway.provider.form.credentialsTitle')}
        >
          <h5 className="pm-gateway-form__heading">
            {t('gateway.provider.form.credentialsTitle')}
          </h5>
          <p className="pm-field__hint">{t('gateway.provider.field.apiKeyHint')}</p>
          <div className="pm-field">
            <label className="pm-field__label" htmlFor={fieldId('apiKey')}>
              {t('gateway.provider.field.apiKey')}
            </label>
            <input
              id={fieldId('apiKey')}
              className="pm-input"
              type="password"
              value={draft.apiKey}
              placeholder={
                editing && existing?.hasApiKey
                  ? t('gateway.provider.field.apiKeyPlaceholderEdit')
                  : t('gateway.provider.field.apiKeyPlaceholderNew')
              }
              autoComplete="off"
              spellCheck={false}
              disabled={saving || draft.clearApiKey}
              aria-invalid={fieldErrors.apiKey ? true : undefined}
              aria-describedby={describedBy('apiKey')}
              onChange={(event) => updateDraft({ apiKey: event.target.value })}
            />
            {fieldError('apiKey')}
          </div>
          {editing && existing?.hasApiKey ? (
            <div className="pm-stack pm-stack--tight">
              <label className="pm-check">
                <input
                  type="checkbox"
                  className="pm-radio"
                  checked={draft.clearApiKey}
                  disabled={saving}
                  onChange={(event) => {
                    const checked = event.target.checked
                    updateDraft({
                      clearApiKey: checked,
                      apiKey: checked ? '' : draft.apiKey,
                    })
                  }}
                />
                <span>{t('gateway.provider.field.clearApiKey')}</span>
              </label>
              {draft.clearApiKey ? (
                <p className="pm-field__hint">{t('gateway.provider.field.clearApiKeyHint')}</p>
              ) : null}
            </div>
          ) : null}
        </div>

        <div className="pm-page__actions">
          <ActionButton
            variant="primary"
            onClick={() => void handleSave()}
            pending={saving}
            pendingLabel={t('gateway.provider.form.saving')}
            disabled={saving}
          >
            {t('gateway.provider.form.save')}
          </ActionButton>
          <ActionButton onClick={closeEditor} disabled={saving}>
            {t('gateway.provider.form.cancel')}
          </ActionButton>
        </div>
      </form>
    )
  }

  return (
    <section
      className="pm-card pm-stack pm-gateway-panel"
      aria-labelledby="pm-gateway-providers-title"
    >
      <div className="pm-section__head pm-gateway-panel__head">
        <div className="pm-gateway-panel__heading">
          <h3 id="pm-gateway-providers-title" className="pm-page__sectionTitle">
            {t('gateway.providers.title')}
          </h3>
          <p className="pm-page__text">{t('gateway.providers.lead')}</p>
        </div>
        <ActionButton
          onClick={openCreate}
          disabled={saving || (loading && !loaded)}
          pending={false}
        >
          {t('gateway.providers.new')}
        </ActionButton>
      </div>

      {notice ? (
        <InlineNotice tone={notice.tone} role={notice.tone === 'error' ? 'alert' : 'status'}>
          {notice.message}
        </InlineNotice>
      ) : null}

      {loading && !loaded ? <LoadingState label={t('gateway.providers.loading')} /> : null}

      {error ? (
        <div className="pm-stack pm-stack--tight">
          <InlineNotice tone="error">
            {t('gateway.providers.loadError', { message: error })}
          </InlineNotice>
          <div className="pm-page__actions">
            <ActionButton size="sm" onClick={() => void onReload()} disabled={loading}>
              {t('gateway.providers.retry')}
            </ActionButton>
          </div>
        </div>
      ) : null}

      {renderEditor()}

      {loaded && !loading && !error && providers.length === 0 ? (
        <p className="pm-page__stateText">{t('gateway.providers.empty')}</p>
      ) : null}

      {providers.length > 0 ? (
        <div className="pm-gateway-list">
          {providers.map((provider) => {
            const busy = rowBusy?.id === provider.id
            const testing = testingIds.includes(provider.id)
            const feedback = testResults[provider.id]
            return (
              <article
                key={provider.id}
                className="pm-card pm-card--nested pm-gateway-item"
                aria-label={provider.name}
              >
                <div className="pm-section__head">
                  <div className="pm-row pm-row--wrap">
                    <h4 className="pm-card__title">{provider.name}</h4>
                    <StatusBadge
                      label={
                        provider.enabled
                          ? t('gateway.provider.enabled')
                          : t('gateway.provider.disabled')
                      }
                      tone={provider.enabled ? 'success' : 'neutral'}
                    />
                    <StatusBadge
                      label={
                        provider.hasApiKey
                          ? t('gateway.provider.keySet')
                          : t('gateway.provider.keyMissing')
                      }
                      tone={provider.hasApiKey ? 'success' : 'neutral'}
                    />
                    {provider.credentialsRedacted ? (
                      <StatusBadge label={t('gateway.provider.redacted')} tone="info" />
                    ) : null}
                  </div>
                </div>
                <p className="pm-meta">
                  {t('gateway.provider.baseUrl', { url: provider.baseUrl })}
                </p>
                <p className="pm-meta">
                  {t('gateway.provider.timeout', { seconds: provider.timeoutSeconds })}
                </p>
                <p className="pm-meta">
                  {provider.models.length > 0
                    ? t('gateway.provider.models', { models: provider.models.join('、') })
                    : t('gateway.provider.noModels')}
                </p>
                <div className="pm-page__actions">
                  <ActionButton
                    size="sm"
                    onClick={() => openEdit(provider)}
                    disabled={saving || busy || testing}
                  >
                    {t('gateway.provider.edit')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    onClick={() => void handleToggle(provider)}
                    pending={busy && rowBusy?.kind === 'toggle'}
                    pendingLabel={
                      provider.enabled
                        ? t('gateway.provider.disablePending')
                        : t('gateway.provider.enablePending')
                    }
                    disabled={saving || busy || testing}
                  >
                    {provider.enabled
                      ? t('gateway.provider.disable')
                      : t('gateway.provider.enable')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    onClick={() => void handleTest(provider)}
                    pending={testing}
                    pendingLabel={t('gateway.provider.testing')}
                    disabled={saving || busy}
                  >
                    {t('gateway.provider.test')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    variant="danger"
                    onClick={() => void handleDelete(provider)}
                    pending={busy && rowBusy?.kind === 'delete'}
                    pendingLabel={t('gateway.provider.deleting')}
                    disabled={saving || busy || testing}
                  >
                    {t('gateway.provider.delete')}
                  </ActionButton>
                </div>
                {feedback ? (
                  <InlineNotice tone={feedback.tone}>{feedback.message}</InlineNotice>
                ) : null}
              </article>
            )
          })}
        </div>
      ) : null}
    </section>
  )
}
