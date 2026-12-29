/**
 * 历史列表的游标分页控制区：加载更多按钮与失败提示。
 * 失败时保留现有列表与游标，可再次点击重试。
 */
import { t } from '@/i18n'

import { ActionButton, InlineNotice } from './ui'

export interface HistoryPagerProps {
  hasMore: boolean
  loadingMore: boolean
  /** 原始失败信息；非空时展示“加载更多失败：{message}”。 */
  error: string | null
  onLoadMore: () => void
}

export function HistoryPager({ hasMore, loadingMore, error, onLoadMore }: HistoryPagerProps) {
  if (!hasMore && !error) return null
  return (
    <div className="pm-stack pm-stack--tight">
      {error ? (
        <InlineNotice tone="error">{t('history.loadMoreError', { message: error })}</InlineNotice>
      ) : null}
      {hasMore ? (
        <div className="pm-page__actions">
          <ActionButton
            size="sm"
            onClick={onLoadMore}
            pending={loadingMore}
            pendingLabel={t('history.loadingMore')}
          >
            {t('history.loadMore')}
          </ActionButton>
        </div>
      ) : null}
    </div>
  )
}
