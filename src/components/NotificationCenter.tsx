import type { KeyboardEvent as ReactKeyboardEvent, ReactNode, RefObject } from 'react'
import { AlertTriangle, Info, RefreshCw, XCircle } from 'lucide-react'

import { formatShortDateTime, isoTitle, t } from '@/i18n'

import type { NotificationLevel, ShellNotificationItem } from './shell/contracts'
import { ROUTES } from './shell/router'
import type { NotificationsController } from './shell/useNotifications'

export interface NotificationCenterProps {
  notifications: NotificationsController
  navigate: (path: string) => void
  onClose: (restoreFocus: boolean) => void
  panelRef: RefObject<HTMLDivElement>
}

function levelIcon(level: NotificationLevel): ReactNode {
  const props = { size: 14, strokeWidth: 1.75, 'aria-hidden': true } as const
  if (level === 'error') return <XCircle {...props} />
  if (level === 'warning') return <AlertTriangle {...props} />
  return <Info {...props} />
}

/**
 * 通知中心弹层：未读摘要、最近通知、全部标为已读与空 / 未接入 / 错误状态。
 * 所有内容均来自端口快照，不展示示例通知。
 */
export function NotificationCenter({ notifications, navigate, onClose, panelRef }: NotificationCenterProps) {
  const { status, snapshot, unreadCount, error, actionError, marking } = notifications

  const handleKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key === 'Escape') {
      event.preventDefault()
      event.stopPropagation()
      onClose(true)
    }
  }

  const handleActivate = (item: ShellNotificationItem) => {
    if (!item.read) void notifications.markRead([item.id])
    if (item.targetPath) {
      onClose(false)
      navigate(item.targetPath)
    }
  }

  let body: ReactNode = null
  if (status === 'unavailable') {
    body = (
      <div className="pm-popover__empty">
        <p className="pm-popover__emptyTitle">{t('notifications.notConnectedTitle')}</p>
        <p className="pm-popover__hint">{t('notifications.notConnectedBody')}</p>
      </div>
    )
  } else if (status === 'loading' && !snapshot) {
    body = (
      <p className="pm-popover__loading" role="status">
        {t('notifications.loading')}
      </p>
    )
  } else if (status === 'error' && !snapshot) {
    body = (
      <div className="pm-popover__state" role="alert">
        <p>{t('notifications.loadError', { message: error ?? '' })}</p>
        <button
          type="button"
          className="pm-button pm-button--secondary pm-button--sm"
          onClick={notifications.refresh}
        >
          {t('common.retry')}
        </button>
      </div>
    )
  } else if (snapshot) {
    body = (
      <>
        <p className="pm-notifications__summary">
          {unreadCount > 0
            ? t('notifications.unreadCount', { count: unreadCount })
            : t('notifications.allRead')}
        </p>
        {actionError ? (
          <p className="pm-notifications__error" role="alert">
            {t('notifications.markError', { message: actionError })}
          </p>
        ) : null}
        {snapshot.items.length === 0 ? (
          <div className="pm-popover__empty">
            <p className="pm-popover__emptyTitle">{t('notifications.empty')}</p>
            <p className="pm-popover__hint">{t('notifications.emptyHint')}</p>
          </div>
        ) : (
          <ul className="pm-notifications__list">
            {snapshot.items.map((item) => (
              <li key={item.id}>
                <button
                  type="button"
                  className="pm-notification"
                  data-unread={item.read ? 'false' : 'true'}
                  data-level={item.level}
                  onClick={() => handleActivate(item)}
                >
                  <span className="pm-notification__glyph" data-level={item.level} aria-hidden="true">
                    {levelIcon(item.level)}
                  </span>
                  <span className="pm-notification__body">
                    <span className="pm-notification__titleRow">
                      <span className="pm-notification__title">{item.title}</span>
                      {!item.read ? (
                        <span className="pm-badge" data-tone="info">
                          {t('notifications.unread')}
                        </span>
                      ) : null}
                    </span>
                    {item.body ? <span className="pm-notification__text">{item.body}</span> : null}
                    <span className="pm-notification__meta">
                      <span className="pm-badge" data-tone={item.level}>
                        {t(`notifications.level.${item.level}`)}
                      </span>
                      <time
                        className="pm-notification__time pm-tabular"
                        dateTime={item.createdAt}
                        title={isoTitle(item.createdAt)}
                      >
                        {formatShortDateTime(item.createdAt)}
                      </time>
                    </span>
                  </span>
                </button>
              </li>
            ))}
          </ul>
        )}
      </>
    )
  }

  return (
    <div
      ref={panelRef}
      className="pm-popover pm-notifications"
      role="dialog"
      aria-label={t('notifications.title')}
      tabIndex={-1}
      onKeyDown={handleKeyDown}
    >
      <header className="pm-notifications__header">
        <h2 className="pm-popover__title">{t('notifications.title')}</h2>
        {status !== 'unavailable' ? (
          <div className="pm-notifications__actions">
            <button
              type="button"
              className="pm-icon-button"
              aria-label={t('notifications.refresh')}
              title={t('notifications.refresh')}
              onClick={notifications.refresh}
            >
              <RefreshCw size={16} strokeWidth={1.75} aria-hidden="true" />
            </button>
            {status === 'ready' && snapshot ? (
              <button
                type="button"
                className="pm-button pm-button--secondary pm-button--sm"
                disabled={!notifications.canMarkAll || marking || unreadCount === 0}
                onClick={() => {
                  void notifications.markAllRead()
                }}
              >
                {marking ? t('notifications.marking') : t('notifications.markAllRead')}
              </button>
            ) : null}
          </div>
        ) : null}
      </header>

      <div className="pm-notifications__content">{body}</div>

      {status !== 'unavailable' ? (
        <footer className="pm-notifications__footer">
          <button
            type="button"
            className="pm-link-button"
            onClick={() => {
              onClose(false)
              navigate(ROUTES.activity)
            }}
          >
            {t('notifications.viewActivity')}
          </button>
        </footer>
      ) : null}
    </div>
  )
}
