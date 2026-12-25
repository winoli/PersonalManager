import { t } from '@/i18n'

import type { ShellNavigationSnapshot } from './contracts'
import { pluginManagePath, ROUTES, type AppRoute } from './router'

export interface BreadcrumbParent {
  label: string
  /** 有 path 的父级渲染为可点击按钮，否则为纯文本。 */
  path?: string
}

export interface BreadcrumbModel {
  parents: BreadcrumbParent[]
  current: string
}

function resolvePluginName(registrationId: string, snapshot: ShellNavigationSnapshot | null): string {
  const item = snapshot?.items.find((entry) => entry.kind === 'plugin' && entry.id === registrationId)
  if (item) return item.name
  const entry = snapshot?.pluginSidebarEntries.find((candidate) => candidate.registrationId === registrationId)
  if (entry) return entry.title
  return registrationId
}

/**
 * 按 doc/04 §4.1 的主从层级生成面包屑：
 * 父级为分组/上级页面，当前页始终是 `<h1>`。
 */
export function buildBreadcrumb(route: AppRoute, snapshot: ShellNavigationSnapshot | null): BreadcrumbModel {
  switch (route.name) {
    case 'dashboard':
      return { parents: [], current: t('route.dashboard') }
    case 'task': {
      const item = snapshot?.items.find((entry) => entry.kind === 'task' && entry.id === route.id)
      return {
        parents: [{ label: t('route.tasksCrumb') }],
        current: item?.name ?? t('route.taskDetail'),
      }
    }
    case 'service': {
      const item = snapshot?.items.find((entry) => entry.kind === 'service' && entry.id === route.id)
      return {
        parents: [{ label: t('route.servicesCrumb') }],
        current: item?.name ?? t('route.serviceDetail'),
      }
    }
    case 'pluginManage': {
      const name = resolvePluginName(route.registrationId, snapshot)
      return {
        parents: [{ label: t('route.pluginsCrumb') }, { label: name }],
        current: t('route.pluginManageSuffix'),
      }
    }
    case 'pluginView': {
      const name = resolvePluginName(route.registrationId, snapshot)
      const entry = snapshot?.pluginSidebarEntries.find(
        (candidate) =>
          candidate.registrationId === route.registrationId && candidate.viewId === route.viewId,
      )
      return {
        parents: [
          { label: t('route.pluginsCrumb') },
          { label: name, path: pluginManagePath(route.registrationId) },
        ],
        current: entry?.title ?? t('route.pluginView'),
      }
    }
    case 'gateway':
      return { parents: [], current: t('route.gateway') }
    case 'activity':
      return { parents: [], current: t('route.activity') }
    case 'settings':
      return { parents: [], current: t('route.settings') }
    case 'register':
      return { parents: [], current: t('route.register') }
    case 'removed':
      return {
        parents: [
          { label: t('route.activity'), path: ROUTES.activity },
          { label: t('route.removed') },
        ],
        current: route.registrationId,
      }
    case 'notFound':
    default:
      return { parents: [], current: t('page.notFoundTitle') }
  }
}
