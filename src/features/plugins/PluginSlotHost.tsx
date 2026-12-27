import { useCallback, useEffect, useRef, useState } from 'react'

import type { PluginActionRunView, PluginPackageDetail } from '@/api/client'
import { DeclarativeBlockRenderer } from '@/components/declarative-ui/BlockRenderer'
import {
  applyUiBlockDocuments,
  normalizeUiBlockDocuments,
  type UiBlockDocument,
} from '@/components/declarative-ui/model'
import type { PagesPort } from '@/components/pages/port'
import { ActionButton, InlineNotice, LoadingState } from '@/components/pages/ui'
import { t } from '@/i18n'

import { startPluginAction, waitForPluginAction } from './actionRunner'
import type { PluginFrameTarget, PluginFrameTheme } from './bridge'
import { PluginIframeHost } from './PluginIframeHost'

export interface PluginSlotContribution {
  title?: string | null
  renderer?: string | null
  source?: string | null
  entry?: string | null
  actionId?: string | null
  refreshSeconds?: number | null
}

export interface PluginSlotHostProps {
  detail: PluginPackageDetail
  contribution: PluginSlotContribution
  slotType: 'sidebarPage' | 'dashboardWidget' | 'detailTab'
  slotId: string
  port: PagesPort
  theme: PluginFrameTheme
  navigate?: (path: string) => void
  target?: PluginFrameTarget
}

export function PluginSlotHost({
  detail,
  contribution,
  slotType,
  slotId,
  port,
  theme,
  navigate,
  target,
}: PluginSlotHostProps) {
  const [documents, setDocuments] = useState<UiBlockDocument[]>([])
  const [pending, setPending] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [refreshNonce, setRefreshNonce] = useState(0)
  const pendingRef = useRef(false)
  const activeRunRef = useRef<string | null>(null)
  const aliveRef = useRef(true)
  const slot = `${slotType}:${slotId}`

  const acceptRun = useCallback((run: PluginActionRunView) => {
    const incoming = normalizeUiBlockDocuments(run.result?.uiBlocks ?? [])
    if (incoming.length > 0) setDocuments((current) => applyUiBlockDocuments(current, incoming))
  }, [])

  const load = useCallback(async (clear: boolean) => {
    const actionId = contribution.actionId
    if (!actionId || pendingRef.current) return
    pendingRef.current = true
    setPending(true)
    setError(null)
    if (clear) setDocuments([])
    try {
      const started = await startPluginAction(
        port,
        detail,
        actionId,
        slot,
        {},
        target?.registrationId ?? null,
      )
      activeRunRef.current = started.id
      const completed = await waitForPluginAction(
        port,
        detail.registrationId,
        started,
        () => !aliveRef.current,
      )
      activeRunRef.current = null
      if (!aliveRef.current) return
      acceptRun(completed)
    } catch (cause) {
      if (aliveRef.current) setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      activeRunRef.current = null
      pendingRef.current = false
      if (aliveRef.current) setPending(false)
    }
  }, [acceptRun, contribution.actionId, detail, port, slot, target?.registrationId])

  useEffect(() => {
    aliveRef.current = true
    setDocuments([])
    void load(true)
    return () => {
      aliveRef.current = false
      const runId = activeRunRef.current
      activeRunRef.current = null
      if (runId) void port.cancelPluginAction?.(runId).catch(() => {})
    }
  }, [load, refreshNonce, port])

  useEffect(() => {
    const seconds = contribution.refreshSeconds
    if (!seconds || seconds < 10 || contribution.renderer !== 'declarative') return undefined
    const timer = window.setInterval(() => {
      if (!pendingRef.current) void load(false)
    }, seconds * 1000)
    return () => window.clearInterval(timer)
  }, [contribution.refreshSeconds, contribution.renderer, load])

  if (contribution.renderer === 'iframe') {
    if (!contribution.entry) return <InlineNotice tone="error">{t('plugin.view.unavailable')}</InlineNotice>
    return (
      <PluginIframeHost
        detail={detail}
        entry={contribution.entry}
        slotType={slotType}
        slotId={slotId}
        theme={theme}
        port={port}
        target={target}
        title={contribution.title ?? undefined}
      />
    )
  }

  if (contribution.renderer !== 'declarative' || !contribution.actionId) {
    return <InlineNotice tone="warning">{t('plugin.view.unavailable')}</InlineNotice>
  }

  const enabledViewIds = [
    ...detail.contributions.sidebarPages.filter((view) => detail.enabledSlots.sidebarPages[view.id] !== false),
    ...detail.contributions.detailTabs.filter((view) => detail.enabledSlots.detailTabs[view.id] !== false),
  ].map((view) => view.id)

  return (
    <div className="pm-plugin-declarative">
      <div className="pm-plugin-declarative__toolbar">
        <ActionButton
          size="sm"
          pending={pending}
          pendingLabel={t('plugin.view.refreshing')}
          onClick={() => setRefreshNonce((value) => value + 1)}
        >
          {t('plugin.view.refresh')}
        </ActionButton>
      </div>
      {pending && documents.length === 0 ? <LoadingState label={t('plugin.view.refreshing')} /> : null}
      {error ? <InlineNotice tone="error">{error}</InlineNotice> : null}
      {!pending && !error && documents.length === 0 ? (
        <p className="pm-page__stateText">{t('plugin.view.noContent')}</p>
      ) : null}
      <DeclarativeBlockRenderer
        documents={documents}
        port={port}
        detail={detail}
        enabledViewIds={enabledViewIds}
        slot={slot}
        targetRegistrationId={target?.registrationId ?? null}
        navigate={navigate}
        onActionComplete={acceptRun}
      />
    </div>
  )
}
