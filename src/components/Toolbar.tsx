import { useCallback, useEffect, useRef, useState, type RefObject } from 'react'
import { Bell, Palette, Search } from 'lucide-react'

import { t } from '@/i18n'

import { AppearanceControls } from './AppearanceControls'
import { NotificationCenter } from './NotificationCenter'
import type { BreadcrumbModel } from './shell/breadcrumb'
import { useDismiss } from './shell/useDismiss'
import type { AppearanceController } from './shell/useAppearance'
import type { NotificationsController } from './shell/useNotifications'

export interface ToolbarProps {
  breadcrumb: BreadcrumbModel
  navigate: (path: string) => void
  appearance: AppearanceController
  notifications: NotificationsController
  searchOpen: boolean
  onOpenSearch: () => void
  searchTriggerRef: RefObject<HTMLButtonElement>
}

/**
 * 顶部工具栏：面包屑（当前页 h1）、全局搜索入口、通知中心未读入口与外观快捷切换。
 * 弹层锚定各自按钮；Escape 关闭并把焦点归还触发按钮，点击外部仅关闭。
 */
export function Toolbar({
  breadcrumb,
  navigate,
  appearance,
  notifications,
  searchOpen,
  onOpenSearch,
  searchTriggerRef,
}: ToolbarProps) {
  const [notificationsOpen, setNotificationsOpen] = useState(false)
  const [appearanceOpen, setAppearanceOpen] = useState(false)

  const notificationsAnchorRef = useRef<HTMLDivElement>(null)
  const notificationsTriggerRef = useRef<HTMLButtonElement>(null)
  const notificationsPanelRef = useRef<HTMLDivElement>(null)
  const appearanceAnchorRef = useRef<HTMLDivElement>(null)
  const appearanceTriggerRef = useRef<HTMLButtonElement>(null)
  const appearancePanelRef = useRef<HTMLDivElement>(null)

  const closeNotifications = useCallback((restoreFocus: boolean) => {
    setNotificationsOpen(false)
    if (restoreFocus) notificationsTriggerRef.current?.focus()
  }, [])

  const closeAppearance = useCallback((restoreFocus: boolean) => {
    setAppearanceOpen(false)
    if (restoreFocus) appearanceTriggerRef.current?.focus()
  }, [])

  useDismiss(notificationsAnchorRef, notificationsOpen, () => closeNotifications(false))
  useDismiss(appearanceAnchorRef, appearanceOpen, () => closeAppearance(false))

  useEffect(() => {
    if (notificationsOpen) notificationsPanelRef.current?.focus()
  }, [notificationsOpen])

  useEffect(() => {
    if (appearanceOpen) appearancePanelRef.current?.focus()
  }, [appearanceOpen])

  const unreadCount = notifications.unreadCount
  const notificationsLabel =
    notifications.status === 'ready'
      ? unreadCount > 0
        ? t('toolbar.notificationsUnread', { count: unreadCount })
        : t('toolbar.notificationsRead')
      : t('toolbar.notifications')

  const themeName = (() => {
    const { resolved, state } = appearance
    const fromCatalog = state.themes.find((theme) => theme.id === resolved.themeId)
    if (fromCatalog) return fromCatalog.name
    if (resolved.themeId === 'notion-linear') return t('appearance.theme.notion.name')
    if (resolved.themeId === 'cyberpunk-2077') return t('appearance.theme.cyber.name')
    return resolved.themeId
  })()
  const appearanceLabel = t('toolbar.appearanceAria', { theme: themeName })

  return (
    <header className="pm-toolbar" aria-label={t('toolbar.label')}>
      <nav className="pm-breadcrumb" aria-label={t('toolbar.breadcrumbLabel')}>
        <ol className="pm-breadcrumb__list">
          {breadcrumb.parents.map((parent, index) => (
            <li key={`${parent.label}-${index}`} className="pm-breadcrumb__item">
              {parent.path ? (
                <button
                  type="button"
                  className="pm-breadcrumb__link"
                  onClick={() => navigate(parent.path as string)}
                >
                  {parent.label}
                </button>
              ) : (
                <span className="pm-breadcrumb__parent">{parent.label}</span>
              )}
            </li>
          ))}
          <li className="pm-breadcrumb__item pm-breadcrumb__item--current">
            <h1 className="pm-breadcrumb__current">{breadcrumb.current}</h1>
          </li>
        </ol>
      </nav>

      <div className="pm-toolbar__actions">
        <button
          ref={searchTriggerRef}
          type="button"
          className="pm-toolbar__search"
          aria-label={t('toolbar.searchButtonAria')}
          title={t('toolbar.searchButtonAria')}
          aria-haspopup="dialog"
          aria-expanded={searchOpen}
          onClick={onOpenSearch}
        >
          <Search size={16} strokeWidth={1.75} aria-hidden="true" />
          <span className="pm-toolbar__searchLabel">{t('toolbar.searchButton')}</span>
          <span className="pm-toolbar__searchHint">{t('toolbar.searchHint')}</span>
          <kbd className="pm-kbd">{t('toolbar.kbdSearch')}</kbd>
        </button>

        <div className="pm-toolbar__anchor" ref={notificationsAnchorRef}>
          <button
            ref={notificationsTriggerRef}
            type="button"
            className="pm-toolbar__button pm-toolbar__iconButton"
            aria-label={notificationsLabel}
            title={notificationsLabel}
            aria-haspopup="dialog"
            aria-expanded={notificationsOpen}
            onClick={() => setNotificationsOpen((open) => !open)}
          >
            <Bell size={16} strokeWidth={1.75} aria-hidden="true" />
            {unreadCount > 0 ? (
              <span
                className="pm-badge pm-toolbar__unread"
                data-tone="error"
                data-unread-badge
                aria-hidden="true"
              >
                {unreadCount > 99 ? '99+' : unreadCount}
              </span>
            ) : null}
          </button>
          {notificationsOpen ? (
            <NotificationCenter
              notifications={notifications}
              navigate={navigate}
              panelRef={notificationsPanelRef}
              onClose={closeNotifications}
            />
          ) : null}
        </div>

        <div className="pm-toolbar__anchor" ref={appearanceAnchorRef}>
          <button
            ref={appearanceTriggerRef}
            type="button"
            className="pm-toolbar__button pm-toolbar__button--appearance"
            aria-label={appearanceLabel}
            title={appearanceLabel}
            aria-haspopup="dialog"
            aria-expanded={appearanceOpen}
            onClick={() => setAppearanceOpen((open) => !open)}
          >
            <Palette size={16} strokeWidth={1.75} aria-hidden="true" />
            <span className="pm-toolbar__appearanceName">{themeName}</span>
          </button>
          {appearanceOpen ? (
            <div
              ref={appearancePanelRef}
              className="pm-popover pm-popover--appearance"
              role="dialog"
              aria-label={t('appearance.popoverLabel')}
              tabIndex={-1}
              onKeyDown={(event) => {
                if (event.key === 'Escape') {
                  event.preventDefault()
                  event.stopPropagation()
                  closeAppearance(true)
                }
              }}
            >
              <AppearanceControls appearance={appearance} variant="popover" />
            </div>
          ) : null}
        </div>
      </div>
    </header>
  )
}
