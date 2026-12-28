/**
 * AI 网关页面（doc/01 §6.11–6.12、doc/04 §4.10、§15.6）。
 *
 * 页头展示监听状态、回环地址说明、启停与地址复制；开启网关或改端口且存在运行中
 * 常驻服务时显示非阻塞重启提示。页内标签管理 Provider/模型路由、脚本 AI 策略、
 * 外部调用方与登记项授权、调用审计台账；全部读写走真实 IPC，成功后权威回读。
 */
import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from 'react'

import type {
  AiProviderView,
  ExternalCallerView,
  GatewayPrincipalUsage,
  GatewaySettings,
  GatewayStatus,
  GatewayUsageSummary,
  ModelRouteView,
} from '@/api/client'
import { describeFailure } from '@/components/pages/errors'
import type { PagesPort } from '@/components/pages/port'
import {
  ActionButton,
  CopyButton,
  InlineNotice,
  LoadingState,
  StatusBadge,
} from '@/components/pages/ui'
import type { ShellNavigationSnapshot } from '@/components/shell/contracts'
import { t } from '@/i18n'

import { GatewayAuditPanel } from './GatewayAuditPanel'
import { GatewayCallersPanel } from './GatewayCallersPanel'
import { GatewayModelRoutesPanel } from './GatewayModelRoutesPanel'
import { GatewayPermissionMatrix } from './GatewayPermissionMatrix'
import { GatewayProvidersPanel } from './GatewayProvidersPanel'
import { GatewayScriptPolicyPanel } from './GatewayScriptPolicyPanel'
import {
  circuitPrincipalsText,
  gatewayBaseUrl,
  gatewayMcpUrl,
  gatewaySettingsToForm,
  gatewayStatusBadge,
  gatewayToggleSettings,
  quotaProgress,
  validateGatewaySettingsForm,
  type GatewayQuotaProgress,
  type GatewaySettingsErrors,
  type GatewaySettingsFormState,
  type RegistrationOption,
  type ReloadOutcome,
} from './gatewayModel'

interface GatewayBundle {
  settings: GatewaySettings
  status: GatewayStatus
}

/** 加载中/失败时的占位汇总：零值不会展示给用户（见 renderUsageCard 的守卫）。 */
const EMPTY_USAGE_SUMMARY: GatewayUsageSummary = {
  date: '',
  totalRequests: 0,
  errorRequests: 0,
  totalInputTokens: 0,
  totalOutputTokens: 0,
  principals: [],
}

interface ResourceState<T> {
  data: T
  loading: boolean
  loaded: boolean
  error: string | null
}

function useResource<T>(
  load: () => Promise<T>,
  initial: T,
): ResourceState<T> & { reload: () => Promise<ReloadOutcome<T>> } {
  const [state, setState] = useState<ResourceState<T>>({
    data: initial,
    loading: true,
    loaded: false,
    error: null,
  })
  const requestRef = useRef(0)
  const loadRef = useRef(load)
  loadRef.current = load

  const reload = useCallback(async (): Promise<ReloadOutcome<T>> => {
    const request = ++requestRef.current
    setState((previous) => ({ ...previous, loading: true, error: null }))
    try {
      const data = await loadRef.current()
      if (request !== requestRef.current) return { ok: true }
      setState({ data, loading: false, loaded: true, error: null })
      return { ok: true, data }
    } catch (cause) {
      const message = describeFailure(cause).message
      if (request !== requestRef.current) return { ok: false, message }
      setState((previous) => ({ ...previous, loading: false, loaded: true, error: message }))
      return { ok: false, message }
    }
  }, [])

  useEffect(() => {
    void reload()
    return () => {
      requestRef.current += 1
    }
  }, [reload])

  return { ...state, reload }
}

type GatewayTab = 'overview' | 'routing' | 'policies' | 'access' | 'audit'

const TABS: readonly { id: GatewayTab; labelKey: Parameters<typeof t>[0] }[] = [
  { id: 'overview', labelKey: 'gateway.tab.overview' },
  { id: 'routing', labelKey: 'gateway.tab.routing' },
  { id: 'policies', labelKey: 'gateway.tab.policies' },
  { id: 'access', labelKey: 'gateway.tab.access' },
  { id: 'audit', labelKey: 'gateway.tab.audit' },
]

export interface GatewayPageProps {
  port: PagesPort
  nav: ShellNavigationSnapshot | null
  refreshToken?: number
  onGatewayChanged?: () => void
}

export function GatewayPage({ port, nav, refreshToken, onGatewayChanged }: GatewayPageProps) {
  const [tab, setTab] = useState<GatewayTab>('overview')
  const [notice, setNotice] = useState<{
    tone: 'success' | 'warning' | 'error'
    message: string
  } | null>(null)
  const [restartServices, setRestartServices] = useState<readonly string[] | null>(null)
  const [toggling, setToggling] = useState(false)
  const [saving, setSaving] = useState(false)
  const [settingsDraft, setSettingsDraft] = useState<GatewaySettingsFormState>(() =>
    gatewaySettingsToForm(null),
  )
  const [settingsErrors, setSettingsErrors] = useState<GatewaySettingsErrors>({})

  const toggleRef = useRef(false)
  const saveRef = useRef(false)

  const loadBundle = useCallback(async (): Promise<GatewayBundle> => {
    const [settings, status] = await Promise.all([
      port.getGatewaySettings(),
      port.getGatewayStatus(),
    ])
    return { settings, status }
  }, [port])
  const loadProviders = useCallback(() => port.listAiProviders(), [port])
  const loadRoutes = useCallback(() => port.listAiModelRoutes(), [port])
  const loadCallers = useCallback(() => port.listExternalCallers(), [port])

  const bundle = useResource<GatewayBundle | null>(loadBundle, null)
  const providers = useResource<AiProviderView[]>(loadProviders, [])
  const routes = useResource<ModelRouteView[]>(loadRoutes, [])
  const callers = useResource<ExternalCallerView[]>(loadCallers, [])

  const loadUsage = useCallback(() => port.getGatewayUsageSummary(), [port])
  const usage = useResource<GatewayUsageSummary>(loadUsage, EMPTY_USAGE_SUMMARY)

  const savedSettings = bundle.data?.settings ?? null
  const status = bundle.data?.status ?? null

  useEffect(() => {
    if (savedSettings) {
      setSettingsDraft(gatewaySettingsToForm(savedSettings))
      setSettingsErrors({})
    }
  }, [savedSettings])

  // 外部刷新（外壳导航失效信号递增 refreshToken）时重新拉取整个 bundle 与今日用量。
  const refreshTokenRef = useRef(refreshToken)
  useEffect(() => {
    if (refreshTokenRef.current === refreshToken) return
    refreshTokenRef.current = refreshToken
    void bundle.reload()
    void usage.reload()
  }, [refreshToken, bundle.reload, usage.reload])

  const registrations = useMemo<RegistrationOption[]>(
    () =>
      (nav?.items ?? []).map((item) => ({
        id: item.id,
        name: item.name,
        kind: item.kind,
      })),
    [nav],
  )

  const aliases = useMemo(() => routes.data.map((route) => route.alias), [routes.data])

  const runningServiceNames = useMemo(
    () =>
      (nav?.items ?? [])
        .filter(
          (item) =>
            item.kind === 'service' &&
            (item.summaryKind === 'running' || item.activeCount > 0),
        )
        .map((item) => item.name),
    [nav],
  )

  const handleToggle = async () => {
    if (toggleRef.current || !savedSettings || !bundle.data) return
    toggleRef.current = true
    setToggling(true)
    setNotice(null)
    const nextEnabled = savedSettings.enabled !== true
    try {
      await port.updateGatewaySettings(gatewayToggleSettings(savedSettings, nextEnabled))
      const reload = await bundle.reload()
      if (reload.ok) {
        setNotice({
          tone: 'success',
          message: nextEnabled ? t('gateway.enabledDone') : t('gateway.disabledDone'),
        })
        if (nextEnabled && runningServiceNames.length > 0) {
          setRestartServices(runningServiceNames)
        }
      } else {
        setNotice({
          tone: 'warning',
          message: t('gateway.reloadError', { message: reload.message ?? '' }),
        })
      }
      onGatewayChanged?.()
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t(nextEnabled ? 'gateway.enableError' : 'gateway.disableError', {
          message: describeFailure(cause).message,
        }),
      })
      // 失败分支重新拉取整个 bundle（设置+状态），不继续展示陈旧缓存。
      await bundle.reload()
    } finally {
      toggleRef.current = false
      setToggling(false)
    }
  }

  const handleSaveSettings = async () => {
    if (saveRef.current || !savedSettings || !bundle.data) return
    const result = validateGatewaySettingsForm(settingsDraft, savedSettings.enabled === true)
    if (!result.ok) {
      setSettingsErrors(result.errors)
      return
    }
    saveRef.current = true
    setSaving(true)
    setSettingsErrors({})
    setNotice(null)
    const previousPort = savedSettings.port
    try {
      await port.updateGatewaySettings(result.settings)
      const reload = await bundle.reload()
      if (reload.ok) {
        setNotice({ tone: 'success', message: t('gateway.saved') })
        if (result.settings.port !== previousPort && runningServiceNames.length > 0) {
          setRestartServices(runningServiceNames)
        }
      } else {
        setNotice({
          tone: 'warning',
          message: t('gateway.reloadError', { message: reload.message ?? '' }),
        })
      }
      onGatewayChanged?.()
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('gateway.saveError', { message: describeFailure(cause).message }),
      })
      // 失败分支重新拉取整个 bundle（设置+状态），不继续展示陈旧缓存。
      await bundle.reload()
    } finally {
      saveRef.current = false
      setSaving(false)
    }
  }

  const updateDraft = (patch: Partial<GatewaySettingsFormState>) => {
    setSettingsDraft((previous) => ({ ...previous, ...patch }))
    setSettingsErrors({})
  }

  const circuitBroken = status?.circuitBroken === true
  const statusBadge = gatewayStatusBadge(savedSettings, status)
  const busy = toggling || saving
  const usageReady = usage.loaded && usage.error === null
  const usageData = usage.data

  const renderOverview = () => {
    if (!status || !savedSettings) return null
    const principals = circuitPrincipalsText(
      status.circuitPrincipals ?? [],
      callers.data,
      registrations,
    )
    return (
      <div className="pm-stack">
        <section className="pm-card pm-stack" aria-label={t('gateway.tab.overview')}>
          <div className="pm-gateway-metrics">
            <div className="pm-summary">
              <span className="pm-summary__label">{t('gateway.metric.activeRunTokens')}</span>
              <p className="pm-summary__value">{status.activeRunTokens}</p>
              <p className="pm-field__hint">{t('gateway.metric.activeRunTokensHint')}</p>
            </div>
            <div className="pm-summary" data-attention={circuitBroken ? 'true' : undefined}>
              <span className="pm-summary__label">{t('gateway.metric.circuit')}</span>
              <div>
                <StatusBadge
                  label={
                    circuitBroken
                      ? t('gateway.metric.circuitBroken')
                      : t('gateway.metric.circuitOk')
                  }
                  tone={circuitBroken ? 'warning' : 'success'}
                />
              </div>
              <p className="pm-field__hint">
                {circuitBroken
                  ? t('gateway.circuit.brokenHint', {
                      principals: principals || t('common.dash'),
                    })
                  : t('gateway.circuit.okHint')}
              </p>
            </div>
          </div>
          <p className="pm-field__hint">{t('gateway.quota.note')}</p>
        </section>

        <section className="pm-card pm-stack" aria-label={t('gateway.usage.title')}>
          <div className="pm-section__head">
            <h3 className="pm-page__sectionTitle">{t('gateway.usage.title')}</h3>
            {usageReady && usageData ? (
              <span className="pm-meta pm-tabular">
                {t('gateway.usage.date', { date: usageData.date })}
              </span>
            ) : null}
          </div>
          {usage.loading && !usage.loaded ? (
            <LoadingState label={t('gateway.usage.loading')} />
          ) : null}
          {usage.error ? (
            <div className="pm-stack pm-stack--tight">
              <InlineNotice tone="error">
                {t('gateway.usage.loadError', { message: usage.error })}
              </InlineNotice>
              <div className="pm-page__actions">
                <ActionButton
                  size="sm"
                  onClick={() => void usage.reload()}
                  disabled={usage.loading}
                >
                  {t('gateway.retry')}
                </ActionButton>
              </div>
            </div>
          ) : null}
          {usageReady && usageData ? (
            <>
              <div className="pm-gateway-metrics">
                <div className="pm-summary">
                  <span className="pm-summary__label">{t('gateway.usage.totalRequests')}</span>
                  <p className="pm-summary__value">{usageData.totalRequests}</p>
                  {usageData.errorRequests > 0 ? (
                    <StatusBadge
                      label={t('gateway.usage.errorBadge', { count: usageData.errorRequests })}
                      tone="error"
                    />
                  ) : null}
                </div>
                <div className="pm-summary">
                  <span className="pm-summary__label">{t('gateway.usage.inputTokens')}</span>
                  <p className="pm-summary__value">{usageData.totalInputTokens}</p>
                </div>
                <div className="pm-summary">
                  <span className="pm-summary__label">{t('gateway.usage.outputTokens')}</span>
                  <p className="pm-summary__value">{usageData.totalOutputTokens}</p>
                </div>
              </div>
              {usageData.principals.length === 0 ? (
                <p className="pm-page__stateText">{t('gateway.usage.empty')}</p>
              ) : (
                <div className="pm-gateway-tableWrap">
                  <table
                    className="pm-gateway-usage-table"
                    aria-label={t('gateway.usage.tableLabel')}
                  >
                    <thead>
                      <tr>
                        <th scope="col">{t('gateway.usage.colPrincipal')}</th>
                        <th scope="col">{t('gateway.usage.colRequests')}</th>
                        <th scope="col">{t('gateway.usage.colTokens')}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {usageData.principals.map((principal) => (
                        <UsageRow key={principal.principalId} principal={principal} />
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </>
          ) : null}
        </section>

        <section className="pm-card pm-stack" aria-label={t('gateway.settings.title')}>
          <h3 className="pm-page__sectionTitle">{t('gateway.settings.title')}</h3>
          <form
            className="pm-stack pm-gateway-form"
            aria-label={t('gateway.settings.title')}
            onSubmit={(event: FormEvent) => {
              event.preventDefault()
              void handleSaveSettings()
            }}
            noValidate
          >
            <div className="pm-gateway-form__grid">
              <div className="pm-field">
                <label className="pm-field__label" htmlFor="pm-gateway-port">
                  {t('gateway.settings.port')}
                </label>
                <input
                  id="pm-gateway-port"
                  className="pm-input"
                  type="number"
                  min={1024}
                  max={65535}
                  step={1}
                  value={settingsDraft.port}
                  disabled={busy}
                  aria-invalid={settingsErrors.port ? true : undefined}
                  aria-describedby="pm-gateway-port-hint pm-gateway-port-error"
                  onChange={(event) => updateDraft({ port: event.target.value })}
                />
                <p className="pm-field__hint" id="pm-gateway-port-hint">
                  {t('gateway.settings.portHint')}
                </p>
                {settingsErrors.port ? (
                  <p className="pm-field__error" id="pm-gateway-port-error" role="alert">
                    {settingsErrors.port}
                  </p>
                ) : null}
              </div>
              <div className="pm-field">
                <label className="pm-field__label" htmlFor="pm-gateway-host">
                  {t('gateway.settings.listenHost')}
                </label>
                <input
                  id="pm-gateway-host"
                  className="pm-input"
                  type="text"
                  value="127.0.0.1"
                  readOnly
                  disabled
                  aria-describedby="pm-gateway-host-hint"
                />
                <p className="pm-field__hint" id="pm-gateway-host-hint">
                  {t('gateway.settings.listenHostHint')}
                </p>
              </div>
            </div>
            <label className="pm-check">
              <input
                type="checkbox"
                className="pm-radio"
                checked={settingsDraft.autoStart}
                disabled={busy}
                onChange={(event) => updateDraft({ autoStart: event.target.checked })}
              />
              <span>{t('gateway.settings.autoStart')}</span>
            </label>
            <div className="pm-page__actions">
              <ActionButton
                variant="primary"
                onClick={() => void handleSaveSettings()}
                pending={saving}
                pendingLabel={t('gateway.settings.saving')}
                disabled={toggling}
              >
                {t('gateway.settings.save')}
              </ActionButton>
            </div>
          </form>
        </section>
      </div>
    )
  }

  const headerReady = bundle.data !== null

  return (
    <div className="pm-page pm-gateway">
      <header className="pm-page__header" aria-label={t('gateway.headerLabel')}>
        <div className="pm-row pm-row--wrap">
          {headerReady && status ? (
            <>
              <StatusBadge label={statusBadge.label} tone={statusBadge.tone} />
              {statusBadge.bindError ? (
                <span className="pm-meta" role="alert">
                  {t('gateway.bindErrorHint', { message: statusBadge.bindError })}
                </span>
              ) : null}
              <span className="pm-meta">{t('gateway.listenAddress', { address: status.listenAddress })}</span>
            </>
          ) : null}
        </div>
        <p className="pm-page__text">{t('gateway.loopbackHint')}</p>
        {headerReady && status && savedSettings ? (
          <div className="pm-page__actions">
            <ActionButton
              variant="primary"
              onClick={() => void handleToggle()}
              pending={toggling}
              pendingLabel={
                savedSettings.enabled === true ? t('gateway.disabling') : t('gateway.enabling')
              }
              disabled={saving}
            >
              {savedSettings.enabled === true ? t('gateway.disable') : t('gateway.enable')}
            </ActionButton>
            <CopyButton
              value={gatewayBaseUrl(status.listenAddress)}
              label={t('gateway.copyBaseUrl')}
              visibleLabel={t('gateway.copyBaseUrl')}
              size="md"
            />
            <CopyButton
              value={gatewayMcpUrl(status.listenAddress)}
              label={t('gateway.copyMcpUrl')}
              visibleLabel={t('gateway.copyMcpUrl')}
              size="md"
            />
          </div>
        ) : null}

        {notice ? (
          <InlineNotice tone={notice.tone} role={notice.tone === 'error' ? 'alert' : 'status'}>
            {notice.message}
          </InlineNotice>
        ) : null}

        {restartServices && restartServices.length > 0 ? (
          <section className="pm-notice" data-tone="warning" aria-label={t('gateway.restart.title')}>
            <strong>{t('gateway.restart.title')}</strong>
            <p>{t('gateway.restart.body', { services: restartServices.join('、') })}</p>
            <div className="pm-page__actions">
              <ActionButton size="sm" onClick={() => setRestartServices(null)}>
                {t('gateway.restart.dismiss')}
              </ActionButton>
            </div>
          </section>
        ) : null}
      </header>

      {bundle.loading && !bundle.loaded ? (
        <LoadingState label={t('gateway.loading')} />
      ) : null}

      {bundle.error && !bundle.data ? (
        <div className="pm-stack pm-stack--tight">
          <InlineNotice tone="error">
            {t('gateway.loadError', { message: bundle.error })}
          </InlineNotice>
          <div className="pm-page__actions">
            <ActionButton size="sm" onClick={() => void bundle.reload()} disabled={bundle.loading}>
              {t('gateway.retry')}
            </ActionButton>
          </div>
        </div>
      ) : null}

      {bundle.data ? (
        <>
          <div className="pm-gateway__tabs" role="tablist" aria-label={t('gateway.tabsLabel')}>
            {TABS.map((item) => (
              <button
                key={item.id}
                type="button"
                role="tab"
                id={`pm-gateway-tab-${item.id}`}
                className="pm-gateway__tab"
                aria-selected={tab === item.id}
                aria-controls={`pm-gateway-panel-${item.id}`}
                onClick={() => setTab(item.id)}
              >
                {t(item.labelKey)}
              </button>
            ))}
          </div>
          <div
            className="pm-stack pm-gateway__panel"
            role="tabpanel"
            id={`pm-gateway-panel-${tab}`}
            aria-labelledby={`pm-gateway-tab-${tab}`}
          >
            {tab === 'overview' ? renderOverview() : null}
            {tab === 'routing' ? (
              <>
                <GatewayProvidersPanel
                  port={port}
                  providers={providers.data}
                  loading={providers.loading}
                  loaded={providers.loaded}
                  error={providers.error}
                  onReload={providers.reload}
                />
                <GatewayModelRoutesPanel
                  port={port}
                  providers={providers.data}
                  routes={routes.data}
                  loading={routes.loading}
                  loaded={routes.loaded}
                  error={routes.error}
                  onReload={routes.reload}
                />
              </>
            ) : null}
            {tab === 'policies' ? (
              <GatewayScriptPolicyPanel port={port} registrations={registrations} aliases={aliases} />
            ) : null}
            {tab === 'access' ? (
              <>
                <GatewayCallersPanel
                  port={port}
                  callers={callers.data}
                  loading={callers.loading}
                  loaded={callers.loaded}
                  error={callers.error}
                  aliases={aliases}
                  onReload={callers.reload}
                />
                <GatewayPermissionMatrix
                  port={port}
                  callers={callers.data}
                  registrations={registrations}
                />
              </>
            ) : null}
            {tab === 'audit' ? (
              <GatewayAuditPanel
                port={port}
                callers={callers.data}
                registrations={registrations}
              />
            ) : null}
          </div>
        </>
      ) : null}
    </div>
  )
}

/** 配额占用进度：有限额渲染可访问的进度条，无限制只显示文本。 */
function UsageMeter({
  meterLabel,
  progress,
}: {
  meterLabel: string
  progress: GatewayQuotaProgress
}) {
  if (progress.percent === null) {
    return <span className="pm-meta">{progress.label}</span>
  }
  return (
    <div className="pm-usageMeter">
      <div
        className="pm-usageMeter__track"
        role="progressbar"
        aria-label={meterLabel}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={progress.percent}
        aria-valuetext={progress.label}
        data-tone={progress.tone}
      >
        <div
          className="pm-usageMeter__fill"
          style={{ width: `${progress.percent}%` }}
        />
      </div>
      <span className="pm-meta pm-tabular">{progress.label}</span>
    </div>
  )
}

function UsageRow({ principal }: { principal: GatewayPrincipalUsage }) {
  const name = principal.principalName?.trim() || principal.principalId
  const tokenTotal = principal.inputTokens + principal.outputTokens
  return (
    <tr aria-label={t('gateway.usage.rowLabel', { name })}>
      <td>{name}</td>
      <td>
        <UsageMeter
          meterLabel={t('gateway.usage.requestMeterLabel', { name })}
          progress={quotaProgress(principal.requests, principal.dailyRequestLimit)}
        />
      </td>
      <td>
        <span className="pm-meta pm-tabular">
          {t('gateway.usage.tokenValue', {
            input: principal.inputTokens,
            output: principal.outputTokens,
          })}
        </span>
        <UsageMeter
          meterLabel={t('gateway.usage.tokenMeterLabel', { name })}
          progress={quotaProgress(tokenTotal, principal.dailyTokenLimit)}
        />
      </td>
    </tr>
  )
}
