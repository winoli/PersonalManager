import { render, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

const invalidationState = vi.hoisted(() => ({
  listener: null as ((event: { revision: number; scopes: string[] }) => void) | null,
  unlisten: vi.fn(),
}))

vi.mock('@/api/shellPort', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/api/shellPort')>()
  return {
    ...actual,
    subscribeInvalidation: vi.fn(async (listener) => {
      invalidationState.listener = listener
      return invalidationState.unlisten
    }),
  }
})

import { App, type NavigateEventsSubscriber } from '@/App'
import type { ShellPort } from '@/components/shell/contracts'
import {
  activityItem,
  dashboardSnapshot,
  executionCard,
  navSnapshot,
  pagesPort,
} from './helpers'

function baseShell(): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
  } as ShellPort
}

function populatedSnapshot() {
  return dashboardSnapshot({
    summary: {
      activeTaskCount: 1,
      activeExecutionCount: 1,
      readyServiceCount: 0,
      attentionCount: 0,
      nextScheduledAt: null,
    },
    activeExecutions: [
      executionCard({ executionId: 'exec-1', registrationId: 't1', progress: null }),
    ],
    recentActivity: [activityItem(1, { message: '活动 1' })],
  })
}

function renderDashboard(port: ReturnType<typeof pagesPort>) {
  window.history.replaceState(null, '', '/dashboard')
  return render(
    <App port={baseShell()} pagesPort={port} navigateEvents={null as unknown as NavigateEventsSubscriber} />,
  )
}

describe('pm-invalidation 自动同步（评审 2.1 前端）', () => {
  it('失效事件驱动当前页面重拉；revision 去重；卸载时退订', async () => {
    const getDashboard = vi.fn().mockResolvedValue(populatedSnapshot())
    const port = pagesPort({ getDashboard })
    const view = renderDashboard(port)

    expect(await screen.findByText('活动任务')).toBeInTheDocument()
    await waitFor(() => expect(getDashboard).toHaveBeenCalledTimes(1))
    // 订阅注册总是尝试；jsdom/浏览器（无事件桥）下 subscribeInvalidation 静默不启用。
    expect(vi.mocked((await import('@/api/shellPort')).subscribeInvalidation)).toHaveBeenCalledTimes(1)

    // revision 5 → 当前页面读模型自动重拉。
    invalidationState.listener?.({ revision: 5, scopes: ['dashboard'] })
    await waitFor(() => expect(getDashboard).toHaveBeenCalledTimes(2))

    // 相同/更旧 revision 不触发重复刷新。
    invalidationState.listener?.({ revision: 5, scopes: ['dashboard'] })
    invalidationState.listener?.({ revision: 4, scopes: ['navigation'] })
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(getDashboard).toHaveBeenCalledTimes(2)

    // 更新 revision → 再次重拉。
    invalidationState.listener?.({ revision: 6, scopes: ['navigation'] })
    await waitFor(() => expect(getDashboard).toHaveBeenCalledTimes(3))

    view.unmount()
    expect(invalidationState.unlisten).toHaveBeenCalledTimes(1)
  })

  it('载荷缺 revision 时忽略，不影响现有页面行为', async () => {
    const getDashboard = vi.fn().mockResolvedValue(populatedSnapshot())
    const port = pagesPort({ getDashboard })
    renderDashboard(port)

    expect(await screen.findByText('活动任务')).toBeInTheDocument()
    await waitFor(() => expect(getDashboard).toHaveBeenCalledTimes(1))

    invalidationState.listener?.({ revision: 'not-a-number' } as never)
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(getDashboard).toHaveBeenCalledTimes(1)
  })
})

