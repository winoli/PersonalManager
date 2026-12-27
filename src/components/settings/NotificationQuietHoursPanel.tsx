/**
 * 设置页 · 免打扰静默时段（doc/04 §4.7、doc/01 §6.6.1）。
 *
 * 时段使用本机时区的 `HH:MM`，起止不得相同；保存走真实 `updateQuietHours`，
 * 成功后重新读取 `getQuietHours` 作为权威值；回读失败时保留本次提交响应并给出警告。
 */
import { useEffect, useRef, useState, type FormEvent } from 'react'

import type { QuietHours } from '@/api/client'
import { describeFailure } from '@/components/pages/errors'
import type { PagesPort } from '@/components/pages/port'
import { ActionButton, InlineNotice, LoadingState } from '@/components/pages/ui'
import { t } from '@/i18n'

import {
  buildQuietHours,
  quietHoursToForm,
  type QuietHoursFieldErrors,
  type QuietHoursFormState,
  type ReloadOutcome,
} from './notificationModel'

interface Notice {
  tone: 'success' | 'warning' | 'error'
  message: string
}

export interface NotificationQuietHoursPanelProps {
  port: PagesPort
  quietHours: QuietHours | null
  loading: boolean
  loaded: boolean
  error: string | null
  onReload: () => Promise<ReloadOutcome<QuietHours | null>>
}

export function NotificationQuietHoursPanel({
  port,
  quietHours,
  loading,
  loaded,
  error,
  onReload,
}: NotificationQuietHoursPanelProps) {
  const [form, setForm] = useState<QuietHoursFormState>(() => quietHoursToForm(quietHours))
  const [fieldErrors, setFieldErrors] = useState<QuietHoursFieldErrors>({})
  const [notice, setNotice] = useState<Notice | null>(null)
  const [saving, setSaving] = useState(false)
  const savingRef = useRef(false)

  useEffect(() => {
    if (quietHours) setForm(quietHoursToForm(quietHours))
  }, [quietHours])

  const updateForm = (patch: Partial<QuietHoursFormState>) => {
    setForm((previous) => ({ ...previous, ...patch }))
    setFieldErrors({})
    setNotice(null)
  }

  const handleSave = async () => {
    if (savingRef.current) return
    const result = buildQuietHours(form)
    if (!result.ok) {
      setFieldErrors(result.errors)
      setNotice(null)
      return
    }
    savingRef.current = true
    setSaving(true)
    setFieldErrors({})
    setNotice(null)
    try {
      const updated = await port.updateQuietHours(result.quietHours)
      const reload = await onReload()
      if (reload.ok) {
        const authoritative = reload.data ?? updated
        if (authoritative) setForm(quietHoursToForm(authoritative))
        setNotice({ tone: 'success', message: t('notify.quiet.saved') })
      } else {
        setForm(quietHoursToForm(updated))
        setNotice({
          tone: 'warning',
          message: t('notify.quiet.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('notify.quiet.saveError', { message: describeFailure(cause).message }),
      })
    } finally {
      savingRef.current = false
      setSaving(false)
    }
  }

  return (
    <section className="pm-notify-panel" aria-labelledby="pm-notify-quiet-title">
      <div className="pm-notify-panel__heading">
        <h3 id="pm-notify-quiet-title" className="pm-page__sectionTitle">
          {t('notify.quiet.title')}
        </h3>
        <p className="pm-page__text">{t('notify.quiet.lead')}</p>
      </div>

      {notice ? (
        <InlineNotice tone={notice.tone} role={notice.tone === 'error' ? 'alert' : 'status'}>
          {notice.message}
        </InlineNotice>
      ) : null}

      {!quietHours && loading ? <LoadingState label={t('notify.quiet.loading')} /> : null}

      {!quietHours && !loading && error ? (
        <div className="pm-stack pm-stack--tight">
          <InlineNotice tone="error">
            {t('notify.quiet.loadError', { message: error })}
          </InlineNotice>
          <div className="pm-page__actions">
            <ActionButton size="sm" onClick={() => void onReload()} disabled={loading}>
              {t('notify.quiet.retry')}
            </ActionButton>
          </div>
        </div>
      ) : null}

      {quietHours || (loaded && !error) ? (
        <form
          className="pm-notify-quiet pm-stack"
          aria-label={t('notify.quiet.title')}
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
              disabled={saving}
              onChange={(event) => updateForm({ enabled: event.target.checked })}
            />
            <span>{t('notify.quiet.enabled')}</span>
          </label>

          <div className="pm-notify-form__grid">
            <div className="pm-field">
              <label className="pm-field__label" htmlFor="pm-notify-quiet-start">
                {t('notify.quiet.start')}
              </label>
              <input
                id="pm-notify-quiet-start"
                className="pm-input"
                type="time"
                step={60}
                value={form.start}
                disabled={saving}
                aria-invalid={fieldErrors.start ? true : undefined}
                aria-describedby={fieldErrors.start ? 'pm-notify-quiet-start-error' : undefined}
                onChange={(event) => updateForm({ start: event.target.value })}
              />
              {fieldErrors.start ? (
                <p className="pm-field__error" id="pm-notify-quiet-start-error" role="alert">
                  {fieldErrors.start}
                </p>
              ) : null}
            </div>
            <div className="pm-field">
              <label className="pm-field__label" htmlFor="pm-notify-quiet-end">
                {t('notify.quiet.end')}
              </label>
              <input
                id="pm-notify-quiet-end"
                className="pm-input"
                type="time"
                step={60}
                value={form.end}
                disabled={saving}
                aria-invalid={fieldErrors.end ? true : undefined}
                aria-describedby={fieldErrors.end ? 'pm-notify-quiet-end-error' : undefined}
                onChange={(event) => updateForm({ end: event.target.value })}
              />
              {fieldErrors.end ? (
                <p className="pm-field__error" id="pm-notify-quiet-end-error" role="alert">
                  {fieldErrors.end}
                </p>
              ) : null}
            </div>
          </div>

          <label className="pm-check">
            <input
              type="checkbox"
              className="pm-radio"
              checked={form.allowError}
              disabled={saving}
              onChange={(event) => updateForm({ allowError: event.target.checked })}
            />
            <span>{t('notify.quiet.allowError')}</span>
          </label>
          <p className="pm-field__hint">{t('notify.quiet.explain')}</p>

          <div className="pm-page__actions">
            <ActionButton
              variant="primary"
              onClick={() => void handleSave()}
              pending={saving}
              pendingLabel={t('notify.quiet.saving')}
              disabled={saving}
            >
              {t('notify.quiet.save')}
            </ActionButton>
          </div>
        </form>
      ) : null}
    </section>
  )
}
