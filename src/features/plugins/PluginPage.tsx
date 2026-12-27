import { useEffect, useMemo, useState } from 'react'

import type {
  PluginActionRunView,
  PluginContributionSlot,
  PluginPackageDetail,
  PluginSlotKind,
  PluginThemeSpec,
  ServiceBindingView,
} from '@/api/client'
import type { PagesPort } from '@/components/pages/port'
import {
  ActionButton,
  InlineNotice,
  KeyValueList,
  LoadingState,
  Mono,
  PageErrorState,
  Section,
  StatusBadge,
} from '@/components/pages/ui'
import { pluginManagePath } from '@/components/shell/router'
import { formatDateTime, isoTitle, t, type MessageKey } from '@/i18n'

import { validateDevUiUrl } from './bridge'
import { usePluginHost } from './PluginHostContext'
import { pluginRunWarnings } from '@/components/pages/protocolModel'
import { PluginSlotHost } from './PluginSlotHost'

const SLOT_GROUPS: readonly { slot: PluginSlotKind; label: MessageKey }[] = [
  { slot: 'sidebarPages', label: 'plugin.manage.slot.sidebarPages' },
  { slot: 'dashboardWidgets', label: 'plugin.manage.slot.dashboardWidgets' },
  { slot: 'detailTabs', label: 'plugin.manage.slot.detailTabs' },
  { slot: 'detailActions', label: 'plugin.manage.slot.detailActions' },
  { slot: 'themes', label: 'plugin.manage.slot.themes' },
]

interface PackageResource {
  detail: PluginPackageDetail | null
  runs: PluginActionRunView[]
  dependencies: ServiceBindingView[]
  loading: boolean
  error: string | null
  warning: string | null
}

function usePackageResource(port: PagesPort | null, registrationId: string, nonce: number): PackageResource & { reload: () => void } {
  const [state, setState] = useState<PackageResource>({
    detail: null,
    runs: [],
    dependencies: [],
    loading: true,
    error: null,
    warning: null,
  })
  const [localNonce, setLocalNonce] = useState(0)
  useEffect(() => {
    let alive = true
    if (!port?.getPluginPackageDetail) {
      setState((current) => ({ ...current, loading: false, error: t('plugin.manage.notWired') }))
      return undefined
    }
    setState((current) => ({ ...current, loading: current.detail === null, error: null, warning: null }))
    const detailPromise = port.getPluginPackageDetail(registrationId)
    const runsPromise = port.listPluginActionRuns
      ? port.listPluginActionRuns(registrationId, 50)
      : Promise.resolve([] as PluginActionRunView[])
    const dependenciesPromise = port.listPluginServiceDependencies
      ? port.listPluginServiceDependencies(registrationId)
      : Promise.resolve([] as ServiceBindingView[])
    detailPromise.then(async (detail) => {
      const [runs, dependencies] = await Promise.allSettled([runsPromise, dependenciesPromise])
      if (!alive) return
      const failures = [runs, dependencies]
        .filter((result): result is PromiseRejectedResult => result.status === 'rejected')
        .map((result) => result.reason instanceof Error ? result.reason.message : String(result.reason))
      setState({
        detail,
        runs: runs.status === 'fulfilled' ? runs.value : [],
        dependencies: dependencies.status === 'fulfilled' ? dependencies.value : [],
        loading: false,
        error: null,
        warning: failures.length > 0 ? failures.join('；') : null,
      })
    }).catch((cause: unknown) => {
      if (!alive) return
      setState((current) => ({
        ...current,
        loading: false,
        error: t('plugin.manage.loadError', { message: cause instanceof Error ? cause.message : String(cause) }),
      }))
    })
    return () => { alive = false }
  }, [localNonce, nonce, port, registrationId])
  return { ...state, reload: () => setLocalNonce((value) => value + 1) }
}

function actionLabel(state: PluginActionRunView['state']): string {
  return t(`plugin.actionState.${state}` as MessageKey)
}

export function PluginManagePage({ registrationId }: { registrationId: string }) {
  const { port, navigation, appearance, navigate } = usePluginHost()
  const [nonce, setNonce] = useState(0)
  const resource = usePackageResource(port, registrationId, nonce)
  const detail = resource.detail
  const [busy, setBusy] = useState(false)
  const [notice, setNotice] = useState<{ tone: 'info' | 'error' | 'success'; message: string } | null>(null)
  const [mediaRoots, setMediaRoots] = useState('')
  const [devUiUrl, setDevUiUrl] = useState('')
  const [concurrency, setConcurrency] = useState('')
  const [binding, setBinding] = useState('')

  useEffect(() => {
    setMediaRoots(detail?.allowedMediaRoots.join('\n') ?? '')
    setDevUiUrl(detail?.devUiUrl ?? '')
    setConcurrency(detail?.actionConcurrencyLimit?.toString() ?? '')
  }, [detail])

  const save = async (operation: () => Promise<PluginPackageDetail>) => {
    if (busy) return
    setBusy(true)
    setNotice(null)
    try {
      const next = await operation()
      if (!next) throw new Error(t('plugin.manage.notWired'))
      setNotice({ tone: 'success', message: t('plugin.manage.saved') })
      setNonce((value) => value + 1)
    } catch (cause) {
      setNotice({ tone: 'error', message: t('plugin.manage.saveFailed', { message: cause instanceof Error ? cause.message : String(cause) }) })
    } finally {
      setBusy(false)
    }
  }

  const reload = async () => {
    if (!port?.reloadPlugin || busy) {
      setNotice({ tone: 'error', message: t('plugin.manage.notWired') })
      return
    }
    setBusy(true)
    setNotice(null)
    try {
      const outcome = await port.reloadPlugin({ registrationId })
      if (!outcome.reloaded) throw new Error(outcome.warnings.join('；') || t('plugin.manage.notWired'))
      setNotice({ tone: 'success', message: t('plugin.manage.reloaded') })
      setNonce((value) => value + 1)
    } catch (cause) {
      setNotice({ tone: 'error', message: t('plugin.manage.reloadFailed', { message: cause instanceof Error ? cause.message : String(cause) }) })
    } finally {
      setBusy(false)
    }
  }

  if (resource.loading && !detail) return <div className="pm-page"><LoadingState label={t('plugin.manage.loading')} /></div>
  if (!detail) {
    return <div className="pm-page"><PageErrorState title={t('plugin.manage.title')} body={resource.error ?? t('common.dash')} onRetry={() => setNonce((value) => value + 1)} /></div>
  }

  const moveWidget = (slotId: string, direction: -1 | 1) => {
    if (!port?.setPluginWidgetOrder) {
      setNotice({ tone: 'error', message: t('plugin.manage.notWired') })
      return
    }
    const order = [...detail.widgetOrder]
    const index = order.indexOf(slotId)
    const target = index + direction
    if (index < 0 || target < 0 || target >= order.length) return
    ;[order[index], order[target]] = [order[target], order[index]]
    void save(() => port.setPluginWidgetOrder!(registrationId, order))
  }

  const clearKv = async () => {
    if (!port?.clearPluginKv || busy) {
      setNotice({ tone: 'error', message: t('plugin.manage.notWired') })
      return
    }
    if (!window.confirm(t('plugin.manage.clearKvConfirm'))) return
    setBusy(true)
    try {
      await port.clearPluginKv(registrationId)
      setNotice({ tone: 'success', message: t('plugin.manage.saved') })
      setNonce((value) => value + 1)
    } catch (cause) {
      setNotice({ tone: 'error', message: cause instanceof Error ? cause.message : String(cause) })
    } finally {
      setBusy(false)
    }
  }

  const services = navigation?.items.filter((item) => item.kind === 'service') ?? []
  return (
    <div className="pm-page pm-page--wide pm-plugin-manage">
      <div className="pm-page__top">
        <div>
          <h2 className="pm-page__title">{detail.name}</h2>
          <Mono>{detail.manifestId}</Mono>
        </div>
        <ActionButton variant="primary" pending={busy} pendingLabel={t('plugin.manage.reloading')} onClick={() => void reload()}>
          {t('plugin.manage.reload')}
        </ActionButton>
      </div>
      {resource.warning ? <InlineNotice tone="warning">{resource.warning}</InlineNotice> : null}
      {notice ? <InlineNotice tone={notice.tone}>{notice.message}</InlineNotice> : null}
      {appearance.saveError ? <InlineNotice tone="warning">{appearance.saveError}</InlineNotice> : null}

      <Section title={t('plugin.manage.metadata')}>
        <KeyValueList items={[
          { label: t('register.registrationId'), value: <Mono>{detail.registrationId}</Mono> },
          { label: t('register.version'), value: detail.version ?? t('common.dash') },
          { label: t('register.kind'), value: detail.kind },
          { label: t('register.canonicalPath'), value: <Mono>{detail.path}</Mono> },
          { label: t('register.packageGeneration'), value: detail.packageGeneration },
          { label: t('register.authorizationRevision'), value: detail.authorizationRevision },
          { label: t('task.trusted'), value: detail.trusted ? t('common.yes') : t('common.no') },
          { label: t('task.availability.available'), value: detail.available ? t('common.yes') : t('common.no') },
        ]} />
      </Section>

      <Section title={t('plugin.manage.slots')}>
        <div className="pm-plugin-slotGroups">
          {SLOT_GROUPS.map((group) => {
            const contributions = detail.contributions[group.slot] as readonly (PluginContributionSlot | PluginThemeSpec)[]
            return (
              <fieldset className="pm-plugin-slotGroup" key={group.slot}>
                <legend>{t(group.label)}</legend>
                {contributions.length === 0 ? <p className="pm-page__stateText">{t('common.none')}</p> : null}
                {contributions.map((contribution) => {
                  const title = 'title' in contribution && contribution.title
                    ? contribution.title
                    : 'label' in contribution && contribution.label
                      ? contribution.label
                      : 'name' in contribution
                        ? contribution.name
                        : contribution.id
                  const enabled = detail.enabledSlots[group.slot][contribution.id] !== false
                  return (
                    <label className="pm-check" key={contribution.id}>
                      <input
                        type="checkbox"
                        checked={enabled}
                        disabled={busy || !port?.setPluginSlotEnabled}
                        aria-label={t('plugin.manage.slotEnabled', { group: t(group.label), title })}
                        onChange={(event) => {
                          if (!port?.setPluginSlotEnabled) return
                          void save(() => port.setPluginSlotEnabled!(registrationId, group.slot, contribution.id, event.target.checked))
                        }}
                      />
                      <span>{title}</span>
                      <Mono>{contribution.id}</Mono>
                    </label>
                  )
                })}
              </fieldset>
            )
          })}
        </div>
      </Section>

      {detail.contributions.dashboardWidgets.length > 0 ? (
        <Section title={t('plugin.manage.widgetOrder')}>
          <ul className="pm-list">
            {detail.widgetOrder.map((slotId, index) => {
              const widget = detail.contributions.dashboardWidgets.find((item) => item.id === slotId)
              return (
                <li className="pm-list__row pm-row pm-row--wrap" key={slotId}>
                  <span>{widget?.title ?? slotId}</span>
                  <ActionButton size="sm" disabled={index === 0 || busy} onClick={() => moveWidget(slotId, -1)}>{t('plugin.manage.moveUp')}</ActionButton>
                  <ActionButton size="sm" disabled={index === detail.widgetOrder.length - 1 || busy} onClick={() => moveWidget(slotId, 1)}>{t('plugin.manage.moveDown')}</ActionButton>
                </li>
              )
            })}
          </ul>
        </Section>
      ) : null}

      <Section title={t('plugin.manage.permissions')}>
        <div className="pm-plugin-permissions">
          {detail.declaredPermissions.map((permission) => (
            <label className="pm-check" key={permission}>
              <input
                type="checkbox"
                checked={detail.permissions.includes(permission)}
                disabled={busy || !port?.setPluginPermissions}
                onChange={(event) => {
                  if (!port?.setPluginPermissions) return
                  const next = event.target.checked
                    ? [...detail.permissions, permission]
                    : detail.permissions.filter((item) => item !== permission)
                  void save(() => port.setPluginPermissions!(registrationId, next, true))
                }}
              />
              <span>{permission}</span>
            </label>
          ))}
        </div>
        {detail.authorizedTargets.length > 0 ? (
          <ul className="pm-list">
            {detail.authorizedTargets.map((target) => (
              <li className="pm-list__row" key={target.slotId}>
                <strong>{target.slotId}</strong>
                <Mono>{[...target.manifestIds, ...target.kinds].join(' · ')}</Mono>
              </li>
            ))}
          </ul>
        ) : null}
        <label className="pm-field__label" htmlFor="pm-plugin-media-roots">{t('plugin.manage.mediaRoots')}</label>
        <textarea id="pm-plugin-media-roots" className="pm-input pm-notify-textarea" value={mediaRoots} onChange={(event) => setMediaRoots(event.target.value)} />
        <div><ActionButton disabled={busy || !port?.setPluginMediaRoots} onClick={() => {
          if (!port?.setPluginMediaRoots) return
          const roots = mediaRoots.split(/\r?\n/).map((root) => root.trim()).filter(Boolean)
          void save(() => port.setPluginMediaRoots!(registrationId, roots))
        }}>{t('plugin.manage.saveMediaRoots')}</ActionButton></div>
      </Section>

      <Section title={t('plugin.manage.devUrl')}>
        <div className="pm-row pm-row--wrap">
          <input className="pm-input" aria-label={t('plugin.manage.devUrl')} value={devUiUrl} onChange={(event) => setDevUiUrl(event.target.value)} placeholder="http://127.0.0.1:5173" />
          <ActionButton disabled={busy || !port?.setPluginDevUiUrl} onClick={() => {
            if (!port?.setPluginDevUiUrl) return
            const normalized = devUiUrl.trim() ? validateDevUiUrl(devUiUrl.trim()) : null
            if (devUiUrl.trim() && !normalized) {
              setNotice({ tone: 'error', message: t('plugin.manage.devUrlInvalid') })
              return
            }
            void save(() => port.setPluginDevUiUrl!(registrationId, normalized))
          }}>{t('plugin.manage.saveDevUrl')}</ActionButton>
        </div>
        <div className="pm-row pm-row--wrap">
          <label className="pm-field__label" htmlFor="pm-plugin-concurrency">{t('plugin.manage.concurrency')}</label>
          <select id="pm-plugin-concurrency" className="pm-select" value={concurrency} onChange={(event) => setConcurrency(event.target.value)}>
            <option value="">{t('plugin.manage.concurrencyDefault', { count: detail.effectiveActionConcurrencyLimit })}</option>
            {[1, 2, 3, 4, 5, 6, 7, 8].map((value) => <option value={value} key={value}>{value}</option>)}
          </select>
          <ActionButton disabled={busy || !port?.setPluginActionConcurrency} onClick={() => {
            if (!port?.setPluginActionConcurrency) return
            void save(() => port.setPluginActionConcurrency!(registrationId, concurrency ? Number(concurrency) : null))
          }}>{t('plugin.manage.saveConcurrency')}</ActionButton>
        </div>
      </Section>

      <Section title={t('plugin.manage.kv')}>
        <p className="pm-page__text">{t('plugin.manage.kvUsage', { entries: detail.kvUsage.entries, used: detail.kvUsage.usedBytes, max: detail.kvUsage.maxBytes })}</p>
        <div><ActionButton variant="danger" disabled={busy || detail.kvUsage.entries === 0} onClick={() => void clearKv()}>{t('plugin.manage.clearKv')}</ActionButton></div>
      </Section>

      <Section title={t('plugin.manage.dependencies')}>
        {detail.serviceDependencies.length === 0 ? <p className="pm-page__stateText">{t('plugin.manage.noDependencies')}</p> : null}
        {detail.serviceDependencies.length > 0 ? (
          <div className="pm-row pm-row--wrap">
            <select className="pm-select" aria-label={t('plugin.manage.bindService')} value={binding} onChange={(event) => setBinding(event.target.value)}>
              <option value="">{t('common.dash')}</option>
              {services.map((service) => <option value={service.id} key={service.id}>{service.name}</option>)}
            </select>
            <ActionButton disabled={!binding || busy || !port?.bindPluginService} onClick={() => {
              if (!port?.bindPluginService || !binding) return
              setBusy(true)
              void port.bindPluginService(registrationId, binding).then(() => {
                setNotice({ tone: 'success', message: t('plugin.manage.saved') })
                setNonce((value) => value + 1)
              }).catch((cause: unknown) => {
                setNotice({ tone: 'error', message: cause instanceof Error ? cause.message : String(cause) })
              }).finally(() => setBusy(false))
            }}>{t('plugin.manage.bindService')}</ActionButton>
          </div>
        ) : null}
        <ul className="pm-list">
          {resource.dependencies.map((dependency) => (
            <li className="pm-list__row pm-stack pm-stack--tight" key={dependency.serviceManifestId}>
              <strong>{dependency.serviceManifestId}</strong>
              <span className="pm-meta">{dependency.state} · {dependency.serviceVersion ?? t('common.dash')}</span>
              {dependency.sessionId ? <Mono>{dependency.sessionId}</Mono> : null}
              <div className="pm-page__actions">
                {(['start', 'stop', 'restart'] as const).map((action) => (
                  <ActionButton size="sm" key={action} disabled={!dependency.serviceRegistrationId || busy || !port?.controlPluginService} onClick={() => {
                    if (!port?.controlPluginService || !dependency.serviceRegistrationId) return
                    if (dependency.shared && action !== 'start' && !window.confirm(t('plugin.manage.clearKvConfirm'))) return
                    setBusy(true)
                    void port.controlPluginService(registrationId, dependency.serviceRegistrationId!, action, true).then(() => {
                      setNonce((value) => value + 1)
                    }).catch((cause: unknown) => {
                      setNotice({ tone: 'error', message: cause instanceof Error ? cause.message : String(cause) })
                    }).finally(() => setBusy(false))
                  }}>{t(`plugin.manage.service${action[0].toUpperCase()}${action.slice(1)}` as MessageKey)}</ActionButton>
                ))}
                <ActionButton size="sm" disabled={!dependency.serviceRegistrationId || busy || !port?.unbindPluginService} onClick={() => {
                  if (!port?.unbindPluginService || !dependency.serviceRegistrationId) return
                  setBusy(true)
                  void port.unbindPluginService(registrationId, dependency.serviceRegistrationId).then(() => {
                    setNonce((value) => value + 1)
                  }).catch((cause: unknown) => {
                    setNotice({ tone: 'error', message: cause instanceof Error ? cause.message : String(cause) })
                  }).finally(() => setBusy(false))
                }}>{t('plugin.manage.unbindService')}</ActionButton>
              </div>
            </li>
          ))}
        </ul>
      </Section>

      {detail.themes.length > 0 ? (
        <Section title={t('plugin.manage.themeDiagnostics')}>
          <div className="pm-plugin-themes">
            {detail.themes.map((theme) => (
              <article className="pm-card" key={theme.id}>
                <div className="pm-section__head">
                  <h3 className="pm-card__title">{theme.name}</h3>
                  <ActionButton size="sm" onClick={() => {
                    void appearance.update({ preference: theme.globalId as typeof appearance.state.preference })
                  }}>{t('plugin.manage.useTheme')}</ActionButton>
                </div>
                {theme.diagnostics.warnings.map((warning: string) => <InlineNotice tone="warning" key={warning}>{warning}</InlineNotice>)}
                {theme.diagnostics.contrast.filter((check) => !check.passesAa).map((check) => (
                  <p className="pm-meta" key={`${check.foreground}-${check.background}`}>
                    {t('plugin.manage.contrastFail', {
                      foreground: check.foreground,
                      background: check.background,
                      ratio: check.ratio,
                    })}
                  </p>
                ))}
              </article>
            ))}
          </div>
        </Section>
      ) : null}

      <Section title={t('plugin.manage.runs')}>
        {resource.runs.length === 0 ? <p className="pm-page__stateText">{t('plugin.manage.noRuns')}</p> : (
          <div className="pm-declarative__tableWrap">
            <table>
              <thead><tr><th>{t('task.runId')}</th><th>{t('task.startedAt')}</th><th>{t('task.exitCode')}</th><th>{t('common.more')}</th></tr></thead>
              <tbody>
                {resource.runs.map((run) => (
                  <tr key={run.id}>
                    <td><Mono>{run.id}</Mono><br /><span className="pm-meta">{run.actionId} · {actionLabel(run.state)}</span></td>
                    <td className="pm-tabular" title={isoTitle(run.startedAt)}>{formatDateTime(run.startedAt)}</td>
                    <td className="pm-tabular">{run.exitCode ?? t('common.dash')}</td>
                    <td>{run.state === 'running' ? <ActionButton size="sm" disabled={!port?.cancelPluginAction} onClick={() => {
                      if (!port?.cancelPluginAction) return
                      void port.cancelPluginAction(run.id).then(() => setNonce((value) => value + 1)).catch((cause: unknown) => {
                        setNotice({ tone: 'error', message: cause instanceof Error ? cause.message : String(cause) })
                      })
                    }}>{t('plugin.manage.cancelRun')}</ActionButton> : null}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Section>

      <Section title={t('protocol.title')}>
        {!port?.listPluginActionRuns ? (
          <p className="pm-page__text">{t('protocol.pluginNotWired')}</p>
        ) : resource.runs.length === 0 ? (
          <p className="pm-page__text">{t('protocol.pluginNoRuns')}</p>
        ) : (
          <PluginProtocolDiagnostics runs={resource.runs} />
        )}
      </Section>

      <div className="pm-page__actions">
        <ActionButton onClick={() => navigate(`/dashboard`)}>{t('page.goDashboard')}</ActionButton>
      </div>
    </div>
  )
}

/** 按动作运行展示真实协议警告；没有任何警告时给诚实空态。 */
function PluginProtocolDiagnostics({ runs }: { runs: readonly PluginActionRunView[] }) {
  const groups = pluginRunWarnings(runs)
  if (groups.length === 0) {
    return <p className="pm-page__text">{t('protocol.pluginEmpty')}</p>
  }
  return (
    <div className="pm-stack pm-stack--tight">
      <p className="pm-page__stateText">{t('protocol.rawNote')}</p>
      <ul className="pm-list">
        {groups.map((group) => (
          <li
            key={group.runId}
            className="pm-list__row pm-stack pm-stack--tight"
            aria-label={t('plugin.manage.runRowLabel', { runId: group.runId })}
          >
            <div className="pm-row pm-row--wrap">
              <Mono>{group.runId}</Mono>
              <span className="pm-meta">{group.actionId}</span>
            </div>
            {group.warnings.map((warning, index) => (
              <div className="pm-stack pm-stack--tight" key={`${warning.key}-${index}`}>
                <div className="pm-row pm-row--wrap">
                  {warning.code ? <StatusBadge label={warning.code} tone="warning" /> : null}
                </div>
                <p className="pm-page__text">{warning.message}</p>
              </div>
            ))}
          </li>
        ))}
      </ul>
    </div>
  )
}

export function PluginViewPage({ registrationId, viewId }: { registrationId: string; viewId: string }) {
  const { port, theme, navigate } = usePluginHost()
  const [nonce, setNonce] = useState(0)
  const resource = usePackageResource(port, registrationId, nonce)
  const [reloading, setReloading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const detail = resource.detail
  const view = useMemo(
    () => detail?.contributions.sidebarPages.find((candidate) => candidate.id === viewId) ?? null,
    [detail, viewId],
  )

  if (resource.loading && !detail) return <div className="pm-page"><LoadingState label={t('plugin.manage.loading')} /></div>
  if (!detail) return <div className="pm-page"><PageErrorState title={t('route.pluginView')} body={resource.error ?? t('common.dash')} onRetry={() => setNonce((value) => value + 1)} /></div>

  const reload = async () => {
    if (!port?.reloadPlugin || reloading) return
    setReloading(true)
    setError(null)
    try {
      const outcome = await port.reloadPlugin({ registrationId })
      if (!outcome.reloaded) throw new Error(outcome.warnings.join('；'))
      setNonce((value) => value + 1)
    } catch (cause) {
      setError(t('plugin.manage.reloadFailed', { message: cause instanceof Error ? cause.message : String(cause) }))
    } finally {
      setReloading(false)
    }
  }

  const enabled = view !== null &&
    detail.available &&
    detail.trusted &&
    detail.enabledSlots.sidebarPages[view.id] !== false
  return (
    <div className="pm-page pm-page--wide pm-plugin-view">
      <header className="pm-page__header">
        <div className="pm-page__top">
          <div>
            <div className="pm-row pm-row--wrap">
              <StatusBadge label={view?.title ?? viewId} tone="neutral" />
              <StatusBadge label={detail.available && detail.trusted ? t('task.availability.available') : t('task.availability.unavailable')} tone={detail.available && detail.trusted ? 'success' : 'warning'} />
              {detail.devUiUrl ? <StatusBadge label={t('plugin.view.development')} tone="warning" /> : null}
            </div>
            <p className="pm-card__subtitle">{detail.name} · <Mono>{detail.manifestId}</Mono></p>
          </div>
          <div className="pm-page__actions">
            <ActionButton pending={reloading} pendingLabel={t('plugin.manage.reloading')} onClick={() => void reload()}>{t('plugin.manage.reload')}</ActionButton>
            <ActionButton onClick={() => navigate(pluginManagePath(registrationId))}>{t('plugin.view.settings')}</ActionButton>
          </div>
        </div>
      </header>
      {error ? <InlineNotice tone="error">{error}</InlineNotice> : null}
      {!detail.available || !detail.trusted ? <InlineNotice tone="warning">{t('plugin.view.packageUnavailable')}</InlineNotice> : null}
      {!enabled || !view ? <InlineNotice tone="warning">{t('plugin.view.unavailable')}</InlineNotice> : (
        <PluginSlotHost
          key={`${detail.packageGeneration}:${detail.authorizationRevision}:${view.id}`}
          detail={detail}
          contribution={view}
          slotType="sidebarPage"
          slotId={view.id}
          port={port!}
          theme={theme}
          navigate={navigate}
        />
      )}
    </div>
  )
}
