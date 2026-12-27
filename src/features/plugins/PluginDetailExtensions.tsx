import { useEffect, useMemo, useRef, useState } from 'react'

import type {
  PluginActionRunView,
  PluginContributionAction,
  PluginContributionTab,
  PluginPackageDetail,
} from '@/api/client'
import { DeclarativeBlockRenderer } from '@/components/declarative-ui/BlockRenderer'
import {
  normalizeUiBlockDocuments,
  type UiBlockDocument,
} from '@/components/declarative-ui/model'
import {
  ActionButton,
  InlineNotice,
  LoadingState,
} from '@/components/pages/ui'
import { errorMessage } from '@/components/shell/format'
import { pluginViewPath } from '@/components/shell/router'
import { t, type MessageKey } from '@/i18n'

import { notWired, startPluginAction, waitForPluginAction } from './actionRunner'
import { usePluginHost } from './PluginHostContext'
import { PluginSlotHost } from './PluginSlotHost'

interface TargetContributions {
  tabs: PluginContributionTab[]
  actions: PluginContributionAction[]
}

interface ExtensionsState {
  contributions: TargetContributions | null
  details: Record<string, PluginPackageDetail | null>
  detailErrors: Record<string, string>
  loading: boolean
  loadError: string | null
  notWired: boolean
}

const INITIAL_STATE: ExtensionsState = {
  contributions: null,
  details: {},
  detailErrors: {},
  loading: true,
  loadError: null,
  notWired: false,
}

interface ActionOutcome {
  action: PluginContributionAction
  documents: UiBlockDocument[]
  state: PluginActionRunView['state']
}

/**
 * 任务/服务详情页的增量插件槽（doc/04 §15.7）：
 * - 标签与动作由后端 `get_plugin_contributions` 按目标登记项给出，宿主不本地拼装；
 * - 标签复用 PluginSlotHost（declarative / iframe），动作经 8.1 真实插件动作 IPC，
 *   slot 形如 `detailAction:<slotId>`，并携带目标登记 UUID；
 * - 宿主现有运行/停止/日志等区域完全不参与本组件，只做追加渲染；
 * - 页面端口缺失对应方法时明确“尚未接入”，不伪造任何结果。
 */
export function PluginDetailExtensions({
  targetRegistrationId,
  targetKind,
}: {
  targetRegistrationId: string
  targetKind: 'task' | 'service'
}) {
  const { port, theme, navigate } = usePluginHost()
  const [state, setState] = useState<ExtensionsState>(INITIAL_STATE)
  const [nonce, setNonce] = useState(0)
  const [activeTabId, setActiveTabId] = useState<string | null>(null)
  const [pendingActionId, setPendingActionId] = useState<string | null>(null)
  const [notice, setNotice] = useState<{ tone: 'info' | 'error' | 'success'; message: string } | null>(null)
  const [outcome, setOutcome] = useState<ActionOutcome | null>(null)
  const aliveRef = useRef(true)

  useEffect(() => {
    aliveRef.current = true
    return () => { aliveRef.current = false }
  }, [])

  useEffect(() => {
    let alive = true
    if (!port?.getPluginContributions || !port.getPluginPackageDetail) {
      setState({ ...INITIAL_STATE, loading: false, notWired: true })
      return undefined
    }
    setState((current) => ({ ...current, loading: true, loadError: null }))
    port.getPluginContributions(targetRegistrationId).then(async (contributions) => {
      const ids = [
        ...new Set(
          [...contributions.tabs, ...contributions.actions].map((item) => item.pluginRegistrationId),
        ),
      ]
      const results = await Promise.allSettled(
        ids.map((id) => port.getPluginPackageDetail!(id)),
      )
      if (!alive) return
      const details: Record<string, PluginPackageDetail | null> = {}
      const detailErrors: Record<string, string> = {}
      results.forEach((result, index) => {
        const id = ids[index]
        if (result.status === 'fulfilled') {
          details[id] = result.value
        } else {
          details[id] = null
          detailErrors[id] = errorMessage(result.reason)
        }
      })
      setState({ contributions, details, detailErrors, loading: false, loadError: null, notWired: false })
    }).catch((cause: unknown) => {
      if (!alive) return
      setState({ ...INITIAL_STATE, loading: false, loadError: errorMessage(cause) })
    })
    return () => { alive = false }
  }, [nonce, port, targetRegistrationId])

  const tabs = state.contributions?.tabs ?? []
  const actions = state.contributions?.actions ?? []
  const activeTab = useMemo(() => {
    if (tabs.length === 0) return null
    return tabs.find((tab) => tab.slotId === activeTabId) ?? tabs[0]
  }, [activeTabId, tabs])

  const runAction = async (action: PluginContributionAction) => {
    const detail = state.details[action.pluginRegistrationId]
    if (!port || !detail) {
      setNotice({ tone: 'error', message: state.detailErrors[action.pluginRegistrationId] ?? t('plugin.manage.notWired') })
      return
    }
    if (action.kind === 'open_view') {
      if (!action.viewId) {
        setNotice({ tone: 'error', message: notWired(`detailAction:${action.slotId}`).message })
        return
      }
      navigate(pluginViewPath(action.pluginRegistrationId, action.viewId))
      return
    }
    if (action.kind !== 'invoke_action' || !action.actionId) {
      setNotice({ tone: 'error', message: notWired(`detailAction:${action.slotId}`).message })
      return
    }
    setPendingActionId(action.slotId)
    setNotice(null)
    try {
      const started = await startPluginAction(
        port,
        detail,
        action.actionId,
        `detailAction:${action.slotId}`,
        {},
        targetRegistrationId,
      )
      const completed = await waitForPluginAction(
        port,
        detail.registrationId,
        started,
        () => !aliveRef.current,
      )
      if (!aliveRef.current) return
      setOutcome({ action, documents: normalizeUiBlockDocuments(completed.result?.uiBlocks ?? []), state: completed.state })
      setNotice({
        tone: completed.state === 'succeeded' ? 'success' : 'error',
        message: t(`plugin.actionState.${completed.state}` as MessageKey),
      })
    } catch (cause) {
      if (!aliveRef.current) return
      setNotice({ tone: 'error', message: cause instanceof Error ? cause.message : String(cause) })
    } finally {
      if (aliveRef.current) setPendingActionId(null)
    }
  }

  if (state.loading) {
    return <LoadingState label={t('plugin.view.refreshing')} />
  }
  if (state.notWired) {
    return <InlineNotice tone="warning">{t('plugin.manage.notWired')}</InlineNotice>
  }
  if (state.loadError) {
    return (
      <div className="pm-stack pm-stack--tight">
        <InlineNotice tone="error">{state.loadError}</InlineNotice>
        <div className="pm-page__actions">
          <ActionButton size="sm" onClick={() => setNonce((value) => value + 1)}>
            {t('common.retry')}
          </ActionButton>
        </div>
      </div>
    )
  }
  if (tabs.length === 0 && actions.length === 0) {
    // 目标没有启用的插件扩展时保持安静：宿主页面不受影响，也不显示伪内容。
    return null
  }

  return (
    <div className="pm-plugin-detail">
      {notice ? <InlineNotice tone={notice.tone}>{notice.message}</InlineNotice> : null}

      {tabs.length > 0 ? (
        <section className="pm-stack" aria-label={t('plugin.detail.tabs')}>
          <div className="pm-gateway__tabs" role="tablist" aria-label={t('plugin.detail.tabs')}>
            {tabs.map((tab) => (
              <button
                key={tab.slotId}
                type="button"
                role="tab"
                id={`pm-plugin-tab-${targetKind}-${tab.slotId}`}
                className="pm-gateway__tab"
                aria-selected={activeTab?.slotId === tab.slotId}
                aria-controls={`pm-plugin-panel-${targetKind}-${tab.slotId}`}
                onClick={() => setActiveTabId(tab.slotId)}
              >
                {tab.title}
                {tab.pluginName ? <span className="pm-meta"> · {tab.pluginName}</span> : null}
              </button>
            ))}
          </div>
          {activeTab ? (() => {
            const detail = state.details[activeTab.pluginRegistrationId]
            const detailError = state.detailErrors[activeTab.pluginRegistrationId] ?? null
            const panelEnabled = detail !== null &&
              detail.available &&
              detail.trusted &&
              detail.enabledSlots.detailTabs[activeTab.slotId] !== false
            return (
              <div
                className="pm-stack"
                role="tabpanel"
                id={`pm-plugin-panel-${targetKind}-${activeTab.slotId}`}
                aria-labelledby={`pm-plugin-tab-${targetKind}-${activeTab.slotId}`}
              >
                {!detail ? <InlineNotice tone="error">{detailError ?? t('plugin.manage.notWired')}</InlineNotice> : null}
                {detail && !detail.available ? <InlineNotice tone="warning">{t('plugin.view.packageUnavailable')}</InlineNotice> : null}
                {detail && detail.available && !detail.trusted ? <InlineNotice tone="warning">{t('task.untrusted')}</InlineNotice> : null}
                {detail && detail.available && detail.trusted && !panelEnabled ? (
                  <InlineNotice tone="warning">{t('plugin.detail.noContributions')}</InlineNotice>
                ) : null}
                {detail && panelEnabled ? (
                  <PluginSlotHost
                    key={`${detail.packageGeneration}:${detail.authorizationRevision}:${activeTab.slotId}`}
                    detail={detail}
                    contribution={activeTab}
                    slotType="detailTab"
                    slotId={activeTab.slotId}
                    port={port!}
                    theme={theme}
                    navigate={navigate}
                    target={{
                      registrationId: targetRegistrationId,
                      manifestId: activeTab.targetManifestId,
                      kind: targetKind,
                      executionId: null,
                    }}
                  />
                ) : null}
              </div>
            )
          })() : null}
        </section>
      ) : null}

      {actions.length > 0 ? (
        <div className="pm-page__actions" aria-label={t('plugin.detail.actions')}>
          {actions.map((action) => {
            const detail = state.details[action.pluginRegistrationId]
            const disabled = !detail || !detail.available || !detail.trusted
            return (
              <ActionButton
                key={action.slotId}
                pending={pendingActionId === action.slotId}
                pendingLabel={t('declarative.actionPending')}
                disabled={disabled}
                reason={disabled
                  ? detailErrorReason(state.detailErrors[action.pluginRegistrationId])
                  : ''}
                onClick={() => { void runAction(action) }}
              >
                {action.label}
              </ActionButton>
            )
          })}
        </div>
      ) : null}

      {outcome ? (
        <section className="pm-card" aria-label={t('plugin.detail.result')}>
          <div className="pm-section__head">
            <h3 className="pm-card__title">
              {t('plugin.detail.result')} · {outcome.action.pluginName}
            </h3>
            <ActionButton size="sm" onClick={() => setOutcome(null)}>
              {t('plugin.detail.closeResult')}
            </ActionButton>
          </div>
          {outcome.documents.length > 0 ? (
            <DeclarativeBlockRenderer
              documents={outcome.documents}
              port={port!}
              detail={state.details[outcome.action.pluginRegistrationId] ?? undefined}
              slot={`detailAction:${outcome.action.slotId}`}
              targetRegistrationId={targetRegistrationId}
              navigate={navigate}
            />
          ) : null}
        </section>
      ) : null}
    </div>
  )
}

function detailErrorReason(error: string | undefined): string {
  return error ?? t('plugin.manage.notWired')
}
