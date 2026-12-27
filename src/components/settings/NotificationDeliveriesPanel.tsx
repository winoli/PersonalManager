/**
 * 设置页 · 通知投递记录面板（doc/01 §6.6.1、doc/04 §4.7）。
 *
 * 后端仅支持按渠道/状态筛选与 `limit`（最大 200）；分页以增大 limit 的
 * “加载更多”实现，所有数据来自真实 `getNotificationDeliveries`，失败时保留
 * 已加载记录并原样展示错误，不伪造空成功。
 */
import type {
  NotificationChannelView,
  NotificationDeliveryRecord,
} from '@/api/client'
import {
  ActionButton,
  InlineNotice,
  LoadingState,
  StatusBadge,
} from '@/components/pages/ui'
import { formatDateTime, isoTitle, t } from '@/i18n'

import {
  DELIVERY_STATUSES,
  deliveryStatusLabel,
  deliveryStatusTone,
  notificationLevelLabel,
  type DeliveryFilterState,
} from './notificationModel'

export interface DeliveriesError {
  kind: 'load' | 'more'
  message: string
}

export interface NotificationDeliveriesPanelProps {
  channels: readonly NotificationChannelView[]
  filter: DeliveryFilterState
  records: readonly NotificationDeliveryRecord[]
  loading: boolean
  error: DeliveriesError | null
  hasMore: boolean
  onFilterChange: (patch: Partial<DeliveryFilterState>) => void
  onRefresh: () => void
  onLoadMore: () => void
}

function channelName(
  channelId: string,
  channels: readonly NotificationChannelView[],
): string {
  return channels.find((channel) => channel.id === channelId)?.name ?? channelId
}

export function NotificationDeliveriesPanel({
  channels,
  filter,
  records,
  loading,
  error,
  hasMore,
  onFilterChange,
  onRefresh,
  onLoadMore,
}: NotificationDeliveriesPanelProps) {
  const filtered = filter.channelId !== '' || filter.status !== ''
  const refreshing = loading && records.length > 0
  const selectedChannelMissing =
    filter.channelId !== '' && !channels.some((channel) => channel.id === filter.channelId)

  return (
    <section className="pm-notify-panel" aria-labelledby="pm-notify-deliveries-title">
      <div className="pm-section__head pm-notify-panel__head">
        <div className="pm-notify-panel__heading">
          <h3 id="pm-notify-deliveries-title" className="pm-page__sectionTitle">
            {t('notify.deliveries.title')}
          </h3>
          <p className="pm-page__text">{t('notify.deliveries.lead')}</p>
        </div>
        <ActionButton
          onClick={onRefresh}
          pending={refreshing}
          pendingLabel={t('notify.deliveries.refreshing')}
          disabled={loading}
        >
          {t('notify.deliveries.refresh')}
        </ActionButton>
      </div>

      <div className="pm-notify-filters">
        <div className="pm-field">
          <label className="pm-field__label" htmlFor="pm-notify-delivery-channel">
            {t('notify.deliveries.channelFilter')}
          </label>
          <select
            id="pm-notify-delivery-channel"
            className="pm-select"
            value={filter.channelId}
            onChange={(event) => onFilterChange({ channelId: event.target.value })}
          >
            <option value="">{t('notify.deliveries.allChannels')}</option>
            {selectedChannelMissing ? (
              <option value={filter.channelId}>{filter.channelId}</option>
            ) : null}
            {channels.map((channel) => (
              <option key={channel.id} value={channel.id}>
                {channel.name}
              </option>
            ))}
          </select>
        </div>
        <div className="pm-field">
          <label className="pm-field__label" htmlFor="pm-notify-delivery-status">
            {t('notify.deliveries.statusFilter')}
          </label>
          <select
            id="pm-notify-delivery-status"
            className="pm-select"
            value={filter.status}
            onChange={(event) =>
              onFilterChange({
                status: event.target.value as DeliveryFilterState['status'],
              })
            }
          >
            <option value="">{t('notify.deliveries.allStatuses')}</option>
            {DELIVERY_STATUSES.map((status) => (
              <option key={status} value={status}>
                {deliveryStatusLabel(status)}
              </option>
            ))}
          </select>
        </div>
      </div>

      {error?.kind === 'load' ? (
        <div className="pm-stack pm-stack--tight">
          <InlineNotice tone="error">
            {t('notify.deliveries.loadError', { message: error.message })}
          </InlineNotice>
          <div className="pm-page__actions">
            <ActionButton size="sm" onClick={onRefresh} disabled={loading}>
              {t('notify.deliveries.retry')}
            </ActionButton>
          </div>
        </div>
      ) : null}
      {error?.kind === 'more' ? (
        <InlineNotice tone="error">
          {t('notify.deliveries.loadMoreError', { message: error.message })}
        </InlineNotice>
      ) : null}

      {loading && records.length === 0 ? (
        <LoadingState label={t('notify.deliveries.loading')} />
      ) : null}

      <p className="pm-meta" aria-live="polite">
        {t('notify.deliveries.count', { count: records.length })}
      </p>

      {!loading && !error && records.length === 0 ? (
        <p className="pm-page__stateText">
          {filtered ? t('notify.deliveries.emptyFiltered') : t('notify.deliveries.empty')}
        </p>
      ) : null}

      {records.length > 0 ? (
        <div className="pm-notify-list">
          {records.map((record) => (
            <article
              key={record.id}
              className="pm-card pm-card--nested pm-notify-item pm-notify-delivery"
              aria-label={t('notify.deliveries.rowLabel', { id: record.id })}
            >
              <div className="pm-row pm-row--wrap">
                <StatusBadge
                  label={deliveryStatusLabel(record.status)}
                  tone={deliveryStatusTone(record.status)}
                />
                <h4 className="pm-card__title">{record.title}</h4>
              </div>
              <div className="pm-row pm-row--wrap">
                <span className="pm-meta pm-tabular" title={isoTitle(record.startedAt)}>
                  {formatDateTime(record.startedAt)}
                </span>
                <span className="pm-meta">
                  {t('notify.deliveries.channelLabel', {
                    channel: channelName(record.channelId, channels),
                  })}
                </span>
                <span className="pm-meta">
                  {t('notify.deliveries.levelLabel', {
                    level: notificationLevelLabel(record.level),
                  })}
                </span>
                <span className="pm-meta pm-tabular">
                  {t('notify.deliveries.attemptsLabel', { attempts: record.attempts })}
                </span>
                {record.httpStatus !== null ? (
                  <span className="pm-meta pm-tabular">
                    {t('notify.deliveries.httpLabel', { status: record.httpStatus })}
                  </span>
                ) : null}
                {record.durationMs !== null ? (
                  <span className="pm-meta pm-tabular">
                    {t('notify.deliveries.durationLabel', { duration: record.durationMs })}
                  </span>
                ) : null}
                <span className="pm-meta">
                  {t('notify.deliveries.sourceLabel', { source: record.sourceKey })}
                </span>
              </div>
              {record.status !== 'delivered' ? (
                <p className="pm-notify-delivery__error">
                  {t('notify.deliveries.errorLabel', {
                    error:
                      record.errorSummary && record.errorSummary.trim().length > 0
                        ? record.errorSummary
                        : t('notify.deliveries.noError'),
                  })}
                </p>
              ) : null}
            </article>
          ))}
        </div>
      ) : null}

      {hasMore ? (
        <div className="pm-page__actions">
          <ActionButton
            size="sm"
            onClick={onLoadMore}
            pending={loading}
            pendingLabel={t('notify.deliveries.loadingMore')}
            disabled={loading}
          >
            {t('notify.deliveries.loadMore')}
          </ActionButton>
        </div>
      ) : null}
    </section>
  )
}
