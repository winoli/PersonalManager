/**
 * 设置页 · 通知渠道面板（doc/04 §4.7、doc/01 §6.6.1）。
 *
 * 所有写操作走真实 `PagesPort` IPC，成功后重新读取 `listNotificationChannels`；
 * 凭据输入为只写密码框：视图不含凭据明文，编辑时不回填，留空不提交 credentials，
 * 仅在填写新值（或显式清除）时才改变后端凭据。
 */
import { useRef, useState, type FormEvent } from 'react'

import type {
  NotificationChannelType,
  NotificationChannelView,
  NotificationDeliveryRecord,
  NotificationTestResult,
} from '@/api/client'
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
  CHANNEL_TYPES,
  changeChannelType,
  channelCredentialFields,
  channelParamFields,
  channelToDraft,
  channelToggleInput,
  channelTypeLabel,
  deliveryStatusLabel,
  deliveryStatusTone,
  emptyChannelDraft,
  validateChannelDraft,
  type ChannelFieldErrors,
  type ChannelFormState,
  type ReloadOutcome,
} from './notificationModel'

interface Notice {
  tone: 'success' | 'info' | 'warning' | 'error'
  message: string
}

interface Feedback {
  tone: 'success' | 'warning' | 'error'
  message: string
}

interface EditorState {
  channelId: string | null
  existing: NotificationChannelView | null
  draft: ChannelFormState
}

export interface NotificationChannelsPanelProps {
  port: PagesPort
  channels: readonly NotificationChannelView[]
  loading: boolean
  loaded: boolean
  error: string | null
  onReload: () => Promise<ReloadOutcome<NotificationChannelView[]>>
  onReloadRoutes: () => Promise<ReloadOutcome<unknown>>
  recentByChannel: Record<string, NotificationDeliveryRecord>
  onRefreshDeliveries: () => void
}

function fieldId(key: string): string {
  return `pm-notify-channel-${key.replace(/[^a-zA-Z0-9_-]/g, '-')}`
}

function testFeedback(result: NotificationTestResult): Feedback {
  const http = result.httpStatus !== null ? `，HTTP ${result.httpStatus}` : ''
  const delivery = result.deliveryId !== null ? `#${result.deliveryId}` : t('common.dash')
  if (result.ok) {
    return {
      tone: 'success',
      message: t('notify.channel.testSuccess', {
        status: deliveryStatusLabel(result.status),
        attempts: result.attempts,
        http,
        delivery,
      }),
    }
  }
  const reason =
    result.errorSummary && result.errorSummary.trim().length > 0
      ? result.errorSummary
      : deliveryStatusLabel(result.status)
  return {
    tone: 'error',
    message: t('notify.channel.testFailure', {
      reason,
      status: deliveryStatusLabel(result.status),
      attempts: result.attempts,
      http,
      delivery,
    }),
  }
}

function emptyCredentials(): ChannelFormState['credentials'] {
  return { token: '', secret: '', deviceKey: '' }
}

export function NotificationChannelsPanel({
  port,
  channels,
  loading,
  loaded,
  error,
  onReload,
  onReloadRoutes,
  recentByChannel,
  onRefreshDeliveries,
}: NotificationChannelsPanelProps) {
  const [editor, setEditor] = useState<EditorState | null>(null)
  const [fieldErrors, setFieldErrors] = useState<ChannelFieldErrors>({})
  const [notice, setNotice] = useState<Notice | null>(null)
  const [saving, setSaving] = useState(false)
  const [rowBusy, setRowBusy] = useState<{ id: string; kind: 'toggle' | 'delete' } | null>(null)
  const [testingIds, setTestingIds] = useState<readonly string[]>([])
  const [testResults, setTestResults] = useState<Record<string, Feedback>>({})

  const savingRef = useRef(false)
  const rowLockRef = useRef<Set<string>>(new Set())
  const testingLockRef = useRef<Set<string>>(new Set())

  const clearEditor = () => {
    setEditor(null)
    setFieldErrors({})
  }

  const openCreate = () => {
    setNotice(null)
    setFieldErrors({})
    setEditor({ channelId: null, existing: null, draft: emptyChannelDraft('webhook') })
  }

  const openEdit = (channel: NotificationChannelView) => {
    setNotice(null)
    setFieldErrors({})
    setEditor({
      channelId: channel.id,
      existing: channel,
      draft: channelToDraft(channel),
    })
  }

  const updateDraft = (patch: Partial<ChannelFormState>) => {
    setEditor((previous) =>
      previous ? { ...previous, draft: { ...previous.draft, ...patch } } : previous,
    )
    setFieldErrors({})
  }

  const updateParam = (key: string, value: string) => {
    setEditor((previous) =>
      previous
        ? {
            ...previous,
            draft: {
              ...previous.draft,
              params: { ...previous.draft.params, [key]: value },
            },
          }
        : previous,
    )
    setFieldErrors({})
  }

  const updateCredential = (
    key: keyof ChannelFormState['credentials'],
    value: string,
  ) => {
    setEditor((previous) =>
      previous
        ? {
            ...previous,
            draft: {
              ...previous.draft,
              credentials: { ...previous.draft.credentials, [key]: value },
            },
          }
        : previous,
    )
    setFieldErrors({})
  }

  const handleSave = async () => {
    if (savingRef.current || !editor) return
    const result = validateChannelDraft(editor.draft, editor.existing)
    if (!result.ok) {
      setFieldErrors(result.errors)
      return
    }
    const channelId = editor.channelId
    savingRef.current = true
    setSaving(true)
    setNotice(null)
    setFieldErrors({})
    try {
      const saved = channelId
        ? await port.updateNotificationChannel(channelId, result.input)
        : await port.createNotificationChannel(result.input)
      clearEditor()
      const reload = await onReload()
      if (reload.ok) {
        setNotice({ tone: 'success', message: t('notify.channels.saved') })
      } else {
        setNotice({
          tone: 'warning',
          message: t('notify.channels.reloadError', { message: reload.message ?? '' }),
        })
      }
      void saved
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('notify.channels.saveError', { message: describeFailure(cause).message }),
      })
    } finally {
      savingRef.current = false
      setSaving(false)
    }
  }

  const handleToggle = async (channel: NotificationChannelView) => {
    if (rowLockRef.current.has(channel.id)) return
    rowLockRef.current.add(channel.id)
    setRowBusy({ id: channel.id, kind: 'toggle' })
    setNotice(null)
    const nextEnabled = !channel.enabled
    try {
      await port.updateNotificationChannel(
        channel.id,
        channelToggleInput(channel, nextEnabled),
      )
      const reload = await onReload()
      if (reload.ok) {
        setNotice({
          tone: 'success',
          message: nextEnabled
            ? t('notify.channels.enabledDone')
            : t('notify.channels.disabledDone'),
        })
      } else {
        setNotice({
          tone: 'warning',
          message: t('notify.channels.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t(
          nextEnabled ? 'notify.channels.enableError' : 'notify.channels.disableError',
          { message: describeFailure(cause).message },
        ),
      })
    } finally {
      rowLockRef.current.delete(channel.id)
      setRowBusy((current) => (current?.id === channel.id ? null : current))
    }
  }

  const handleDelete = async (channel: NotificationChannelView) => {
    if (channel.builtIn) return
    if (rowLockRef.current.has(channel.id)) return
    rowLockRef.current.add(channel.id)
    setRowBusy({ id: channel.id, kind: 'delete' })
    setNotice(null)
    try {
      await port.deleteNotificationChannel(channel.id)
      if (editor?.channelId === channel.id) clearEditor()
      const [channelsReload, routesReload] = await Promise.all([onReload(), onReloadRoutes()])
      if (channelsReload.ok && routesReload.ok) {
        setNotice({ tone: 'success', message: t('notify.channels.deletedDone') })
      } else {
        setNotice({
          tone: 'warning',
          message: t('notify.channels.reloadError', {
            message: channelsReload.message ?? routesReload.message ?? '',
          }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('notify.channels.deleteError', { message: describeFailure(cause).message }),
      })
    } finally {
      rowLockRef.current.delete(channel.id)
      setRowBusy((current) => (current?.id === channel.id ? null : current))
    }
  }

  const handleTest = async (channel: NotificationChannelView) => {
    if (testingLockRef.current.has(channel.id)) return
    testingLockRef.current.add(channel.id)
    setTestingIds((current) => [...current, channel.id])
    setTestResults((current) => {
      const next = { ...current }
      delete next[channel.id]
      return next
    })
    try {
      const result = await port.testNotificationChannel(channel.id)
      setTestResults((current) => ({ ...current, [channel.id]: testFeedback(result) }))
      onRefreshDeliveries()
    } catch (cause) {
      setTestResults((current) => ({
        ...current,
        [channel.id]: {
          tone: 'error',
          message: t('notify.channel.testError', { message: describeFailure(cause).message }),
        },
      }))
    } finally {
      testingLockRef.current.delete(channel.id)
      setTestingIds((current) => current.filter((id) => id !== channel.id))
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
    const { draft, existing, channelId } = editor
    const editing = channelId !== null
    const paramFields = channelParamFields(draft.type)
    const credFields = channelCredentialFields(draft.type)
    const title = editing
      ? t('notify.channel.form.editTitle')
      : t('notify.channel.form.createTitle')
    return (
      <form
        className="pm-card pm-card--nested pm-stack pm-notify-form"
        aria-label={title}
        onSubmit={(event: FormEvent) => {
          event.preventDefault()
          void handleSave()
        }}
        noValidate
      >
        <div className="pm-section__head">
          <h4 className="pm-card__title">{title}</h4>
          <div className="pm-row pm-row--wrap">
            <span className="pm-meta">{channelTypeLabel(draft.type)}</span>
            {editing && existing?.hasCredentials ? (
              <span className="pm-meta">{t('notify.channel.field.hasStored')}</span>
            ) : null}
          </div>
        </div>

        <div className="pm-notify-form__group" role="group" aria-label={t('notify.channel.form.basicTitle')}>
          <h5 className="pm-notify-form__heading">{t('notify.channel.form.basicTitle')}</h5>
          <div className="pm-field">
            <label className="pm-field__label" htmlFor={fieldId('name')}>
              {t('notify.channel.field.name')}
            </label>
            <input
              id={fieldId('name')}
              className="pm-input"
              type="text"
              value={draft.name}
              placeholder={t('notify.channel.placeholder.name')}
              autoComplete="off"
              disabled={saving}
              aria-invalid={fieldErrors.name ? true : undefined}
              aria-describedby={describedBy('name')}
              onChange={(event) => updateDraft({ name: event.target.value })}
            />
            {fieldError('name')}
          </div>
          <div className="pm-field">
            <label className="pm-field__label" htmlFor={fieldId('type')}>
              {t('notify.channel.field.type')}
            </label>
            <select
              id={fieldId('type')}
              className="pm-select"
              value={draft.type}
              disabled={saving || editing}
              aria-describedby={editing ? fieldId('type-locked') : undefined}
              onChange={(event) =>
                setEditor((previous) =>
                  previous
                    ? {
                        ...previous,
                        draft: changeChannelType(
                          previous.draft,
                          event.target.value as NotificationChannelType,
                        ),
                      }
                    : previous,
                )
              }
            >
              {CHANNEL_TYPES.map((type) => (
                <option key={type} value={type}>
                  {channelTypeLabel(type)}
                </option>
              ))}
            </select>
            {editing ? (
              <p className="pm-field__hint" id={fieldId('type-locked')}>
                {t('notify.channel.field.typeLocked')}
              </p>
            ) : null}
          </div>
          <label className="pm-check">
            <input
              type="checkbox"
              className="pm-radio"
              checked={draft.enabled}
              disabled={saving}
              onChange={(event) => updateDraft({ enabled: event.target.checked })}
            />
            <span>{t('notify.channel.field.enabled')}</span>
          </label>
        </div>

        <div className="pm-notify-form__group" role="group" aria-label={t('notify.channel.form.paramsTitle')}>
          <h5 className="pm-notify-form__heading">{t('notify.channel.form.paramsTitle')}</h5>
          {paramFields.map((field) => {
            const id = `pm-notify-param-${field.key}`
            const value = draft.params[field.key] ?? ''
            return (
              <div className="pm-field" key={field.key}>
                <label className="pm-field__label" htmlFor={id}>
                  {field.label}
                </label>
                {field.kind === 'select' ? (
                  <select
                    id={id}
                    className="pm-select"
                    value={value}
                    disabled={saving}
                    aria-invalid={fieldErrors[`params.${field.key}`] ? true : undefined}
                    aria-describedby={describedBy(`params.${field.key}`)}
                    onChange={(event) => updateParam(field.key, event.target.value)}
                  >
                    {field.options?.map((option) => (
                      <option key={option.value} value={option.value}>
                        {option.label}
                      </option>
                    ))}
                  </select>
                ) : (
                  <input
                    id={id}
                    className="pm-input"
                    type={field.kind === 'url' ? 'url' : 'text'}
                    value={value}
                    placeholder={field.placeholder}
                    autoComplete="off"
                    spellCheck={false}
                    disabled={saving}
                    aria-invalid={fieldErrors[`params.${field.key}`] ? true : undefined}
                    aria-describedby={describedBy(`params.${field.key}`)}
                    onChange={(event) => updateParam(field.key, event.target.value)}
                  />
                )}
                {fieldError(`params.${field.key}`)}
              </div>
            )
          })}
        </div>

        <div className="pm-notify-form__group" role="group" aria-label={t('notify.channel.form.settingsTitle')}>
          <h5 className="pm-notify-form__heading">{t('notify.channel.form.settingsTitle')}</h5>
          <div className="pm-notify-form__grid">
            <div className="pm-field">
              <label className="pm-field__label" htmlFor={fieldId('timeout')}>
                {t('notify.channel.field.timeout')}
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
            <div className="pm-field">
              <label className="pm-field__label" htmlFor={fieldId('rate')}>
                {t('notify.channel.field.rateLimit')}
              </label>
              <input
                id={fieldId('rate')}
                className="pm-input"
                type="number"
                min={1}
                max={1000}
                step={1}
                value={draft.rateLimitPerMinute}
                disabled={saving}
                aria-invalid={fieldErrors.rateLimitPerMinute ? true : undefined}
                aria-describedby={describedBy('rateLimitPerMinute')}
                onChange={(event) => updateDraft({ rateLimitPerMinute: event.target.value })}
              />
              {fieldError('rateLimitPerMinute')}
            </div>
          </div>
          <label className="pm-check">
            <input
              type="checkbox"
              className="pm-radio"
              checked={draft.followQuietHours}
              disabled={saving}
              onChange={(event) => updateDraft({ followQuietHours: event.target.checked })}
            />
            <span>{t('notify.channel.field.followQuietHours')}</span>
          </label>
        </div>

        <div
          className="pm-notify-form__group"
          role="group"
          aria-label={t('notify.channel.form.credentialsTitle')}
        >
          <h5 className="pm-notify-form__heading">{t('notify.channel.form.credentialsTitle')}</h5>
          {credFields.length === 0 ? (
            <p className="pm-field__hint">{t('notify.channel.field.noneForWindows')}</p>
          ) : (
            <>
              <p className="pm-field__hint">{t('notify.channel.field.credentialsHint')}</p>
              {credFields.map((field) => {
                const id = fieldId(`credential-${field.key}`)
                return (
                  <div className="pm-field" key={field.key}>
                    <label className="pm-field__label" htmlFor={id}>
                      {field.label}
                    </label>
                    <input
                      id={id}
                      className="pm-input"
                      type="password"
                      value={draft.credentials[field.key]}
                      placeholder={field.placeholder}
                      autoComplete="off"
                      spellCheck={false}
                      disabled={saving || draft.clearCredentials}
                      aria-invalid={fieldErrors[`credentials.${field.key}`] ? true : undefined}
                      aria-describedby={describedBy(`credentials.${field.key}`)}
                      onChange={(event) => updateCredential(field.key, event.target.value)}
                    />
                    {fieldError(`credentials.${field.key}`)}
                  </div>
                )
              })}
              {existing?.hasCredentials ? (
                <div className="pm-stack pm-stack--tight">
                  <label className="pm-check">
                    <input
                      type="checkbox"
                      className="pm-radio"
                      checked={draft.clearCredentials}
                      disabled={saving}
                      onChange={(event) => {
                        const checked = event.target.checked
                        setEditor((previous) =>
                          previous
                            ? {
                                ...previous,
                                draft: {
                                  ...previous.draft,
                                  clearCredentials: checked,
                                  credentials: checked
                                    ? emptyCredentials()
                                    : previous.draft.credentials,
                                },
                              }
                            : previous,
                        )
                        setFieldErrors({})
                      }}
                    />
                    <span>{t('notify.channel.field.clear')}</span>
                  </label>
                  {draft.clearCredentials ? (
                    <p className="pm-field__hint">{t('notify.channel.field.clearHint')}</p>
                  ) : null}
                </div>
              ) : null}
              {fieldError('credentials')}
            </>
          )}
        </div>

        <div className="pm-page__actions">
          <ActionButton
            variant="primary"
            onClick={() => void handleSave()}
            pending={saving}
            pendingLabel={t('notify.channel.form.saving')}
            disabled={saving}
          >
            {t('notify.channel.form.save')}
          </ActionButton>
          <ActionButton onClick={clearEditor} disabled={saving}>
            {t('notify.channel.form.cancel')}
          </ActionButton>
        </div>
      </form>
    )
  }

  return (
    <section className="pm-notify-panel" aria-labelledby="pm-notify-channels-title">
      <div className="pm-section__head pm-notify-panel__head">
        <div className="pm-notify-panel__heading">
          <h3 id="pm-notify-channels-title" className="pm-page__sectionTitle">
            {t('notify.channels.title')}
          </h3>
          <p className="pm-page__text">{t('notify.channels.lead')}</p>
        </div>
        <ActionButton
          onClick={openCreate}
          disabled={saving || (loading && !loaded)}
          pending={false}
        >
          {t('notify.channels.new')}
        </ActionButton>
      </div>

      {notice ? (
        <InlineNotice tone={notice.tone} role={notice.tone === 'error' ? 'alert' : 'status'}>
          {notice.message}
        </InlineNotice>
      ) : null}

      {loading && !loaded ? <LoadingState label={t('notify.channels.loading')} /> : null}

      {error ? (
        <div className="pm-stack pm-stack--tight">
          <InlineNotice tone="error">
            {t('notify.channels.listError', { message: error })}
          </InlineNotice>
          <div className="pm-page__actions">
            <ActionButton size="sm" onClick={() => void onReload()} disabled={loading}>
              {t('notify.channels.retry')}
            </ActionButton>
          </div>
        </div>
      ) : null}

      {renderEditor()}

      {loaded && !loading && !error && channels.length === 0 ? (
        <p className="pm-page__stateText">{t('notify.channels.empty')}</p>
      ) : null}

      {channels.length > 0 ? (
        <div className="pm-notify-list">
          {channels.map((channel) => {
            const recent = recentByChannel[channel.id]
            const busy = rowBusy?.id === channel.id
            const testing = testingIds.includes(channel.id)
            const feedback = testResults[channel.id]
            return (
              <article
                key={channel.id}
                className="pm-card pm-card--nested pm-notify-item"
                aria-label={channel.name}
              >
                <div className="pm-section__head">
                  <div className="pm-row pm-row--wrap">
                    <h4 className="pm-card__title">{channel.name}</h4>
                    <StatusBadge label={channelTypeLabel(channel.type)} tone="neutral" />
                    {channel.builtIn ? (
                      <StatusBadge label={t('notify.channel.builtIn')} tone="info" />
                    ) : null}
                    <StatusBadge
                      label={
                        channel.enabled
                          ? t('notify.channel.enabled')
                          : t('notify.channel.disabled')
                      }
                      tone={channel.enabled ? 'success' : 'neutral'}
                    />
                  </div>
                  <div className="pm-row pm-row--wrap">
                    <StatusBadge
                      label={
                        channel.hasCredentials
                          ? t('notify.channel.credentialsSet')
                          : t('notify.channel.credentialsMissing')
                      }
                      tone={channel.hasCredentials ? 'success' : 'neutral'}
                    />
                    <StatusBadge
                      label={
                        channel.followQuietHours
                          ? t('notify.channel.followQuiet')
                          : t('notify.channel.ignoreQuiet')
                      }
                      tone="neutral"
                    />
                    <StatusBadge
                      label={
                        recent
                          ? t('notify.channel.recent', {
                              status: deliveryStatusLabel(recent.status),
                            })
                          : t('notify.channel.noDelivery')
                      }
                      tone={recent ? deliveryStatusTone(recent.status) : 'neutral'}
                    />
                  </div>
                </div>
                <p className="pm-meta">
                  {t('notify.channel.meta', {
                    timeout: channel.timeoutSeconds,
                    rate: channel.rateLimitPerMinute,
                  })}
                </p>
                {channel.type === 'windows_native' ? (
                  <p className="pm-field__hint">{t('notify.channel.systemPermission')}</p>
                ) : null}
                <div className="pm-page__actions">
                  <ActionButton
                    size="sm"
                    onClick={() => openEdit(channel)}
                    disabled={saving || busy}
                  >
                    {t('notify.channels.edit')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    onClick={() => void handleToggle(channel)}
                    pending={busy && rowBusy?.kind === 'toggle'}
                    pendingLabel={
                      channel.enabled
                        ? t('notify.channels.disablePending')
                        : t('notify.channels.enablePending')
                    }
                    disabled={saving || busy || testing}
                  >
                    {channel.enabled
                      ? t('notify.channels.disable')
                      : t('notify.channels.enable')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    onClick={() => void handleTest(channel)}
                    pending={testing}
                    pendingLabel={t('notify.channels.testing')}
                    disabled={saving || busy}
                  >
                    {t('notify.channels.test')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    variant="danger"
                    onClick={() => void handleDelete(channel)}
                    pending={busy && rowBusy?.kind === 'delete'}
                    pendingLabel={t('notify.channels.deleting')}
                    disabled={channel.builtIn || saving || busy || testing}
                    reason={
                      channel.builtIn ? t('notify.channels.deleteBuiltInReason') : undefined
                    }
                  >
                    {t('notify.channels.delete')}
                  </ActionButton>
                </div>
                {feedback ? <InlineNotice tone={feedback.tone}>{feedback.message}</InlineNotice> : null}
              </article>
            )
          })}
        </div>
      ) : null}
    </section>
  )
}
