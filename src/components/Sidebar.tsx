import {
  useEffect,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
  type ReactNode,
} from 'react'
import { createPortal } from 'react-dom'
import {
  Activity as ActivityIcon,
  Ban,
  Bot,
  ChevronDown,
  Clock,
  Ellipsis,
  Globe,
  Home,
  Plus,
  Puzzle,
  RefreshCw,
  RotateCw,
  Search as SearchIcon,
  Settings as SettingsIcon,
  Wrench,
  X,
} from 'lucide-react'

import { t, type MessageKey } from '@/i18n'

import type {
  GatewayNavStatus,
  NavigationItem,
  PluginSidebarEntry,
  ShellPort,
  SummaryKind,
} from './shell/contracts'
import { errorMessage } from './shell/format'
import { StatusGlyph } from './shell/icons'
import {
  pluginManagePath,
  pluginViewPath,
  ROUTES,
  servicePath,
  taskPath,
  type AppRoute,
} from './shell/router'
import { useDismiss } from './shell/useDismiss'
import type { ShellNavigationController } from './shell/useShellNavigation'

type GroupKey = 'tasks' | 'services' | 'plugins'
type RegistrationGroupKey = 'tasks' | 'services'

interface RegistrationGroupConfig {
  key: RegistrationGroupKey
  kind: 'task' | 'service'
  labelKey: MessageKey
  emptyKey: MessageKey
  kindQuery: 'task' | 'service'
  icon: ReactNode
}

const REGISTRATION_GROUPS: readonly RegistrationGroupConfig[] = [
  {
    key: 'tasks',
    kind: 'task',
    labelKey: 'nav.group.tasks',
    emptyKey: 'nav.emptyTasks',
    kindQuery: 'task',
    icon: <Clock size={18} strokeWidth={1.75} aria-hidden="true" />,
  },
  {
    key: 'services',
    kind: 'service',
    labelKey: 'nav.group.services',
    emptyKey: 'nav.emptyServices',
    kindQuery: 'service',
    icon: <Globe size={18} strokeWidth={1.75} aria-hidden="true" />,
  },
]

/** 分组条目超过该数量时才显示局部搜索，避免少量条目时的噪音。 */
const GROUP_SEARCH_THRESHOLD = 6

const ARROW_NAV_SELECTOR =
  '[data-nav-item="task"]:not(:disabled), [data-nav-item="service"]:not(:disabled), [data-nav-item="plugin"]:not(:disabled)'

interface PluginMenuState {
  registrationId: string
  title: string
  x: number
  y: number
  trigger: HTMLButtonElement | null
}

interface RegistrationSummary {
  id: string
  name: string
  pageCount: number
}

export interface SidebarProps {
  port: ShellPort | null
  nav: ShellNavigationController
  route: AppRoute
  collapsed: boolean
  onSetCollapsed: (collapsed: boolean) => void
  navigate: (path: string) => void
}

function itemStatusLabel(kind: SummaryKind): string {
  return t(`status.${kind}`)
}

function gatewayStatusLabel(status: GatewayNavStatus): string {
  switch (status) {
    case 'ready':
      return t('status.gateway.ready')
    case 'idle':
      return t('status.gateway.idle')
    case 'error':
      return t('status.gateway.error')
    default:
      return t('status.gateway.idle')
  }
}

function buildItemLabel(item: NavigationItem): string {
  const base = t('nav.itemAria', { name: item.name, status: itemStatusLabel(item.summaryKind) })
  const counts: string[] = []
  if (item.activeCount > 0) counts.push(t('nav.badgeActive', { count: item.activeCount }))
  if (item.queuedCount > 0) counts.push(t('nav.badgeQueued', { count: item.queuedCount }))
  if (item.attentionCount > 0) counts.push(t('nav.badgeAttention', { count: item.attentionCount }))
  if (counts.length === 0) return base
  return t('nav.itemAriaCounts', { base, counts: counts.join('，') })
}

function registrationPath(item: NavigationItem): string {
  return item.kind === 'service' ? servicePath(item.id) : taskPath(item.id)
}

export function Sidebar({ port, nav, route, collapsed, onSetCollapsed, navigate }: SidebarProps) {
  const snapshot = nav.snapshot
  const [closedGroups, setClosedGroups] = useState<Record<GroupKey, boolean>>({
    tasks: false,
    services: false,
    plugins: false,
  })
  const [queries, setQueries] = useState<Record<RegistrationGroupKey, string>>({ tasks: '', services: '' })
  const [notice, setNotice] = useState<string | null>(null)

  // 扩展插件的“管理全部插件”弹层
  const [pluginsPopoverOpen, setPluginsPopoverOpen] = useState(false)
  const pluginsAnchorRef = useRef<HTMLDivElement | null>(null)
  const pluginsDialogRef = useRef<HTMLDivElement | null>(null)
  const manageButtonRef = useRef<HTMLButtonElement | null>(null)

  // 插件条目右键/键盘菜单
  const [pluginMenu, setPluginMenu] = useState<PluginMenuState | null>(null)
  const [menuError, setMenuError] = useState<string | null>(null)
  const [menuPending, setMenuPending] = useState(false)
  const menuRef = useRef<HTMLDivElement | null>(null)

  const navRef = useRef<HTMLElement | null>(null)
  const aliveRef = useRef(true)
  useEffect(() => {
    aliveRef.current = true
    return () => {
      aliveRef.current = false
    }
  }, [])

  useEffect(() => {
    if (pluginMenu) menuRef.current?.focus()
  }, [pluginMenu])

  useEffect(() => {
    if (pluginsPopoverOpen) pluginsDialogRef.current?.focus()
  }, [pluginsPopoverOpen])

  useDismiss(pluginsAnchorRef, pluginsPopoverOpen, () => setPluginsPopoverOpen(false))
  useDismiss(menuRef, pluginMenu !== null, () => {
    setPluginMenu(null)
    setMenuError(null)
    setMenuPending(false)
  })

  const toggleGroup = (key: GroupKey) => {
    setClosedGroups((previous) => ({ ...previous, [key]: !previous[key] }))
  }

  const expandRailGroup = (key: GroupKey) => {
    setClosedGroups((previous) => ({ ...previous, [key]: false }))
    onSetCollapsed(false)
  }

  const setQuery = (key: RegistrationGroupKey, value: string) => {
    setQueries((previous) => ({ ...previous, [key]: value }))
  }

  const closePluginsPopover = (restoreFocus: boolean) => {
    setPluginsPopoverOpen(false)
    if (restoreFocus) manageButtonRef.current?.focus()
  }

  const closePluginMenu = (restoreFocus: boolean) => {
    const trigger = pluginMenu?.trigger ?? null
    setPluginMenu(null)
    setMenuError(null)
    setMenuPending(false)
    if (restoreFocus) trigger?.focus()
  }

  const openPluginMenu = (
    entry: PluginSidebarEntry,
    trigger: HTMLButtonElement,
    x: number,
    y: number,
  ) => {
    setMenuError(null)
    setMenuPending(false)
    setPluginMenu({
      registrationId: entry.registrationId,
      title: entry.title,
      x,
      y,
      trigger,
    })
  }

  const handleMenuKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key === 'Escape') {
      event.preventDefault()
      event.stopPropagation()
      closePluginMenu(true)
    }
  }

  const handleReloadPlugin = async () => {
    if (!pluginMenu || !port?.reloadPlugin || menuPending) return
    const registrationId = pluginMenu.registrationId
    setMenuError(null)
    setMenuPending(true)
    try {
      await port.reloadPlugin(registrationId)
      if (!aliveRef.current) return
      setMenuPending(false)
      setPluginMenu(null)
      setNotice(t('nav.pluginReloadDone'))
      nav.reload()
    } catch (cause) {
      if (!aliveRef.current) return
      setMenuPending(false)
      setMenuError(t('nav.pluginReloadFailed', { message: errorMessage(cause) }))
    }
  }

  const handleNavKeyDown = (event: ReactKeyboardEvent<HTMLElement>) => {
    const target = event.target as HTMLElement | null
    if (!target || typeof target.matches !== 'function' || !target.matches('[data-nav-item]')) return
    const nodes = Array.from(navRef.current?.querySelectorAll<HTMLElement>(ARROW_NAV_SELECTOR) ?? [])
    const index = nodes.indexOf(target)
    if (index < 0) return
    switch (event.key) {
      case 'ArrowDown':
        event.preventDefault()
        nodes[(index + 1) % nodes.length]?.focus()
        break
      case 'ArrowUp':
        event.preventDefault()
        nodes[(index - 1 + nodes.length) % nodes.length]?.focus()
        break
      case 'Home':
        event.preventDefault()
        nodes[0]?.focus()
        break
      case 'End':
        event.preventDefault()
        nodes[nodes.length - 1]?.focus()
        break
      case 'Enter':
        event.preventDefault()
        target.click()
        break
      default:
        break
    }
  }

  const showTopLevelState = snapshot === null && (nav.status === 'loading' || nav.status === 'error')

  const renderRegistrationItem = (item: NavigationItem) => {
    const label = buildItemLabel(item)
    const current =
      (route.name === 'task' && item.kind === 'task' && route.id === item.id) ||
      (route.name === 'service' && item.kind === 'service' && route.id === item.id)
    return (
      <li key={`${item.kind}:${item.id}`}>
        <button
          type="button"
          className="pm-sidebar__item"
          data-nav-item={item.kind}
          data-status={item.summaryKind}
          aria-label={label}
          title={label}
          aria-current={current ? 'page' : undefined}
          onClick={() => navigate(registrationPath(item))}
        >
          <StatusGlyph status={item.summaryKind} />
          {!collapsed ? <span className="pm-sidebar__itemLabel">{item.name}</span> : null}
          {!collapsed && item.activeCount > 0 ? (
            <span className="pm-badge pm-sidebar__badge" data-badge="active" data-tone="running" aria-hidden="true">
              {item.activeCount}
            </span>
          ) : null}
          {!collapsed && item.queuedCount > 0 ? (
            <span className="pm-badge pm-sidebar__badge" data-badge="queued" data-tone="waiting" aria-hidden="true">
              {item.queuedCount}
            </span>
          ) : null}
          {!collapsed && item.attentionCount > 0 ? (
            <span className="pm-badge pm-sidebar__badge" data-badge="attention" data-tone="warning" aria-hidden="true">
              {item.attentionCount}
            </span>
          ) : null}
        </button>
      </li>
    )
  }

  const renderRegistrationGroup = (group: RegistrationGroupConfig) => {
    const label = t(group.labelKey)
    const groupItems = snapshot ? snapshot.items.filter((item) => item.kind === group.kind) : null
    const query = queries[group.key].trim()
    const needle = query.toLocaleLowerCase()
    const visibleItems = groupItems
      ? needle
        ? groupItems.filter((item) => item.name.toLocaleLowerCase().includes(needle))
        : groupItems
      : null
    const countKnown = groupItems !== null
    const visibleCount = visibleItems ? visibleItems.length : 0
    const totalCount = groupItems ? groupItems.length : 0
    const searchActive = needle.length > 0
    const closed = closedGroups[group.key]
    const toggleLabel = countKnown
      ? t('nav.groupToggle', { group: label, count: visibleCount })
      : t('nav.groupToggleNoCount', { group: label })
    const canSearch =
      groupItems !== null && groupItems.length >= GROUP_SEARCH_THRESHOLD && !collapsed && !closed

    return (
      <li key={group.key} className="pm-sidebar__group" data-group={group.key}>
        {collapsed ? (
          <button
            type="button"
            className="pm-sidebar__railGroup"
            aria-label={t('nav.railExpandGroup', { group: label })}
            title={t('nav.railExpandGroup', { group: label })}
            onClick={() => expandRailGroup(group.key)}
          >
            {group.icon}
          </button>
        ) : (
          <div className="pm-sidebar__groupHeader">
            <button
              type="button"
              className="pm-sidebar__groupToggle"
              aria-expanded={!closed}
              aria-label={toggleLabel}
              onClick={() => toggleGroup(group.key)}
            >
              <ChevronDown
                size={14}
                strokeWidth={1.75}
                aria-hidden="true"
                className="pm-sidebar__chevron"
                data-open={closed ? 'false' : 'true'}
              />
              <span className="pm-sidebar__groupName">{label}</span>
              {countKnown ? (
                <span className="pm-sidebar__groupCount pm-tabular">
                  {searchActive ? `${visibleCount}/${totalCount}` : totalCount}
                </span>
              ) : null}
            </button>
            {countKnown ? (
              <button
                type="button"
                className="pm-sidebar__add"
                aria-label={t('nav.add', { group: label })}
                title={t('nav.add', { group: label })}
                onClick={() => navigate(`${ROUTES.register}?kind=${group.kindQuery}`)}
              >
                <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
              </button>
            ) : null}
          </div>
        )}

        {collapsed || !closed ? (
          <div className="pm-sidebar__groupBody">
            {!collapsed && canSearch ? (
              <div className="pm-sidebar__search">
                <SearchIcon size={14} strokeWidth={1.75} aria-hidden="true" />
                <input
                  type="search"
                  className="pm-sidebar__searchInput"
                  value={queries[group.key]}
                  onChange={(event) => setQuery(group.key, event.target.value)}
                  placeholder={t('nav.searchPlaceholder', { group: label })}
                  aria-label={t('nav.searchLabel', { group: label })}
                />
                {queries[group.key] ? (
                  <button
                    type="button"
                    className="pm-sidebar__searchClear"
                    aria-label={t('nav.clearSearch')}
                    title={t('nav.clearSearch')}
                    onClick={() => setQuery(group.key, '')}
                  >
                    <X size={14} strokeWidth={1.75} aria-hidden="true" />
                  </button>
                ) : null}
              </div>
            ) : null}

            {snapshot === null ? (
              nav.status === 'unavailable' && !collapsed ? (
                <p className="pm-sidebar__empty" title={t('nav.unavailableGroupHint')}>
                  {t('nav.unavailableGroup', { group: label })}
                </p>
              ) : null
            ) : visibleItems && visibleItems.length > 0 ? (
              <ul className="pm-sidebar__items">{visibleItems.map(renderRegistrationItem)}</ul>
            ) : !collapsed ? (
              <p className="pm-sidebar__empty">
                {searchActive
                  ? t('nav.searchNoMatch', { query, group: label })
                  : t(group.emptyKey)}
              </p>
            ) : null}
          </div>
        ) : null}
      </li>
    )
  }

  const pluginItems = snapshot ? snapshot.items.filter((item) => item.kind === 'plugin') : []
  const pluginEntries = snapshot
    ? [...snapshot.pluginSidebarEntries].sort((a, b) => a.order - b.order)
    : []
  const showPluginsGroup = snapshot !== null && (pluginEntries.length > 0 || pluginItems.length > 0)
  const pluginCount = pluginEntries.length > 0 ? pluginEntries.length : pluginItems.length
  const registrationSummary = (() => {
    const map = new Map<string, RegistrationSummary>()
    for (const item of pluginItems) map.set(item.id, { id: item.id, name: item.name, pageCount: 0 })
    for (const entry of pluginEntries) {
      const existing = map.get(entry.registrationId)
      if (existing) existing.pageCount += 1
      else map.set(entry.registrationId, { id: entry.registrationId, name: entry.title, pageCount: 1 })
    }
    return Array.from(map.values())
  })()

  const renderPluginEntry = (entry: PluginSidebarEntry) => {
    const unavailable = entry.availability === 'unavailable'
    const label = unavailable ? `${entry.title}，${t('nav.pluginUnavailable')}` : entry.title
    const current =
      route.name === 'pluginView' &&
      route.registrationId === entry.registrationId &&
      route.viewId === entry.viewId
    const glyphStatus = unavailable ? 'unavailable' : 'ready'
    return (
      <li key={`${entry.registrationId}:${entry.viewId}`}>
        <button
          type="button"
          className="pm-sidebar__item"
          data-nav-item="plugin"
          data-status={glyphStatus}
          aria-label={label}
          title={unavailable ? t('nav.pluginUnavailableHint') : entry.title}
          aria-current={current ? 'page' : undefined}
          disabled={unavailable}
          onClick={() => navigate(pluginViewPath(entry.registrationId, entry.viewId))}
          onContextMenu={(event: ReactMouseEvent<HTMLButtonElement>) => {
            event.preventDefault()
            openPluginMenu(entry, event.currentTarget, event.clientX, event.clientY)
          }}
          onKeyDown={(event: ReactKeyboardEvent<HTMLButtonElement>) => {
            if (event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10')) {
              event.preventDefault()
              const rect = event.currentTarget.getBoundingClientRect()
              openPluginMenu(entry, event.currentTarget, rect.left + 24, rect.top + 24)
            }
          }}
        >
          <span className="pm-status-glyph" data-status={glyphStatus} aria-hidden="true">
            {unavailable ? (
              <Ban size={14} strokeWidth={1.75} aria-hidden="true" />
            ) : (
              <Puzzle size={14} strokeWidth={1.75} aria-hidden="true" />
            )}
          </span>
          {!collapsed ? <span className="pm-sidebar__itemLabel">{entry.title}</span> : null}
        </button>
      </li>
    )
  }

  const gateway = snapshot?.gatewayNav ?? null
  const gatewayLabel = gateway
    ? (() => {
        const base = t('nav.itemAria', { name: t('nav.gateway'), status: gatewayStatusLabel(gateway.status) })
        if (gateway.activeCircuitAlerts <= 0) return base
        return t('nav.itemAriaCounts', {
          base,
          counts: t('nav.badgeGatewayWarnings', { count: gateway.activeCircuitAlerts }),
        })
      })()
    : t('nav.gateway')

  const pluginsLabel = t('nav.group.plugins')
  const pluginsClosed = closedGroups.plugins

  return (
    <aside
      className="pm-sidebar"
      aria-label={t('app.name')}
      data-collapsed={collapsed ? 'true' : 'false'}
    >
      <div className="pm-sidebar__head">
        <button
          type="button"
          className="pm-sidebar__collapse"
          aria-label={collapsed ? t('nav.expand') : t('nav.collapse')}
          title={collapsed ? t('nav.expand') : t('nav.collapse')}
          aria-expanded={!collapsed}
          onClick={() => onSetCollapsed(!collapsed)}
        >
          <span className="pm-sidebar__brandMark" aria-hidden="true">
            <Home size={18} strokeWidth={1.75} />
          </span>
          {!collapsed ? <span className="pm-sidebar__brandName">{t('app.name')}</span> : null}
        </button>
      </div>

      <nav
        className="pm-sidebar__nav"
        aria-label={t('nav.mainLabel')}
        ref={navRef}
        onKeyDown={handleNavKeyDown}
      >
        {showTopLevelState ? (
          <p
            className={
              nav.status === 'error'
                ? 'pm-sidebar__stateText pm-sidebar__stateText--error'
                : 'pm-sidebar__stateText'
            }
          >
            {nav.status === 'error' ? t('nav.loadErrorGroup') : t('nav.loadingGroup')}
          </p>
        ) : null}
        <ul className="pm-sidebar__list">
          <li>
            <button
              type="button"
              className="pm-sidebar__item"
              data-nav-item="overview"
              aria-label={t('nav.overview')}
              title={t('nav.overview')}
              aria-current={route.name === 'dashboard' ? 'page' : undefined}
              onClick={() => navigate(ROUTES.dashboard)}
            >
              <span className="pm-sidebar__leadIcon" aria-hidden="true">
                <Home size={18} strokeWidth={1.75} />
              </span>
              {!collapsed ? <span className="pm-sidebar__itemLabel">{t('nav.overview')}</span> : null}
            </button>
          </li>

          {REGISTRATION_GROUPS.map(renderRegistrationGroup)}

          {showPluginsGroup ? (
            <li className="pm-sidebar__group" data-group="plugins">
              {collapsed ? (
                <button
                  type="button"
                  className="pm-sidebar__railGroup"
                  aria-label={t('nav.railExpandGroup', { group: pluginsLabel })}
                  title={t('nav.railExpandGroup', { group: pluginsLabel })}
                  onClick={() => expandRailGroup('plugins')}
                >
                  <Puzzle size={18} strokeWidth={1.75} aria-hidden="true" />
                </button>
              ) : (
                <div className="pm-sidebar__groupHeader">
                  <button
                    type="button"
                    className="pm-sidebar__groupToggle"
                    aria-expanded={!pluginsClosed}
                    aria-label={t('nav.groupToggle', { group: pluginsLabel, count: pluginCount })}
                    onClick={() => toggleGroup('plugins')}
                  >
                    <ChevronDown
                      size={14}
                      strokeWidth={1.75}
                      aria-hidden="true"
                      className="pm-sidebar__chevron"
                      data-open={pluginsClosed ? 'false' : 'true'}
                    />
                    <span className="pm-sidebar__groupName">{pluginsLabel}</span>
                    <span className="pm-sidebar__groupCount pm-tabular">{pluginCount}</span>
                  </button>
                  <div className="pm-sidebar__anchor" ref={pluginsAnchorRef}>
                    <button
                      ref={manageButtonRef}
                      type="button"
                      className="pm-sidebar__add"
                      aria-label={t('nav.managePlugins')}
                      title={t('nav.managePlugins')}
                      aria-haspopup="dialog"
                      aria-expanded={pluginsPopoverOpen}
                      onClick={() => setPluginsPopoverOpen((open) => !open)}
                    >
                      <Ellipsis size={16} strokeWidth={1.75} aria-hidden="true" />
                    </button>
                    {pluginsPopoverOpen ? (
                      <div
                        ref={pluginsDialogRef}
                        className="pm-popover pm-sidebar__plugins"
                        role="dialog"
                        aria-label={t('nav.pluginsMenuLabel')}
                        tabIndex={-1}
                        onKeyDown={(event) => {
                          if (event.key === 'Escape') {
                            event.preventDefault()
                            event.stopPropagation()
                            closePluginsPopover(true)
                          }
                        }}
                      >
                        <p className="pm-popover__title">{t('nav.pluginsMenuLabel')}</p>
                        {registrationSummary.length > 0 ? (
                          <ul className="pm-menu__list">
                            {registrationSummary.map((registration) => (
                              <li key={registration.id}>
                                <button
                                  type="button"
                                  className="pm-menu__item"
                                  onClick={() => {
                                    setPluginsPopoverOpen(false)
                                    navigate(pluginManagePath(registration.id))
                                  }}
                                >
                                  <span className="pm-menu__itemLabel">{registration.name}</span>
                                  {registration.pageCount > 0 ? (
                                    <span className="pm-sidebar__groupCount pm-tabular">
                                      {registration.pageCount}
                                    </span>
                                  ) : null}
                                </button>
                              </li>
                            ))}
                          </ul>
                        ) : (
                          <div className="pm-popover__empty">
                            <p>{t('nav.pluginsMenuEmpty')}</p>
                            <p className="pm-popover__hint">{t('nav.pluginsMenuEmptyHint')}</p>
                          </div>
                        )}
                      </div>
                    ) : null}
                  </div>
                  <button
                    type="button"
                    className="pm-sidebar__add"
                    aria-label={t('nav.add', { group: pluginsLabel })}
                    title={t('nav.add', { group: pluginsLabel })}
                    onClick={() => navigate(`${ROUTES.register}?kind=plugin`)}
                  >
                    <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
                  </button>
                </div>
              )}

              {collapsed || !pluginsClosed ? (
                <div className="pm-sidebar__groupBody">
                  {pluginEntries.length > 0 ? (
                    <ul className="pm-sidebar__items">{pluginEntries.map(renderPluginEntry)}</ul>
                  ) : !collapsed ? (
                    <p className="pm-sidebar__empty">{t('nav.pluginEmpty')}</p>
                  ) : null}
                </div>
              ) : null}
            </li>
          ) : null}

          <li className="pm-sidebar__spacer" aria-hidden="true" />

          <li>
            <button
              type="button"
              className="pm-sidebar__item"
              data-nav-item="gateway"
              aria-label={gatewayLabel}
              title={gatewayLabel}
              aria-current={route.name === 'gateway' ? 'page' : undefined}
              onClick={() => navigate(ROUTES.gateway)}
            >
              {gateway ? (
                <StatusGlyph status={gateway.status} />
              ) : (
                <span className="pm-sidebar__leadIcon" aria-hidden="true">
                  <Bot size={18} strokeWidth={1.75} />
                </span>
              )}
              {!collapsed ? (
                <span className="pm-sidebar__itemLabelGroup">
                  <span className="pm-sidebar__itemLabel">{t('nav.gateway')}</span>
                  {gateway ? (
                    <span className="pm-sidebar__subLabel">{gatewayStatusLabel(gateway.status)}</span>
                  ) : null}
                </span>
              ) : null}
              {gateway && gateway.activeCircuitAlerts > 0 ? (
                <span className="pm-badge pm-sidebar__badge" data-badge="warning" data-tone="warning" aria-hidden="true">
                  {gateway.activeCircuitAlerts}
                </span>
              ) : null}
            </button>
          </li>
          <li>
            <button
              type="button"
              className="pm-sidebar__item"
              data-nav-item="activity"
              aria-label={t('nav.activity')}
              title={t('nav.activity')}
              aria-current={route.name === 'activity' ? 'page' : undefined}
              onClick={() => navigate(ROUTES.activity)}
            >
              <span className="pm-sidebar__leadIcon" aria-hidden="true">
                <ActivityIcon size={18} strokeWidth={1.75} />
              </span>
              {!collapsed ? <span className="pm-sidebar__itemLabel">{t('nav.activity')}</span> : null}
            </button>
          </li>
        </ul>
      </nav>

      {notice ? (
        <div className="pm-sidebar__notice" role="status">
          {notice}
        </div>
      ) : null}

      <div className="pm-sidebar__footer">
        {snapshot === null && nav.status === 'unavailable' ? (
          <div className="pm-sidebar__connection" data-connection="unavailable">
            <span className="pm-sidebar__connectionDot" aria-hidden="true" />
            {!collapsed ? (
              <span className="pm-sidebar__connectionText">{t('nav.connectionUnavailable')}</span>
            ) : null}
          </div>
        ) : null}
        {snapshot === null && nav.status === 'loading' ? (
          <div className="pm-sidebar__connection" data-connection="loading">
            <span className="pm-sidebar__connectionDot" aria-hidden="true" />
            {!collapsed ? (
              <span className="pm-sidebar__connectionText">{t('nav.connectionLoading')}</span>
            ) : null}
          </div>
        ) : null}
        {snapshot === null && nav.status === 'error' ? (
          <div className="pm-sidebar__connection" data-connection="error">
            <span className="pm-sidebar__connectionText">{t('nav.connectionError')}</span>
            {!collapsed ? (
              <button
                type="button"
                className="pm-sidebar__add"
                aria-label={t('nav.reloadNavigation')}
                title={t('nav.reloadNavigation')}
                onClick={nav.reload}
              >
                <RefreshCw size={16} strokeWidth={1.75} aria-hidden="true" />
              </button>
            ) : null}
          </div>
        ) : null}
        <button
          type="button"
          className="pm-sidebar__item"
          data-nav-item="settings"
          aria-label={t('nav.settings')}
          title={t('nav.settings')}
          aria-current={route.name === 'settings' ? 'page' : undefined}
          onClick={() => navigate(ROUTES.settings)}
        >
          <span className="pm-sidebar__leadIcon" aria-hidden="true">
            <SettingsIcon size={18} strokeWidth={1.75} />
          </span>
          {!collapsed ? <span className="pm-sidebar__itemLabel">{t('nav.settings')}</span> : null}
        </button>
      </div>

      {pluginMenu
        ? createPortal(
            <div
              ref={menuRef}
              className="pm-menu"
              role="menu"
              aria-label={t('nav.pluginMenuLabel')}
              tabIndex={-1}
              style={{ left: pluginMenu.x, top: pluginMenu.y }}
              onKeyDown={handleMenuKeyDown}
            >
              <p className="pm-menu__title">{pluginMenu.title}</p>
              <button
                type="button"
                role="menuitem"
                className="pm-menu__item"
                disabled={!port?.reloadPlugin || menuPending}
                title={!port?.reloadPlugin ? t('nav.pluginReloadUnavailable') : undefined}
                onClick={() => {
                  void handleReloadPlugin()
                }}
              >
                <RotateCw size={16} strokeWidth={1.75} aria-hidden="true" />
                <span>{menuPending ? t('nav.pluginReloadPending') : t('nav.pluginMenuReload')}</span>
              </button>
              <button
                type="button"
                role="menuitem"
                className="pm-menu__item"
                onClick={() => {
                  const registrationId = pluginMenu.registrationId
                  closePluginMenu(false)
                  navigate(pluginManagePath(registrationId))
                }}
              >
                <Wrench size={16} strokeWidth={1.75} aria-hidden="true" />
                <span>{t('nav.pluginMenuSettings')}</span>
              </button>
              {menuError ? (
                <p className="pm-menu__error" role="alert">
                  {menuError}
                </p>
              ) : null}
            </div>,
            document.body,
          )
        : null}
    </aside>
  )
}
