/**
 * 设置页 · 通知与多渠道路由（doc/04 §4.7、doc/01 §6.6.1）。
 *
 * 统一加载渠道、路由、免打扰与投递记录；每个面板的写操作走真实 `PagesPort` IPC，
 * 成功后重新读取对应列表。渠道列表的“最近投递”徽标来自同一份投递记录结果。
 */
import { useCallback, useEffect, useRef, useState } from 'react'

import type {
  NotificationChannelView,
  NotificationDeliveryRecord,
  NotificationRoute,
  QuietHours,
} from '@/api/client'
import { describeFailure } from '@/components/pages/errors'
import type { PagesPort } from '@/components/pages/port'

import { NotificationChannelsPanel } from './NotificationChannelsPanel'
import { NotificationDeliveriesPanel, type DeliveriesError } from './NotificationDeliveriesPanel'
import {
  DELIVERY_MAX_LIMIT,
  DELIVERY_PAGE_SIZE,
  buildDeliveryQuery,
  emptyDeliveryFilter,
  mergeRecentDeliveries,
  type DeliveryFilterState,
  type ReloadOutcome,
} from './notificationModel'
import { NotificationQuietHoursPanel } from './NotificationQuietHoursPanel'
import { NotificationRoutesPanel } from './NotificationRoutesPanel'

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

export interface NotificationSettingsProps {
  port: PagesPort
}

type DeliveryLoadMode = 'initial' | 'refresh' | 'more'

export function NotificationSettings({ port }: NotificationSettingsProps) {
  const loadChannels = useCallback(() => port.listNotificationChannels(), [port])
  const loadRoutes = useCallback(() => port.listNotificationRoutes(), [port])
  const loadQuietHours = useCallback(() => port.getQuietHours(), [port])

  const channels = useResource<NotificationChannelView[]>(loadChannels, [])
  const routes = useResource<NotificationRoute[]>(loadRoutes, [])
  const quietHours = useResource<QuietHours | null>(loadQuietHours, null)

  const [deliveries, setDeliveries] = useState<NotificationDeliveryRecord[]>([])
  const [deliveriesLoading, setDeliveriesLoading] = useState(true)
  const [deliveriesError, setDeliveriesError] = useState<DeliveriesError | null>(null)
  const [deliveryFilter, setDeliveryFilter] = useState<DeliveryFilterState>(emptyDeliveryFilter)
  const [deliveryLimit, setDeliveryLimit] = useState(DELIVERY_PAGE_SIZE)
  const [recentByChannel, setRecentByChannel] = useState<
    Record<string, NotificationDeliveryRecord>
  >({})
  const deliveryFilterRef = useRef<DeliveryFilterState>(emptyDeliveryFilter())
  const deliveryLimitRef = useRef(DELIVERY_PAGE_SIZE)
  const deliveryRequestRef = useRef(0)

  const loadDeliveries = useCallback(
    async (
      filter: DeliveryFilterState,
      limit: number,
      mode: DeliveryLoadMode,
    ): Promise<ReloadOutcome<NotificationDeliveryRecord[]>> => {
      const request = ++deliveryRequestRef.current
      setDeliveriesLoading(true)
      setDeliveriesError(null)
      try {
        const items = await port.getNotificationDeliveries(buildDeliveryQuery(filter, limit))
        if (request !== deliveryRequestRef.current) return { ok: true }
        setDeliveries(items)
        setDeliveryLimit(limit)
        deliveryLimitRef.current = limit
        setRecentByChannel((previous) => mergeRecentDeliveries(previous, items))
        setDeliveriesLoading(false)
        return { ok: true, data: items }
      } catch (cause) {
        const message = describeFailure(cause).message
        if (request === deliveryRequestRef.current) {
          setDeliveriesLoading(false)
          setDeliveriesError({ kind: mode === 'more' ? 'more' : 'load', message })
        }
        return { ok: false, message }
      }
    },
    [port],
  )

  useEffect(() => {
    void loadDeliveries(emptyDeliveryFilter(), DELIVERY_PAGE_SIZE, 'initial')
    return () => {
      deliveryRequestRef.current += 1
    }
  }, [loadDeliveries])

  const changeDeliveryFilter = (patch: Partial<DeliveryFilterState>) => {
    const next = { ...deliveryFilterRef.current, ...patch }
    deliveryFilterRef.current = next
    deliveryLimitRef.current = DELIVERY_PAGE_SIZE
    setDeliveryFilter(next)
    setDeliveryLimit(DELIVERY_PAGE_SIZE)
    void loadDeliveries(next, DELIVERY_PAGE_SIZE, 'initial')
  }

  const refreshDeliveries = () => {
    void loadDeliveries(deliveryFilterRef.current, deliveryLimitRef.current, 'refresh')
  }

  const loadMoreDeliveries = () => {
    if (deliveriesLoading) return
    const nextLimit = Math.min(
      deliveryLimitRef.current + DELIVERY_PAGE_SIZE,
      DELIVERY_MAX_LIMIT,
    )
    if (nextLimit <= deliveryLimitRef.current) return
    void loadDeliveries(deliveryFilterRef.current, nextLimit, 'more')
  }

  const hasMore = deliveries.length === deliveryLimit && deliveryLimit < DELIVERY_MAX_LIMIT

  return (
    <div className="pm-notify">
      <NotificationChannelsPanel
        port={port}
        channels={channels.data}
        loading={channels.loading}
        loaded={channels.loaded}
        error={channels.error}
        onReload={channels.reload}
        onReloadRoutes={routes.reload}
        recentByChannel={recentByChannel}
        onRefreshDeliveries={refreshDeliveries}
      />
      <NotificationRoutesPanel
        port={port}
        channels={channels.data}
        routes={routes.data}
        loading={routes.loading}
        loaded={routes.loaded}
        error={routes.error}
        onReload={routes.reload}
      />
      <NotificationQuietHoursPanel
        port={port}
        quietHours={quietHours.data}
        loading={quietHours.loading}
        loaded={quietHours.loaded}
        error={quietHours.error}
        onReload={quietHours.reload}
      />
      <NotificationDeliveriesPanel
        channels={channels.data}
        filter={deliveryFilter}
        records={deliveries}
        loading={deliveriesLoading}
        error={deliveriesError}
        hasMore={hasMore}
        onFilterChange={changeDeliveryFilter}
        onRefresh={refreshDeliveries}
        onLoadMore={loadMoreDeliveries}
      />
    </div>
  )
}
