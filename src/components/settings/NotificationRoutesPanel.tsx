/**
 * 设置页 · 路由规则面板（doc/04 §4.7、doc/01 §6.6.1）。
 *
 * 规则按来源范围、最低级别与目标渠道组合；所有写入经真实 IPC，成功后回读
 * `listNotificationRoutes`；内置兜底规则不可删除，启停/保存失败原样回显。
 */
import { useRef, useState, type FormEvent } from 'react'

import type {
  NotificationChannelView,
  NotificationRoute,
  NotificationRouteSourceScope,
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
  NOTIFICATION_LEVELS,
  ROUTE_SCOPES,
  channelTypeLabel,
  emptyRouteDraft,
  notificationLevelLabel,
  routeScopeLabel,
  routeToDraft,
  routeToggleInput,
  validateRouteDraft,
  type ReloadOutcome,
  type RouteFieldErrors,
  type RouteFormState,
} from './notificationModel'

interface Notice {
  tone: 'success' | 'info' | 'warning' | 'error'
  message: string
}

interface RouteEditorState {
  routeId: string | null
  draft: RouteFormState
}

export interface NotificationRoutesPanelProps {
  port: PagesPort
  channels: readonly NotificationChannelView[]
  routes: readonly NotificationRoute[]
  loading: boolean
  loaded: boolean
  error: string | null
  onReload: () => Promise<ReloadOutcome<NotificationRoute[]>>
}

function fieldId(key: string): string {
  return `pm-notify-route-${key.replace(/[^a-zA-Z0-9_-]/g, '-')}`
}

function channelNames(ids: readonly string[], channels: readonly NotificationChannelView[]): string {
  if (ids.length === 0) return t('notify.routes.noTargets')
  const names = new Map(channels.map((channel) => [channel.id, channel.name]))
  return ids.map((id) => names.get(id) ?? id).join('、')
}

export function NotificationRoutesPanel({
  port,
  channels,
  routes,
  loading,
  loaded,
  error,
  onReload,
}: NotificationRoutesPanelProps) {
  const [editor, setEditor] = useState<RouteEditorState | null>(null)
  const [fieldErrors, setFieldErrors] = useState<RouteFieldErrors>({})
  const [notice, setNotice] = useState<Notice | null>(null)
  const [saving, setSaving] = useState(false)
  const [rowBusy, setRowBusy] = useState<{ id: string; kind: 'toggle' | 'delete' } | null>(null)

  const savingRef = useRef(false)
  const rowLockRef = useRef<Set<string>>(new Set())

  const closeEditor = () => {
    setEditor(null)
    setFieldErrors({})
  }

  const openCreate = () => {
    setNotice(null)
    setFieldErrors({})
    setEditor({ routeId: null, draft: emptyRouteDraft() })
  }

  const openEdit = (route: NotificationRoute) => {
    setNotice(null)
    setFieldErrors({})
    setEditor({ routeId: route.id, draft: routeToDraft(route) })
  }

  const updateDraft = (patch: Partial<RouteFormState>) => {
    setEditor((previous) =>
      previous ? { ...previous, draft: { ...previous.draft, ...patch } } : previous,
    )
    setFieldErrors({})
  }

  const toggleTarget = (channelId: string, checked: boolean) => {
    setEditor((previous) => {
      if (!previous) return previous
      const current = new Set(previous.draft.targetChannelIds)
      if (checked) current.add(channelId)
      else current.delete(channelId)
      return {
        ...previous,
        draft: { ...previous.draft, targetChannelIds: [...current] },
      }
    })
    setFieldErrors({})
  }

  const handleSave = async () => {
    if (savingRef.current || !editor) return
    const result = validateRouteDraft(editor.draft)
    if (!result.ok) {
      setFieldErrors(result.errors)
      return
    }
    const routeId = editor.routeId
    savingRef.current = true
    setSaving(true)
    setNotice(null)
    setFieldErrors({})
    try {
      if (routeId) await port.updateNotificationRoute(routeId, result.input)
      else await port.createNotificationRoute(result.input)
      closeEditor()
      const reload = await onReload()
      if (reload.ok) {
        setNotice({ tone: 'success', message: t('notify.routes.saved') })
      } else {
        setNotice({
          tone: 'warning',
          message: t('notify.routes.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('notify.routes.saveError', { message: describeFailure(cause).message }),
      })
    } finally {
      savingRef.current = false
      setSaving(false)
    }
  }

  const handleToggle = async (route: NotificationRoute) => {
    if (rowLockRef.current.has(route.id)) return
    rowLockRef.current.add(route.id)
    setRowBusy({ id: route.id, kind: 'toggle' })
    setNotice(null)
    const nextEnabled = !route.enabled
    try {
      await port.updateNotificationRoute(route.id, routeToggleInput(route, nextEnabled))
      const reload = await onReload()
      if (reload.ok) {
        setNotice({
          tone: 'success',
          message: nextEnabled
            ? t('notify.routes.enabledDone')
            : t('notify.routes.disabledDone'),
        })
      } else {
        setNotice({
          tone: 'warning',
          message: t('notify.routes.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t(nextEnabled ? 'notify.routes.enableError' : 'notify.routes.disableError', {
          message: describeFailure(cause).message,
        }),
      })
    } finally {
      rowLockRef.current.delete(route.id)
      setRowBusy((current) => (current?.id === route.id ? null : current))
    }
  }

  const handleDelete = async (route: NotificationRoute) => {
    if (route.builtIn) return
    if (rowLockRef.current.has(route.id)) return
    rowLockRef.current.add(route.id)
    setRowBusy({ id: route.id, kind: 'delete' })
    setNotice(null)
    try {
      await port.deleteNotificationRoute(route.id)
      if (editor?.routeId === route.id) closeEditor()
      const reload = await onReload()
      if (reload.ok) {
        setNotice({ tone: 'success', message: t('notify.routes.deletedDone') })
      } else {
        setNotice({
          tone: 'warning',
          message: t('notify.routes.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('notify.routes.deleteError', { message: describeFailure(cause).message }),
      })
    } finally {
      rowLockRef.current.delete(route.id)
      setRowBusy((current) => (current?.id === route.id ? null : current))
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
    const { draft, routeId } = editor
    const title = routeId ? t('notify.route.form.editTitle') : t('notify.route.form.createTitle')
    const targets = new Set(draft.targetChannelIds)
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
        <h4 className="pm-card__title">{title}</h4>

        <div className="pm-field">
          <label className="pm-field__label" htmlFor={fieldId('name')}>
            {t('notify.route.field.name')}
          </label>
          <input
            id={fieldId('name')}
            className="pm-input"
            type="text"
            value={draft.name}
            placeholder={t('notify.route.placeholder.name')}
            autoComplete="off"
            disabled={saving}
            aria-invalid={fieldErrors.name ? true : undefined}
            aria-describedby={describedBy('name')}
            onChange={(event) => updateDraft({ name: event.target.value })}
          />
          {fieldError('name')}
        </div>

        <div className="pm-notify-form__grid">
          <div className="pm-field">
            <label className="pm-field__label" htmlFor={fieldId('scope')}>
              {t('notify.route.field.sourceScope')}
            </label>
            <select
              id={fieldId('scope')}
              className="pm-select"
              value={draft.sourceScope}
              disabled={saving}
              aria-invalid={fieldErrors.sourceScope ? true : undefined}
              aria-describedby={describedBy('sourceScope')}
              onChange={(event) =>
                updateDraft({
                  sourceScope: event.target.value as NotificationRouteSourceScope,
                })
              }
            >
              {ROUTE_SCOPES.map((scope) => (
                <option key={scope} value={scope}>
                  {routeScopeLabel(scope)}
                </option>
              ))}
            </select>
            {fieldError('sourceScope')}
          </div>
          <div className="pm-field">
            <label className="pm-field__label" htmlFor={fieldId('level')}>
              {t('notify.route.field.minLevel')}
            </label>
            <select
              id={fieldId('level')}
              className="pm-select"
              value={draft.minLevel}
              disabled={saving}
              aria-invalid={fieldErrors.minLevel ? true : undefined}
              aria-describedby={describedBy('minLevel')}
              onChange={(event) =>
                updateDraft({ minLevel: event.target.value as RouteFormState['minLevel'] })
              }
            >
              {NOTIFICATION_LEVELS.map((level) => (
                <option key={level} value={level}>
                  {notificationLevelLabel(level)}
                </option>
              ))}
            </select>
            {fieldError('minLevel')}
          </div>
        </div>

        {draft.sourceScope === 'registrations' ? (
          <div className="pm-field">
            <label className="pm-field__label" htmlFor={fieldId('registrations')}>
              {t('notify.route.field.registrationIds')}
            </label>
            <textarea
              id={fieldId('registrations')}
              className="pm-input pm-config-json pm-notify-textarea"
              rows={3}
              value={draft.sourceRegistrationIds}
              disabled={saving}
              aria-invalid={fieldErrors.sourceRegistrationIds ? true : undefined}
              aria-describedby={[
                fieldId('registrations-hint'),
                describedBy('sourceRegistrationIds'),
              ]
                .filter(Boolean)
                .join(' ')}
              onChange={(event) => updateDraft({ sourceRegistrationIds: event.target.value })}
            />
            <p className="pm-field__hint" id={fieldId('registrations-hint')}>
              {t('notify.route.field.registrationIdsHint')}
            </p>
            {fieldError('sourceRegistrationIds')}
          </div>
        ) : null}

        <div className="pm-field">
          <span className="pm-field__label" id={fieldId('targets-label')}>
            {t('notify.route.field.targets')}
          </span>
          <div
            className="pm-notify-targets"
            role="group"
            aria-labelledby={fieldId('targets-label')}
          >
            {channels.length === 0 ? (
              <p className="pm-field__hint">{t('notify.route.targetEmpty')}</p>
            ) : (
              channels.map((channel) => (
                <label key={channel.id} className="pm-check pm-check--inline">
                  <input
                    type="checkbox"
                    checked={targets.has(channel.id)}
                    disabled={saving}
                    onChange={(event) => toggleTarget(channel.id, event.target.checked)}
                  />
                  <span>{channel.name}</span>
                  <span className="pm-meta">{channelTypeLabel(channel.type)}</span>
                </label>
              ))
            )}
          </div>
          {fieldError('targetChannelIds')}
        </div>

        <div className="pm-notify-form__grid">
          <div className="pm-field">
            <label className="pm-field__label" htmlFor={fieldId('sort')}>
              {t('notify.route.field.sortOrder')}
            </label>
            <input
              id={fieldId('sort')}
              className="pm-input"
              type="number"
              step={1}
              value={draft.sortOrder}
              disabled={saving}
              aria-invalid={fieldErrors.sortOrder ? true : undefined}
              aria-describedby={describedBy('sortOrder')}
              onChange={(event) => updateDraft({ sortOrder: event.target.value })}
            />
            {fieldError('sortOrder')}
          </div>
        </div>

        <label className="pm-check">
          <input
            type="checkbox"
            className="pm-radio"
            checked={draft.enabled}
            disabled={saving}
            onChange={(event) => updateDraft({ enabled: event.target.checked })}
          />
          <span>{t('notify.route.field.enabled')}</span>
        </label>

        <div className="pm-page__actions">
          <ActionButton
            variant="primary"
            onClick={() => void handleSave()}
            pending={saving}
            pendingLabel={t('notify.route.form.saving')}
            disabled={saving}
          >
            {t('notify.route.form.save')}
          </ActionButton>
          <ActionButton onClick={closeEditor} disabled={saving}>
            {t('notify.route.form.cancel')}
          </ActionButton>
        </div>
      </form>
    )
  }

  return (
    <section className="pm-notify-panel" aria-labelledby="pm-notify-routes-title">
      <div className="pm-section__head pm-notify-panel__head">
        <div className="pm-notify-panel__heading">
          <h3 id="pm-notify-routes-title" className="pm-page__sectionTitle">
            {t('notify.routes.title')}
          </h3>
          <p className="pm-page__text">{t('notify.routes.lead')}</p>
        </div>
        <ActionButton
          onClick={openCreate}
          disabled={saving || (loading && !loaded)}
          pending={false}
        >
          {t('notify.routes.new')}
        </ActionButton>
      </div>

      {notice ? (
        <InlineNotice tone={notice.tone} role={notice.tone === 'error' ? 'alert' : 'status'}>
          {notice.message}
        </InlineNotice>
      ) : null}

      {loading && !loaded ? <LoadingState label={t('notify.routes.loading')} /> : null}

      {error ? (
        <div className="pm-stack pm-stack--tight">
          <InlineNotice tone="error">
            {t('notify.routes.listError', { message: error })}
          </InlineNotice>
          <div className="pm-page__actions">
            <ActionButton size="sm" onClick={() => void onReload()} disabled={loading}>
              {t('notify.routes.retry')}
            </ActionButton>
          </div>
        </div>
      ) : null}

      {renderEditor()}

      {loaded && !loading && !error && routes.length === 0 ? (
        <p className="pm-page__stateText">{t('notify.routes.empty')}</p>
      ) : null}

      {routes.length > 0 ? (
        <div className="pm-notify-list">
          {routes.map((route) => {
            const busy = rowBusy?.id === route.id
            return (
              <article
                key={route.id}
                className="pm-card pm-card--nested pm-notify-item"
                aria-label={route.name}
              >
                <div className="pm-section__head">
                  <div className="pm-row pm-row--wrap">
                    <h4 className="pm-card__title">{route.name}</h4>
                    {route.builtIn ? (
                      <StatusBadge label={t('notify.routes.builtIn')} tone="info" />
                    ) : null}
                    <StatusBadge
                      label={route.enabled ? t('notify.routes.enabled') : t('notify.routes.disabled')}
                      tone={route.enabled ? 'success' : 'neutral'}
                    />
                  </div>
                </div>
                <p className="pm-meta">
                  {t('notify.routes.scopeLabel', { scope: routeScopeLabel(route.sourceScope) })}
                </p>
                <p className="pm-meta">
                  {t('notify.routes.levelLabel', {
                    level: notificationLevelLabel(route.minLevel),
                  })}
                </p>
                <p className="pm-meta">
                  {t('notify.routes.targetsLabel', {
                    targets: channelNames(route.targetChannelIds, channels),
                  })}
                </p>
                <p className="pm-meta">
                  {t('notify.routes.sortLabel', { order: route.sortOrder })}
                </p>
                <div className="pm-page__actions">
                  <ActionButton size="sm" onClick={() => openEdit(route)} disabled={saving || busy}>
                    {t('notify.routes.edit')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    onClick={() => void handleToggle(route)}
                    pending={busy && rowBusy?.kind === 'toggle'}
                    pendingLabel={
                      route.enabled
                        ? t('notify.routes.disablePending')
                        : t('notify.routes.enablePending')
                    }
                    disabled={saving || busy}
                  >
                    {route.enabled ? t('notify.routes.disable') : t('notify.routes.enable')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    variant="danger"
                    onClick={() => void handleDelete(route)}
                    pending={busy && rowBusy?.kind === 'delete'}
                    pendingLabel={t('notify.routes.deleting')}
                    disabled={route.builtIn || saving || busy}
                    reason={route.builtIn ? t('notify.routes.deleteBuiltInReason') : undefined}
                  >
                    {t('notify.routes.delete')}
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
