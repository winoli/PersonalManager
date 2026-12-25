/**
 * 桌面外壳的轻量路由匹配（doc/04 §4.1）。
 * 不引入额外依赖，使用 History API；路由与面包屑解耦，便于 4.3 页面直接接入。
 */

export type AppRoute =
  | { name: 'dashboard'; path: string }
  | { name: 'task'; id: string; path: string }
  | { name: 'service'; id: string; path: string }
  | { name: 'pluginManage'; registrationId: string; path: string }
  | { name: 'pluginView'; registrationId: string; viewId: string; path: string }
  | { name: 'gateway'; path: string }
  | { name: 'activity'; path: string }
  | { name: 'settings'; path: string }
  | { name: 'register'; path: string }
  | { name: 'removed'; registrationId: string; path: string }
  | { name: 'notFound'; path: string }

export const ROUTES = {
  dashboard: '/dashboard',
  gateway: '/gateway',
  activity: '/activity',
  settings: '/settings',
  register: '/scripts/register',
} as const

export function taskPath(id: string): string {
  return `/tasks/${encodeURIComponent(id)}`
}

export function servicePath(id: string): string {
  return `/services/${encodeURIComponent(id)}`
}

export function pluginManagePath(registrationId: string): string {
  return `/plugins/${encodeURIComponent(registrationId)}`
}

export function pluginViewPath(registrationId: string, viewId: string): string {
  return `/plugins/${encodeURIComponent(registrationId)}/${encodeURIComponent(viewId)}`
}

export function removedPath(registrationId: string): string {
  return `/history/removed/${encodeURIComponent(registrationId)}`
}

function safeDecode(segment: string): string | null {
  try {
    const decoded = decodeURIComponent(segment)
    return decoded.length > 0 ? decoded : null
  } catch {
    return null
  }
}

function normalizePathname(pathname: string): string {
  if (!pathname) return '/'
  let path = pathname.split('?')[0].split('#')[0]
  if (!path.startsWith('/')) path = `/${path}`
  if (path.length > 1 && path.endsWith('/')) path = path.replace(/\/+$/, '')
  return path || '/'
}

/**
 * 将 pathname 匹配为路由。`/` 与空路径规范化为 `/dashboard`。
 * 未知路径或不合法（如解码失败）的 ID 返回 notFound，不抛出异常。
 */
export function matchRoute(pathname: string): AppRoute {
  const path = normalizePathname(pathname)
  if (path === '/' || path === '/dashboard') {
    return { name: 'dashboard', path: ROUTES.dashboard }
  }
  const segments = path.slice(1).split('/')

  if (segments.length === 2 && segments[0] === 'tasks') {
    const id = safeDecode(segments[1])
    if (id) return { name: 'task', id, path: taskPath(id) }
    return { name: 'notFound', path }
  }
  if (segments.length === 2 && segments[0] === 'services') {
    const id = safeDecode(segments[1])
    if (id) return { name: 'service', id, path: servicePath(id) }
    return { name: 'notFound', path }
  }
  if (segments[0] === 'plugins' && (segments.length === 2 || segments.length === 3)) {
    const registrationId = safeDecode(segments[1])
    if (!registrationId) return { name: 'notFound', path }
    if (segments.length === 2) {
      return { name: 'pluginManage', registrationId, path: pluginManagePath(registrationId) }
    }
    const viewId = safeDecode(segments[2])
    if (!viewId) return { name: 'notFound', path }
    return { name: 'pluginView', registrationId, viewId, path: pluginViewPath(registrationId, viewId) }
  }
  if (segments.length === 1) {
    switch (segments[0]) {
      case 'gateway':
        return { name: 'gateway', path: ROUTES.gateway }
      case 'activity':
        return { name: 'activity', path: ROUTES.activity }
      case 'settings':
        return { name: 'settings', path: ROUTES.settings }
      default:
        break
    }
  }
  if (segments.length === 2 && segments[0] === 'scripts' && segments[1] === 'register') {
    return { name: 'register', path: ROUTES.register }
  }
  if (segments.length === 3 && segments[0] === 'history' && segments[1] === 'removed') {
    const registrationId = safeDecode(segments[2])
    if (registrationId) return { name: 'removed', registrationId, path: removedPath(registrationId) }
  }
  return { name: 'notFound', path }
}

/** 判断两个路由是否指向同一导航项（用于侧栏 aria-current 与选中态）。 */
export function isSameRoute(a: AppRoute, b: AppRoute): boolean {
  if (a.name !== b.name) return false
  switch (a.name) {
    case 'task':
      return a.id === (b as Extract<AppRoute, { name: 'task' }>).id
    case 'service':
      return a.id === (b as Extract<AppRoute, { name: 'service' }>).id
    case 'pluginManage':
      return a.registrationId === (b as Extract<AppRoute, { name: 'pluginManage' }>).registrationId
    case 'pluginView':
      return (
        a.registrationId === (b as Extract<AppRoute, { name: 'pluginView' }>).registrationId &&
        a.viewId === (b as Extract<AppRoute, { name: 'pluginView' }>).viewId
      )
    case 'removed':
      return a.registrationId === (b as Extract<AppRoute, { name: 'removed' }>).registrationId
    default:
      return true
  }
}
