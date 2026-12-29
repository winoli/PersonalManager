import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
  type ReactNode,
} from 'react'

import { ActivityPage } from '@/components/pages/ActivityPage'
import { DashboardPage } from '@/components/pages/DashboardPage'
import { GatewayPage } from '@/components/pages/GatewayPage'
import { RegisterPage } from '@/components/pages/RegisterPage'
import { RemovedArchivePage } from '@/components/pages/RemovedArchivePage'
import { ServicePage } from '@/components/pages/ServicePage'
import { TaskPage } from '@/components/pages/TaskPage'
import type { PagesPort } from '@/components/pages/port'
import { SettingsPage } from '@/components/settings/SettingsPage'
import { SearchDialog } from '@/components/SearchDialog'
import { Sidebar } from '@/components/Sidebar'
import { Toolbar } from '@/components/Toolbar'
import type { Appearance, ShellPort } from '@/components/shell/contracts'
import { buildBreadcrumb } from '@/components/shell/breadcrumb'
import { matchRoute, ROUTES, type AppRoute } from '@/components/shell/router'
import {
  clearThemeFromRoot,
  readSystemAppearance,
  watchSystemAppearance,
} from '@/components/shell/theme'
import { useAppearance } from '@/components/shell/useAppearance'
import {
  latestInvalidation,
  useBackendInvalidation,
} from '@/components/shell/useBackendInvalidation'
import { useMediaQuery } from '@/components/shell/useMediaQuery'
import { useNotifications } from '@/components/shell/useNotifications'
import { useShellInvalidation, useTopicRevision } from '@/components/shell/useShellInvalidation'
import { useShellNavigation } from '@/components/shell/useShellNavigation'
import { PluginHostProvider } from '@/features/plugins/PluginHostContext'
import { PluginManagePage, PluginViewPage } from '@/features/plugins/PluginPage'
import { withPluginShellCapabilities } from '@/features/plugins/pluginTheme'
import { t } from '@/i18n'

const COLLAPSED_STORAGE_KEY = 'pm.sidebar.collapsed'
const NARROW_QUERY = '(max-width: 1080px)'

export type NavigateEventsSubscriber = (handler: (path: string) => void) => () => void

export interface AppProps {
  port?: ShellPort | null
  /** 4.3 页面数据端口；缺省时已连接页仍显示“尚未接入”占位（兼容仅注入外壳端口的场景）。 */
  pagesPort?: PagesPort | null
  /** `pm-navigate` 事件订阅器；返回在卸载时调用的退订函数。 */
  navigateEvents?: NavigateEventsSubscriber | null
}

function readStoredCollapsed(): boolean | null {
  try {
    const raw = window.localStorage.getItem(COLLAPSED_STORAGE_KEY)
    if (raw === '1') return true
    if (raw === '0') return false
  } catch {
    // 存储不可用时回退到窗口宽度判断。
  }
  return null
}

function writeStoredCollapsed(collapsed: boolean): void {
  try {
    window.localStorage.setItem(COLLAPSED_STORAGE_KEY, collapsed ? '1' : '0')
  } catch {
    // 忽略存储写入失败：折叠状态仍在当前窗口生效。
  }
}

function readInitialCollapsed(): boolean {
  const stored = readStoredCollapsed()
  if (stored !== null) return stored
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return false
  try {
    return window.matchMedia(NARROW_QUERY).matches
  } catch {
    return false
  }
}

/** 订阅系统深浅色（prefers-color-scheme）；无法检测时按浅色处理。 */
function useSystemAppearance(): Appearance {
  const [appearance, setAppearance] = useState<Appearance>(() => readSystemAppearance())
  useEffect(() => watchSystemAppearance(setAppearance), [])
  return appearance
}

interface PlaceholderCopy {
  title: string
  scope: string
}

function placeholderCopy(route: AppRoute): PlaceholderCopy | null {
  switch (route.name) {
    case 'dashboard':
      return { title: t('route.dashboard'), scope: t('page.scope.dashboard') }
    case 'task':
      return { title: t('route.taskDetail'), scope: t('page.scope.detail') }
    case 'service':
      return { title: t('route.serviceDetail'), scope: t('page.scope.detail') }
    case 'pluginManage':
      return { title: t('route.pluginManage'), scope: t('page.scope.detail') }
    case 'pluginView':
      return { title: t('route.pluginView'), scope: t('page.scope.detail') }
    case 'gateway':
      return { title: t('route.gateway'), scope: t('page.scope.gateway') }
    case 'activity':
      return { title: t('route.activity'), scope: t('page.scope.activity') }
    case 'register':
      return { title: t('route.register'), scope: t('page.scope.register') }
    case 'removed':
      return { title: t('route.removed'), scope: t('page.scope.removed') }
    default:
      return null
  }
}

/**
 * 桌面外壳根组件（计划 4.0 / 4.2）。
 *
 * 数据全部来自注入的 `ShellPort`；未注入或端口未实现某能力时展示明确的
 * “尚未接入”空态，不伪造业务数据或成功响应。真实 Tauri 适配器在
 * `src/api/client.ts` 中实现后由入口注入。
 */
export function App({ port = null, pagesPort = null, navigateEvents = null }: AppProps) {
  const shellPort = useMemo(
    () => port ? withPluginShellCapabilities(port, pagesPort) : null,
    [pagesPort, port],
  )
  // 先订阅失效通知，再读取快照（doc/04 §7.1）。
  // - 外壳端口 `subscribe`：pm-navigate → navigation 失效（托盘/通知/二次启动）；
  // - 后端 `pm-invalidation` 推送（评审 2.1）：后台计划触发 / 服务恢复 / 网关调用
  //   等提交后的读模型 revision 变化，折算为 navigation 信号驱动当前页面自动重拉。
  const shellInvalidation = useShellInvalidation(shellPort)
  const backendInvalidation = useBackendInvalidation()
  const invalidation = latestInvalidation(shellInvalidation, backendInvalidation)
  // 页面在导航失效信号变化时重新读取各自快照。
  const pageRevision = useTopicRevision(invalidation, 'navigation')
  const nav = useShellNavigation(shellPort, invalidation)
  const systemAppearance = useSystemAppearance()
  const appearance = useAppearance(shellPort, invalidation, systemAppearance)
  const notifications = useNotifications(shellPort, invalidation)

  const [route, setRoute] = useState<AppRoute>(() => matchRoute(window.location.pathname))
  const [searchOpen, setSearchOpen] = useState(false)
  const [collapsed, setCollapsed] = useState<boolean>(() => readInitialCollapsed())
  const isNarrow = useMediaQuery(NARROW_QUERY)

  const searchTriggerRef = useRef<HTMLButtonElement>(null)
  const mainRef = useRef<HTMLElement>(null)

  // 根路径规范化为 /dashboard，避免刷新后停留在空路径。
  useEffect(() => {
    if (window.location.pathname === '/') {
      window.history.replaceState(null, '', ROUTES.dashboard)
    }
  }, [])

  // 浏览器前进/后退同步路由。
  useEffect(() => {
    const handlePopState = () => {
      setRoute(matchRoute(window.location.pathname))
    }
    window.addEventListener('popstate', handlePopState)
    return () => window.removeEventListener('popstate', handlePopState)
  }, [])

  // 窄窗口自动折叠侧栏（不覆盖用户已保存的偏好；用户可手动展开）。
  useEffect(() => {
    if (isNarrow) setCollapsed(true)
  }, [isNarrow])

  // 卸载时移除主题根属性，避免污染后续挂载或测试环境。
  useEffect(() => () => clearThemeFromRoot(), [])

  const navigate = useCallback((path: string) => {
    const current = `${window.location.pathname}${window.location.search}`
    if (current !== path) window.history.pushState(null, '', path)
    setRoute(matchRoute(path))
  }, [])

  // 后端 `pm-navigate`（托盘/通知激活与二次启动）携带目标路由，走与点击导航相同的路径。
  useEffect(() => {
    if (!navigateEvents) return undefined
    return navigateEvents((path) => {
      navigate(path)
    })
  }, [navigate, navigateEvents])

  const handleSetCollapsed = useCallback((next: boolean) => {
    writeStoredCollapsed(next)
    setCollapsed(next)
  }, [])

  const breadcrumb = buildBreadcrumb(route, nav.snapshot)
  const pageName = route.name === 'notFound' ? t('page.notFoundTitle') : breadcrumb.current

  useEffect(() => {
    document.title =
      notifications.unreadCount > 0
        ? t('app.documentTitleUnread', { count: notifications.unreadCount, page: pageName })
        : t('app.documentTitle', { page: pageName })
  }, [pageName, notifications.unreadCount])

  // 全局搜索快捷键：Ctrl+K / Cmd+K。
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (!(event.ctrlKey || event.metaKey) || event.altKey) return
      if (event.key.toLowerCase() !== 'k') return
      event.preventDefault()
      setSearchOpen(true)
    }
    window.addEventListener('keydown', handleKeyDown)
    return () => window.removeEventListener('keydown', handleKeyDown)
  }, [])

  const openSearch = useCallback(() => setSearchOpen(true), [])
  const closeSearch = useCallback(() => {
    setSearchOpen(false)
    searchTriggerRef.current?.focus()
  }, [])

  const handleSkipToMain = useCallback((event: ReactMouseEvent<HTMLAnchorElement>) => {
    event.preventDefault()
    mainRef.current?.focus()
  }, [])

  const errorMessageText = nav.error ?? ''

  let content: ReactNode
  if (route.name === 'settings') {
    content = (
      <SettingsPage
        appearance={appearance}
        port={pagesPort}
        onConfigApplied={() => {
          // 配置导入可能改变主题、密度与登记项：重新读取导航快照与外观设置。
          nav.reload()
          appearance.refresh()
        }}
      />
    )
  } else if (route.name === 'notFound') {
    content = (
      <div className="pm-page">
        <div className="pm-page__state" data-state="notFound">
          <h2 className="pm-page__title">{t('page.notFoundTitle')}</h2>
          <p className="pm-page__text">{t('page.notFoundBody', { path: route.path })}</p>
          <div className="pm-page__actions">
            <button
              type="button"
              className="pm-button pm-button--primary"
              onClick={() => navigate(ROUTES.dashboard)}
            >
              {t('page.goDashboard')}
            </button>
          </div>
        </div>
      </div>
    )
  } else if (nav.status === 'loading' && !nav.snapshot) {
    content = (
      <div className="pm-page">
        <p className="pm-page__stateText" role="status">
          {t('nav.loadingGroup')}
        </p>
      </div>
    )
  } else if (nav.status === 'error' && !nav.snapshot) {
    content = (
      <div className="pm-page">
        <div className="pm-page__state" data-state="error">
          <h2 className="pm-page__title">{t('page.loadErrorTitle')}</h2>
          <p className="pm-page__text">{t('page.loadErrorBody', { message: errorMessageText })}</p>
          <div className="pm-page__actions">
            <button
              type="button"
              className="pm-button pm-button--primary"
              onClick={nav.reload}
            >
              {t('common.retry')}
            </button>
          </div>
        </div>
      </div>
    )
  } else if (!nav.snapshot) {
    content = (
      <div className="pm-page">
        <div className="pm-page__state" data-state="unavailable">
          <h2 className="pm-page__title">{t('page.notConnectedTitle')}</h2>
          <p className="pm-page__text">{t('page.notConnectedBody')}</p>
          <div className="pm-page__actions">
            <button
              type="button"
              className="pm-button pm-button--secondary"
              onClick={() => navigate(ROUTES.settings)}
            >
              {t('page.goAppearance')}
            </button>
          </div>
        </div>
      </div>
    )
  } else if (pagesPort && route.name === 'pluginManage') {
    content = <PluginManagePage key={route.registrationId} registrationId={route.registrationId} />
  } else if (pagesPort && route.name === 'pluginView') {
    content = (
      <PluginViewPage
        key={`${route.registrationId}:${route.viewId}`}
        registrationId={route.registrationId}
        viewId={route.viewId}
      />
    )
  } else if (pagesPort && route.name === 'dashboard') {
    content = (
      <DashboardPage
        port={pagesPort}
        nav={nav.snapshot}
        navigate={navigate}
        refreshToken={pageRevision}
      />
    )
  } else if (pagesPort && route.name === 'task') {
    content = (
      <TaskPage
        key={route.id}
        port={pagesPort}
        registrationId={route.id}
        refreshToken={pageRevision}
      />
    )
  } else if (pagesPort && route.name === 'service') {
    content = (
      <ServicePage
        key={route.id}
        port={pagesPort}
        registrationId={route.id}
        refreshToken={pageRevision}
      />
    )
  } else if (pagesPort && route.name === 'activity') {
    content = <ActivityPage port={pagesPort} navigate={navigate} refreshToken={pageRevision} />
  } else if (pagesPort && route.name === 'removed') {
    content = (
      <RemovedArchivePage
        key={route.registrationId}
        port={pagesPort}
        registrationId={route.registrationId}
        navigate={navigate}
        refreshToken={pageRevision}
      />
    )
  } else if (pagesPort && route.name === 'gateway') {
    content = (
      <GatewayPage
        port={pagesPort}
        nav={nav.snapshot}
        refreshToken={pageRevision}
        onGatewayChanged={nav.reload}
      />
    )
  } else if (pagesPort && route.name === 'register') {
    content = <RegisterPage port={pagesPort} navigate={navigate} onRegistered={nav.reload} />
  } else {
    const placeholder = placeholderCopy(route)
    content = (
      <div className="pm-page">
        {placeholder ? (
          <div className="pm-page__placeholder">
            <span className="pm-badge" data-tone="neutral">
              {t('page.plannedFor', { scope: placeholder.scope })}
            </span>
            <h2 className="pm-page__title">
              {t('page.moduleNotReadyTitle', { title: placeholder.title })}
            </h2>
            <p className="pm-page__text">{t('page.moduleNotReadyBody')}</p>
          </div>
        ) : null}
      </div>
    )
  }

  return (
    <PluginHostProvider
      port={pagesPort}
      navigation={nav.snapshot}
      appearance={appearance}
      navigate={navigate}
    >
      <div className="pm-app" data-sidebar-collapsed={collapsed ? 'true' : 'false'}>
        <a className="pm-skip-link" href="#pm-main" onClick={handleSkipToMain}>
          {t('app.skipToMain')}
        </a>

        <Sidebar
          port={shellPort}
          nav={nav}
          route={route}
          collapsed={collapsed}
          onSetCollapsed={handleSetCollapsed}
          navigate={navigate}
        />

        <div className="pm-shell">
          <Toolbar
            breadcrumb={breadcrumb}
            navigate={navigate}
            appearance={appearance}
            notifications={notifications}
            searchOpen={searchOpen}
            onOpenSearch={openSearch}
            searchTriggerRef={searchTriggerRef}
          />
          <main id="pm-main" ref={mainRef} className="pm-main" tabIndex={-1}>
            {content}
          </main>
        </div>

        {searchOpen ? <SearchDialog port={shellPort} navigate={navigate} onClose={closeSearch} /> : null}
      </div>
    </PluginHostProvider>
  )
}
