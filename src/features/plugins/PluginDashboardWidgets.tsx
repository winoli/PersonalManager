import { useEffect, useMemo, useState } from 'react'

import type { PluginPackageDetail } from '@/api/client'
import { pluginViewPath } from '@/components/shell/router'
import type { ShellNavigationSnapshot } from '@/components/shell/contracts'
import { ActionButton, InlineNotice, LoadingState, Section } from '@/components/pages/ui'
import { t } from '@/i18n'

import { usePluginHost } from './PluginHostContext'
import { PluginSlotHost } from './PluginSlotHost'

interface LoadedPackages {
  details: PluginPackageDetail[]
  errors: string[]
  loading: boolean
}

/** 概览的增量扩展槽：导航只提供候选登记项，真实槽位与启停仍由包详情决定。 */
export function PluginDashboardWidgets({
  navigation,
  refreshToken,
}: {
  navigation: ShellNavigationSnapshot | null
  refreshToken: number
}) {
  const { port, theme, navigate } = usePluginHost()
  const registrationIds = useMemo(
    () => navigation?.items.filter((item) => item.kind === 'plugin').map((item) => item.id) ?? [],
    [navigation],
  )
  const key = registrationIds.join('\u0000')
  const [state, setState] = useState<LoadedPackages>({ details: [], errors: [], loading: false })

  useEffect(() => {
    let alive = true
    if (registrationIds.length === 0) {
      setState({ details: [], errors: [], loading: false })
      return undefined
    }
    if (!port?.getPluginPackageDetail) {
      setState({ details: [], errors: [t('plugin.manage.notWired')], loading: false })
      return undefined
    }
    setState((current) => ({ ...current, loading: true, errors: [] }))
    Promise.allSettled(registrationIds.map((id) => port.getPluginPackageDetail!(id))).then((results) => {
      if (!alive) return
      const details: PluginPackageDetail[] = []
      const errors: string[] = []
      results.forEach((result) => {
        if (result.status === 'fulfilled') details.push(result.value)
        else errors.push(result.reason instanceof Error ? result.reason.message : String(result.reason))
      })
      setState({ details, errors, loading: false })
    })
    return () => { alive = false }
    // key 是登记 UUID 的稳定序列化，避免导航快照对象刷新造成重复动作。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, port, refreshToken])

  if (registrationIds.length === 0) return null
  return (
    <Section title={t('dashboard.widgetsTitle')}>
      {state.loading && state.details.length === 0 ? <LoadingState label={t('plugin.manage.loading')} /> : null}
      {state.errors.map((error) => <InlineNotice tone="warning" key={error}>{error}</InlineNotice>)}
      <div className="pm-plugin-widgets">
        {state.details.flatMap((detail) => {
          if (!detail.available || !detail.trusted) return []
          const declared = detail.contributions.dashboardWidgets.filter(
            (widget) => detail.enabledSlots.dashboardWidgets[widget.id] !== false,
          )
          const order = new Map(detail.widgetOrder.map((id, index) => [id, index]))
          const widgets = [...declared].sort(
            (a, b) => (order.get(a.id) ?? Number.MAX_SAFE_INTEGER) - (order.get(b.id) ?? Number.MAX_SAFE_INTEGER),
          )
          const firstPage = detail.contributions.sidebarPages.find(
            (page) => detail.enabledSlots.sidebarPages[page.id] !== false,
          )
          return widgets.map((widget) => (
            <article
              className="pm-card pm-plugin-widget"
              data-size={widget.size ?? 'md'}
              key={`${detail.registrationId}:${widget.id}`}
            >
              <div className="pm-section__head">
                <div>
                  <h3 className="pm-card__title">{widget.title ?? widget.id}</h3>
                  <p className="pm-card__subtitle">{detail.name}</p>
                </div>
                {firstPage ? (
                  <ActionButton size="sm" onClick={() => navigate(pluginViewPath(detail.registrationId, firstPage.id))}>
                    {t('plugin.view.openPlugin')}
                  </ActionButton>
                ) : null}
              </div>
              <PluginSlotHost
                key={`${detail.packageGeneration}:${detail.authorizationRevision}:${widget.id}`}
                detail={detail}
                contribution={widget}
                slotType="dashboardWidget"
                slotId={widget.id}
                port={port!}
                theme={theme}
                navigate={navigate}
              />
            </article>
          ))
        })}
      </div>
    </Section>
  )
}
