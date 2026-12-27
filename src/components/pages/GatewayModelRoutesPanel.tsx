/**
 * AI 网关 · 模型别名与主备路由（doc/01 §6.11、doc/04 §4.10）。
 *
 * 逻辑模型别名映射到有序上游目标链；保存时校验别名格式、目标完整性与重复组合，
 * 写入全部经真实 IPC，成功后重新读取 `listAiModelRoutes`。
 */
import { useRef, useState, type FormEvent } from 'react'

import type { AiProviderView, ModelRouteView } from '@/api/client'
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
  emptyModelRouteDraft,
  formatRouteTargets,
  modelRouteToDraft,
  routeToggleInput,
  validateModelRouteDraft,
  type ModelRouteFieldErrors,
  type ModelRouteFormState,
  type ReloadOutcome,
} from './gatewayModel'

interface Notice {
  tone: 'success' | 'info' | 'warning' | 'error'
  message: string
}

interface RouteEditorState {
  routeId: string | null
  draft: ModelRouteFormState
}

export interface GatewayModelRoutesPanelProps {
  port: PagesPort
  providers: readonly AiProviderView[]
  routes: readonly ModelRouteView[]
  loading: boolean
  loaded: boolean
  error: string | null
  onReload: () => Promise<ReloadOutcome<ModelRouteView[]>>
}

function fieldId(key: string): string {
  return `pm-gateway-route-${key.replace(/[^a-zA-Z0-9_-]/g, '-')}`
}

export function GatewayModelRoutesPanel({
  port,
  providers,
  routes,
  loading,
  loaded,
  error,
  onReload,
}: GatewayModelRoutesPanelProps) {
  const [editor, setEditor] = useState<RouteEditorState | null>(null)
  const [fieldErrors, setFieldErrors] = useState<ModelRouteFieldErrors>({})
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
    setEditor({ routeId: null, draft: emptyModelRouteDraft() })
  }

  const openEdit = (route: ModelRouteView) => {
    setNotice(null)
    setFieldErrors({})
    setEditor({ routeId: route.id, draft: modelRouteToDraft(route) })
  }

  const updateDraft = (patch: Partial<ModelRouteFormState>) => {
    setEditor((previous) =>
      previous ? { ...previous, draft: { ...previous.draft, ...patch } } : previous,
    )
    setFieldErrors({})
  }

  const updateTarget = (index: number, patch: Partial<ModelRouteFormState['targets'][number]>) => {
    setEditor((previous) => {
      if (!previous) return previous
      const targets = previous.draft.targets.map((target, targetIndex) =>
        targetIndex === index ? { ...target, ...patch } : target,
      )
      return { ...previous, draft: { ...previous.draft, targets } }
    })
    setFieldErrors({})
  }

  const addTarget = () => {
    setEditor((previous) =>
      previous
        ? {
            ...previous,
            draft: {
              ...previous.draft,
              targets: [...previous.draft.targets, { providerId: '', model: '' }],
            },
          }
        : previous,
    )
    setFieldErrors({})
  }

  const removeTarget = (index: number) => {
    setEditor((previous) => {
      if (!previous || previous.draft.targets.length <= 1) return previous
      return {
        ...previous,
        draft: {
          ...previous.draft,
          targets: previous.draft.targets.filter((_, targetIndex) => targetIndex !== index),
        },
      }
    })
    setFieldErrors({})
  }

  const moveTarget = (index: number, delta: -1 | 1) => {
    setEditor((previous) => {
      if (!previous) return previous
      const target = index + delta
      if (target < 0 || target >= previous.draft.targets.length) return previous
      const targets = [...previous.draft.targets]
      const [moved] = targets.splice(index, 1)
      targets.splice(target, 0, moved)
      return { ...previous, draft: { ...previous.draft, targets } }
    })
    setFieldErrors({})
  }

  const handleSave = async () => {
    if (savingRef.current || !editor) return
    const result = validateModelRouteDraft(editor.draft, providers)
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
      if (routeId) await port.updateAiModelRoute(routeId, result.input)
      else await port.createAiModelRoute(result.input)
      closeEditor()
      const reload = await onReload()
      if (reload.ok) {
        setNotice({ tone: 'success', message: t('gateway.routes.saved') })
      } else {
        setNotice({
          tone: 'warning',
          message: t('gateway.routes.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('gateway.routes.saveError', { message: describeFailure(cause).message }),
      })
    } finally {
      savingRef.current = false
      setSaving(false)
    }
  }

  const handleToggle = async (route: ModelRouteView) => {
    if (rowLockRef.current.has(route.id)) return
    rowLockRef.current.add(route.id)
    setRowBusy({ id: route.id, kind: 'toggle' })
    setNotice(null)
    const nextEnabled = !route.enabled
    try {
      await port.updateAiModelRoute(route.id, routeToggleInput(route, nextEnabled))
      const reload = await onReload()
      if (reload.ok) {
        setNotice({
          tone: 'success',
          message: nextEnabled
            ? t('gateway.routes.enabledDone')
            : t('gateway.routes.disabledDone'),
        })
      } else {
        setNotice({
          tone: 'warning',
          message: t('gateway.routes.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t(nextEnabled ? 'gateway.routes.enableError' : 'gateway.routes.disableError', {
          message: describeFailure(cause).message,
        }),
      })
    } finally {
      rowLockRef.current.delete(route.id)
      setRowBusy((current) => (current?.id === route.id ? null : current))
    }
  }

  const handleDelete = async (route: ModelRouteView) => {
    if (rowLockRef.current.has(route.id)) return
    rowLockRef.current.add(route.id)
    setRowBusy({ id: route.id, kind: 'delete' })
    setNotice(null)
    try {
      await port.deleteAiModelRoute(route.id)
      if (editor?.routeId === route.id) closeEditor()
      const reload = await onReload()
      if (reload.ok) {
        setNotice({ tone: 'success', message: t('gateway.routes.deletedDone') })
      } else {
        setNotice({
          tone: 'warning',
          message: t('gateway.routes.reloadError', { message: reload.message ?? '' }),
        })
      }
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('gateway.routes.deleteError', { message: describeFailure(cause).message }),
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
    const title = routeId
      ? t('gateway.route.form.editTitle')
      : t('gateway.route.form.createTitle')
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
            <label className="pm-field__label" htmlFor={fieldId('alias')}>
              {t('gateway.route.field.alias')}
            </label>
            <input
              id={fieldId('alias')}
              className="pm-input"
              type="text"
              value={draft.alias}
              placeholder="fast"
              autoComplete="off"
              spellCheck={false}
              disabled={saving}
              aria-invalid={fieldErrors.alias ? true : undefined}
              aria-describedby={[
                fieldId('alias-hint'),
                describedBy('alias'),
              ]
                .filter(Boolean)
                .join(' ')}
              onChange={(event) => updateDraft({ alias: event.target.value })}
            />
            <p className="pm-field__hint" id={fieldId('alias-hint')}>
              {t('gateway.route.field.aliasHint')}
            </p>
            {fieldError('alias')}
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
          <span>{t('gateway.route.field.enabled')}</span>
        </label>

        <div className="pm-stack pm-stack--tight">
          <span className="pm-field__label">{t('gateway.route.field.targets')}</span>
          {draft.targets.map((target, index) => {
            const rowLabel = t('gateway.route.targetRowLabel', { index: index + 1 })
            return (
              <div
                key={index}
                className="pm-gateway-target"
                role="group"
                aria-label={rowLabel}
              >
                <div className="pm-gateway-form__grid">
                  <div className="pm-field">
                    <label className="pm-field__label" htmlFor={fieldId(`target-${index}-provider`)}>
                      {t('gateway.route.field.provider')}
                    </label>
                    <select
                      id={fieldId(`target-${index}-provider`)}
                      className="pm-select"
                      value={target.providerId}
                      disabled={saving}
                      aria-invalid={fieldErrors[`targets.${index}.providerId`] ? true : undefined}
                      aria-describedby={describedBy(`targets.${index}.providerId`)}
                      onChange={(event) =>
                        updateTarget(index, { providerId: event.target.value })
                      }
                    >
                      <option value="">{t('gateway.route.field.provider')}</option>
                      {providers.map((provider) => (
                        <option key={provider.id} value={provider.id}>
                          {provider.name}
                        </option>
                      ))}
                    </select>
                    {fieldError(`targets.${index}.providerId`)}
                  </div>
                  <div className="pm-field">
                    <label className="pm-field__label" htmlFor={fieldId(`target-${index}-model`)}>
                      {t('gateway.route.field.model')}
                    </label>
                    <input
                      id={fieldId(`target-${index}-model`)}
                      className="pm-input"
                      type="text"
                      value={target.model}
                      placeholder={t('gateway.route.field.modelPlaceholder')}
                      list={`pm-gateway-models-${index}`}
                      autoComplete="off"
                      spellCheck={false}
                      disabled={saving}
                      aria-invalid={fieldErrors[`targets.${index}.model`] ? true : undefined}
                      aria-describedby={describedBy(`targets.${index}.model`)}
                      onChange={(event) => updateTarget(index, { model: event.target.value })}
                    />
                    <datalist id={`pm-gateway-models-${index}`}>
                      {(
                        providers.find((provider) => provider.id === target.providerId)?.models ??
                        []
                      ).map((model) => (
                        <option key={model} value={model} />
                      ))}
                    </datalist>
                    {fieldError(`targets.${index}.model`)}
                  </div>
                </div>
                <div className="pm-row pm-row--wrap">
                  <ActionButton
                    size="sm"
                    onClick={() => moveTarget(index, -1)}
                    disabled={saving || index === 0}
                  >
                    {t('gateway.route.targetUp')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    onClick={() => moveTarget(index, 1)}
                    disabled={saving || index === draft.targets.length - 1}
                  >
                    {t('gateway.route.targetDown')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    variant="danger"
                    onClick={() => removeTarget(index)}
                    disabled={saving || draft.targets.length <= 1}
                  >
                    {t('gateway.route.targetRemove')}
                  </ActionButton>
                </div>
              </div>
            )
          })}
          {fieldError('targets')}
          <div className="pm-page__actions">
            <ActionButton size="sm" onClick={addTarget} disabled={saving}>
              {t('gateway.route.targetAdd')}
            </ActionButton>
          </div>
        </div>

        <div className="pm-page__actions">
          <ActionButton
            variant="primary"
            onClick={() => void handleSave()}
            pending={saving}
            pendingLabel={t('gateway.route.form.saving')}
            disabled={saving}
          >
            {t('gateway.route.form.save')}
          </ActionButton>
          <ActionButton onClick={closeEditor} disabled={saving}>
            {t('gateway.route.form.cancel')}
          </ActionButton>
        </div>
      </form>
    )
  }

  return (
    <section
      className="pm-card pm-stack pm-gateway-panel"
      aria-labelledby="pm-gateway-routes-title"
    >
      <div className="pm-section__head pm-gateway-panel__head">
        <div className="pm-gateway-panel__heading">
          <h3 id="pm-gateway-routes-title" className="pm-page__sectionTitle">
            {t('gateway.routes.title')}
          </h3>
          <p className="pm-page__text">{t('gateway.routes.lead')}</p>
        </div>
        <ActionButton onClick={openCreate} disabled={saving} pending={false}>
          {t('gateway.routes.new')}
        </ActionButton>
      </div>

      {notice ? (
        <InlineNotice tone={notice.tone} role={notice.tone === 'error' ? 'alert' : 'status'}>
          {notice.message}
        </InlineNotice>
      ) : null}

      {loading && !loaded ? <LoadingState label={t('gateway.routes.loading')} /> : null}

      {error ? (
        <div className="pm-stack pm-stack--tight">
          <InlineNotice tone="error">
            {t('gateway.routes.loadError', { message: error })}
          </InlineNotice>
          <div className="pm-page__actions">
            <ActionButton size="sm" onClick={() => void onReload()} disabled={loading}>
              {t('gateway.routes.retry')}
            </ActionButton>
          </div>
        </div>
      ) : null}

      {renderEditor()}

      {loaded && !loading && !error && routes.length === 0 ? (
        <p className="pm-page__stateText">{t('gateway.routes.empty')}</p>
      ) : null}

      {routes.length > 0 ? (
        <div className="pm-gateway-list">
          {routes.map((route) => {
            const busy = rowBusy?.id === route.id
            return (
              <article
                key={route.id}
                className="pm-card pm-card--nested pm-gateway-item"
                aria-label={route.alias}
              >
                <div className="pm-section__head">
                  <div className="pm-row pm-row--wrap">
                    <h4 className="pm-card__title">{route.alias}</h4>
                    <StatusBadge
                      label={
                        route.enabled ? t('gateway.routes.enabled') : t('gateway.routes.disabled')
                      }
                      tone={route.enabled ? 'success' : 'neutral'}
                    />
                  </div>
                </div>
                <p className="pm-meta">
                  {t('gateway.routes.targetsLabel', {
                    targets: formatRouteTargets(route.targets, providers),
                  })}
                </p>
                <div className="pm-page__actions">
                  <ActionButton
                    size="sm"
                    onClick={() => openEdit(route)}
                    disabled={saving || busy}
                  >
                    {t('gateway.routes.edit')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    onClick={() => void handleToggle(route)}
                    pending={busy && rowBusy?.kind === 'toggle'}
                    pendingLabel={
                      route.enabled
                        ? t('gateway.routes.disablePending')
                        : t('gateway.routes.enablePending')
                    }
                    disabled={saving || busy}
                  >
                    {route.enabled ? t('gateway.routes.disable') : t('gateway.routes.enable')}
                  </ActionButton>
                  <ActionButton
                    size="sm"
                    variant="danger"
                    onClick={() => void handleDelete(route)}
                    pending={busy && rowBusy?.kind === 'delete'}
                    pendingLabel={t('gateway.routes.deleting')}
                    disabled={saving || busy}
                  >
                    {t('gateway.routes.delete')}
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
