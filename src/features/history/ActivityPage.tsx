/**
 * 全局活动页（doc/04 §4.5）：
 * 时间倒序、七类类别筛选、严重级别、时间范围与“包含已移除记录”筛选；
 * 每项展示图标、摘要、来源、本地时间（悬停完整 RFC 3339）与跳转目标；
 * 区分“当前没有事件”与“筛选无结果”（保留筛选并提供清除入口）。
 */
import { useState, type ReactElement } from 'react'
import {
  Bell,
  Bot,
  Braces,
  Globe,
  ListChecks,
  Puzzle,
  Settings as SettingsIcon,
} from 'lucide-react'

import type { ActivityCategory, ActivityItem, ActivitySeverity } from '@/api/client'
import { formatDateTime, isoTitle, t } from '@/i18n'

import {
  ACTIVITY_CATEGORIES,
  ACTIVITY_SEVERITIES,
  activityCategoryLabel,
  activitySeverityLabel,
  activitySeverityTone,
} from '@/shared/ui/labels'
import type { PagesPort } from '@/shared/ui/port'
import {
  ActionButton,
  InlineNotice,
  LoadingState,
  PageErrorState,
  RefreshNotice,
  StatusBadge,
} from '@/shared/ui/ui'
import {
  useActivityFeed,
  type ActivityFilters,
  type ActivityRange,
} from './useActivityFeed'

export interface ActivityPageProps {
  port: PagesPort
  navigate: (path: string) => void
  refreshToken: number
}

const RANGE_OPTIONS: readonly ActivityRange[] = ['all', 'hour', 'day', 'week', 'month']

function rangeLabel(range: ActivityRange): string {
  switch (range) {
    case 'hour':
      return t('activity.range.hour')
    case 'day':
      return t('activity.range.day')
    case 'week':
      return t('activity.range.week')
    case 'month':
      return t('activity.range.month')
    default:
      return t('activity.range.all')
  }
}

function categoryIcon(category: ActivityCategory): ReactElement {
  const props = { size: 16, strokeWidth: 1.75, 'aria-hidden': true } as const
  switch (category) {
    case 'task':
      return <ListChecks {...props} />
    case 'service':
      return <Globe {...props} />
    case 'plugin':
      return <Puzzle {...props} />
    case 'gateway':
      return <Bot {...props} />
    case 'notify':
      return <Bell {...props} />
    case 'protocol':
      return <Braces {...props} />
    case 'system':
      return <SettingsIcon {...props} />
    default:
      return <ListChecks {...props} />
  }
}

function sourceText(item: ActivityItem): string {
  const type = item.entityType.trim()
  const id = item.entityId.trim()
  if (type && id) return `${type} · ${id}`
  return type || id || item.kind || t('common.dash')
}

function ActivityRow({
  item,
  onOpen,
}: {
  item: ActivityItem
  onOpen: (path: string) => void
}) {
  return (
    <li className="pm-list__row pm-activity__row">
      <span className="pm-activity__icon" aria-hidden="true">
        {categoryIcon(item.category)}
      </span>
      <StatusBadge
        label={activitySeverityLabel(item.severity)}
        tone={activitySeverityTone(item.severity)}
      />
      <StatusBadge label={activityCategoryLabel(item.category)} tone="neutral" />
      <div className="pm-activity__body">
        <span className="pm-activity__message">{item.message}</span>
        <span className="pm-meta">{t('activity.source', { source: sourceText(item) })}</span>
      </div>
      <span className="pm-meta pm-tabular" title={isoTitle(item.createdAt)}>
        {formatDateTime(item.createdAt)}
      </span>
      {item.navigateTo ? (
        <button
          type="button"
          className="pm-link-button"
          onClick={() => {
            if (item.navigateTo) onOpen(item.navigateTo)
          }}
          aria-label={t('activity.openTarget', { message: item.message })}
        >
          {t('activity.openTargetShort')}
        </button>
      ) : null}
    </li>
  )
}

export function ActivityPage({ port, navigate, refreshToken }: ActivityPageProps) {
  const [category, setCategory] = useState<ActivityCategory | 'all'>('all')
  const [severity, setSeverity] = useState<ActivitySeverity | 'all'>('all')
  const [range, setRange] = useState<ActivityRange>('all')
  const [includeRemoved, setIncludeRemoved] = useState(false)

  const filters: ActivityFilters = { category, severity, range, includeRemoved }
  const feed = useActivityFeed(port, filters, refreshToken)
  const filtersActive =
    category !== 'all' || severity !== 'all' || range !== 'all' || includeRemoved

  const clearFilters = () => {
    setCategory('all')
    setSeverity('all')
    setRange('all')
    setIncludeRemoved(false)
  }

  return (
    <div className="pm-page pm-page--wide">
      <p className="pm-page__lead">{t('activity.lead')}</p>

      <form
        className="pm-filters"
        aria-label={t('activity.filtersLabel')}
        onSubmit={(event) => event.preventDefault()}
      >
        <div className="pm-field">
          <label className="pm-field__label" htmlFor="pm-activity-category">
            {t('activity.filter.category')}
          </label>
          <select
            id="pm-activity-category"
            className="pm-select"
            value={category}
            onChange={(event) => setCategory(event.target.value as ActivityCategory | 'all')}
          >
            <option value="all">{t('activity.all')}</option>
            {ACTIVITY_CATEGORIES.map((value) => (
              <option key={value} value={value}>
                {activityCategoryLabel(value)}
              </option>
            ))}
          </select>
        </div>
        <div className="pm-field">
          <label className="pm-field__label" htmlFor="pm-activity-severity">
            {t('activity.filter.severity')}
          </label>
          <select
            id="pm-activity-severity"
            className="pm-select"
            value={severity}
            onChange={(event) => setSeverity(event.target.value as ActivitySeverity | 'all')}
          >
            <option value="all">{t('activity.all')}</option>
            {ACTIVITY_SEVERITIES.map((value) => (
              <option key={value} value={value}>
                {activitySeverityLabel(value)}
              </option>
            ))}
          </select>
        </div>
        <div className="pm-field">
          <label className="pm-field__label" htmlFor="pm-activity-range">
            {t('activity.filter.range')}
          </label>
          <select
            id="pm-activity-range"
            className="pm-select"
            value={range}
            onChange={(event) => setRange(event.target.value as ActivityRange)}
          >
            {RANGE_OPTIONS.map((value) => (
              <option key={value} value={value}>
                {rangeLabel(value)}
              </option>
            ))}
          </select>
        </div>
        <label className="pm-check pm-filter__check">
          <input
            type="checkbox"
            className="pm-radio"
            checked={includeRemoved}
            onChange={(event) => setIncludeRemoved(event.target.checked)}
          />
          <span>{t('activity.filter.includeRemoved')}</span>
        </label>
        {filtersActive ? (
          <button type="button" className="pm-link-button" onClick={clearFilters}>
            {t('activity.resetFilters')}
          </button>
        ) : null}
      </form>

      <RefreshNotice message={feed.refreshError} />

      {feed.status === 'loading' ? <LoadingState label={t('activity.loading')} /> : null}

      {feed.status === 'error' ? (
        <PageErrorState
          title={t('activity.loadErrorTitle')}
          body={t('activity.loadErrorBody', { message: feed.error ?? t('common.dash') })}
          onRetry={feed.reload}
        />
      ) : null}

      {feed.status === 'ready' ? (
        feed.items.length === 0 ? (
          filtersActive ? (
            <div className="pm-page__state" data-state="empty">
              <h2 className="pm-page__title">{t('activity.noMatchTitle')}</h2>
              <p className="pm-page__text">{t('activity.noMatchBody')}</p>
              <div className="pm-page__actions">
                <ActionButton variant="primary" onClick={clearFilters}>
                  {t('activity.clearFilters')}
                </ActionButton>
              </div>
            </div>
          ) : (
            <div className="pm-page__state" data-state="empty">
              <h2 className="pm-page__title">{t('activity.emptyTitle')}</h2>
              <p className="pm-page__text">{t('activity.emptyBody')}</p>
            </div>
          )
        ) : (
          <>
            <p className="pm-page__stateText pm-tabular">
              {t('activity.count', { count: feed.items.length })}
            </p>
            <ul className="pm-list">
              {feed.items.map((item) => (
                <ActivityRow key={item.id} item={item} onOpen={navigate} />
              ))}
            </ul>
            {feed.nextCursor !== null ? (
              <div className="pm-page__actions">
                <ActionButton
                  onClick={() => void feed.loadMore()}
                  pending={feed.loadingMore}
                  pendingLabel={t('activity.loadingMore')}
                >
                  {t('activity.loadMore')}
                </ActionButton>
              </div>
            ) : null}
            {feed.loadMoreError ? (
              <InlineNotice tone="error">
                {t('activity.loadMoreError', { message: feed.loadMoreError })}
              </InlineNotice>
            ) : null}
          </>
        )
      ) : null}
    </div>
  )
}
