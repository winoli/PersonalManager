/**
 * 历史分区的统一外壳：首次加载、首读失败重试、空态、刷新入口、刷新失败提示与分页控制。
 * 列表内容由调用方渲染；刷新失败时保留上次成功读取的内容。
 */
import type { ReactNode } from 'react'

import { t } from '@/i18n'

import { HistoryPager } from './HistoryPager'
import { ActionButton, InlineNotice, LoadingState, Section } from './ui'

export interface HistorySectionProps {
  title: string
  status: 'loading' | 'ready' | 'error'
  count: number
  error: string | null
  refreshError: string | null
  nextCursor: number | null
  loadingMore: boolean
  loadMoreError: string | null
  onReload: () => void
  onLoadMore: () => void
  /** 列表为空时的默认文案；提供 `empty` 时改用 `empty`。 */
  emptyText: string
  empty?: ReactNode
  children: ReactNode
}

export function HistorySection({
  title,
  status,
  count,
  error,
  refreshError,
  nextCursor,
  loadingMore,
  loadMoreError,
  onReload,
  onLoadMore,
  emptyText,
  empty,
  children,
}: HistorySectionProps) {
  return (
    <Section
      title={title}
      actions={
        status === 'ready' ? (
          <span className="pm-row pm-row--tight">
            <span className="pm-meta pm-tabular">{t('history.count', { count })}</span>
            <ActionButton size="sm" onClick={onReload}>
              {t('history.refresh')}
            </ActionButton>
          </span>
        ) : null
      }
    >
      {refreshError ? (
        <InlineNotice tone="warning">
          {t('history.refreshError', { message: refreshError })}
        </InlineNotice>
      ) : null}
      {status === 'loading' ? (
        <LoadingState label={t('history.loading')} />
      ) : status === 'error' ? (
        <div className="pm-stack pm-stack--tight">
          <InlineNotice tone="error">
            {t('history.loadError', { message: error ?? t('common.dash') })}
          </InlineNotice>
          <div className="pm-page__actions">
            <ActionButton onClick={onReload}>{t('common.retry')}</ActionButton>
          </div>
        </div>
      ) : count === 0 ? (
        empty ?? (
          <div className="pm-page__state" data-state="empty">
            <p className="pm-page__text">{emptyText}</p>
          </div>
        )
      ) : (
        <>
          {children}
          <HistoryPager
            hasMore={nextCursor !== null}
            loadingMore={loadingMore}
            error={loadMoreError}
            onLoadMore={onLoadMore}
          />
        </>
      )}
    </Section>
  )
}
