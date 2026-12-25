import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type { ShellPort, ShellSearchResponse, ShellSearchResult } from '@/components/shell/contracts'
import {
  mockMatchMedia,
  navItem,
  navSnapshot,
  notificationItem,
  notificationSnapshot,
  renderApp,
} from './helpers'

function basePort(overrides: Partial<ShellPort> = {}): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
    ...overrides,
  }
}

const SEARCH_RESULTS: ShellSearchResult[] = [
  {
    id: 'reg:t1',
    category: 'registration',
    title: '订单同步',
    subtitle: '定时任务 · 正在运行',
    path: '/tasks/t1',
    kind: 'task',
  },
  {
    id: 'act:1',
    category: 'activity',
    title: '订单同步失败',
    subtitle: '2026-12-26 09:00',
    path: '/activity',
  },
]

function searchPort(results: ShellSearchResult[] = SEARCH_RESULTS, extra: Partial<ShellPort> = {}) {
  const search = vi.fn(
    async (query: string, _signal?: AbortSignal): Promise<ShellSearchResponse> => ({ query, results }),
  )
  const port = basePort({
    loadNavigation: vi
      .fn()
      .mockResolvedValue(
        navSnapshot({
          items: [navItem('task', 't1', '订单同步', { summaryKind: 'running', activeCount: 1 })],
        }),
      ),
    search,
    ...extra,
  })
  return { port, search }
}

function openSearch() {
  const trigger = screen.getByRole('button', { name: '全局搜索（Ctrl+K）' })
  fireEvent.click(trigger)
  const dialog = screen.getByRole('dialog', { name: '全局搜索' })
  const input = within(dialog).getByLabelText('全局搜索关键词')
  return { trigger, dialog, input }
}

describe('全局搜索（Ctrl+K）', () => {
  it('工具栏搜索按钮打开弹层并聚焦输入框；Escape 关闭并归还焦点', async () => {
    renderApp(searchPort().port)
    const { trigger, dialog, input } = openSearch()
    expect(input).toHaveFocus()
    expect(within(dialog).getByText('输入关键词开始搜索')).toBeInTheDocument()

    fireEvent.keyDown(input, { key: 'Escape' })
    expect(screen.queryByRole('dialog', { name: '全局搜索' })).toBeNull()
    expect(trigger).toHaveFocus()
  })

  it('全局 Ctrl+K 可随时打开搜索并聚焦输入框', () => {
    renderApp(searchPort().port)
    fireEvent.keyDown(window, { key: 'k', ctrlKey: true })
    const dialog = screen.getByRole('dialog', { name: '全局搜索' })
    expect(within(dialog).getByLabelText('全局搜索关键词')).toHaveFocus()
    expect(document.body).toBeInTheDocument()
  })

  it('未接入搜索接口时显示明确空态，不伪造结果', () => {
    renderApp(basePort())
    const { dialog, input } = openSearch()
    expect(input).toBeDisabled()
    expect(within(dialog).getByText('全局搜索尚未接入')).toBeInTheDocument()
    expect(within(dialog).queryByRole('listbox', { name: '搜索结果' })).toBeNull()
  })

  it('输入后防抖调用搜索、展示分组结果，方向键与 Enter 可打开结果并关闭弹层', async () => {
    const { port, search } = searchPort()
    renderApp(port)
    const { dialog, input } = openSearch()

    fireEvent.change(input, { target: { value: '订单' } })
    expect(search).not.toHaveBeenCalled()
    await waitFor(() => expect(search).toHaveBeenCalledTimes(1), { timeout: 2000 })
    expect(search).toHaveBeenCalledWith('订单', expect.anything())
    expect(search.mock.calls[0][1]).toBeInstanceOf(AbortSignal)

    const first = await within(dialog).findByRole('option', { name: /订单同步 定时任务/ })
    const second = within(dialog).getByRole('option', { name: /订单同步失败/ })
    expect(first).toHaveAttribute('aria-selected', 'true')
    expect(second).toHaveAttribute('aria-selected', 'false')
    expect(within(dialog).getByText('2 条结果')).toBeInTheDocument()
    expect(within(dialog).getByRole('group', { name: '登记项' })).toBeInTheDocument()
    expect(within(dialog).getByRole('group', { name: 'Activity' })).toBeInTheDocument()

    fireEvent.keyDown(input, { key: 'ArrowDown' })
    expect(second).toHaveAttribute('aria-selected', 'true')
    expect(first).toHaveAttribute('aria-selected', 'false')
    fireEvent.keyDown(input, { key: 'ArrowUp' })
    expect(first).toHaveAttribute('aria-selected', 'true')

    fireEvent.keyDown(input, { key: 'ArrowDown' })
    fireEvent.keyDown(input, { key: 'Enter' })
    expect(window.location.pathname).toBe('/activity')
    expect(screen.queryByRole('dialog', { name: '全局搜索' })).toBeNull()
    expect(within(screen.getByRole('navigation', { name: '面包屑' })).getByRole('heading', { level: 1, name: '全局活动' })).toBeInTheDocument()
  })

  it('点击结果可跳转到对应路由', async () => {
    const { port } = searchPort()
    renderApp(port)
    const { dialog, input } = openSearch()
    fireEvent.change(input, { target: { value: '订单' } })
    const first = await within(dialog).findByRole('option', { name: /订单同步 定时任务/ })
    fireEvent.click(first)
    expect(window.location.pathname).toBe('/tasks/t1')
    expect(screen.queryByRole('dialog', { name: '全局搜索' })).toBeNull()
    expect(within(screen.getByRole('navigation', { name: '面包屑' })).getByRole('heading', { level: 1, name: '订单同步' })).toBeInTheDocument()
  })

  it('输入变化会取消上一次搜索请求，且新查询只展示新结果', async () => {
    const signals: AbortSignal[] = []
    const search = vi.fn((query: string, signal?: AbortSignal): Promise<ShellSearchResponse> => {
      signals.push(signal as AbortSignal)
      if (signals.length === 1) return new Promise<ShellSearchResponse>(() => {})
      return Promise.resolve({ query, results: [] })
    })
    renderApp(basePort({ search }))
    const { dialog, input } = openSearch()

    fireEvent.change(input, { target: { value: '订' } })
    await waitFor(() => expect(search).toHaveBeenCalledTimes(1), { timeout: 2000 })
    expect(signals[0].aborted).toBe(false)

    fireEvent.change(input, { target: { value: '订单号不存在' } })
    await waitFor(() => expect(search).toHaveBeenCalledTimes(2), { timeout: 2000 })
    expect(signals[0].aborted).toBe(true)
    expect(await within(dialog).findByText('没有找到与“订单号不存在”匹配的结果')).toBeInTheDocument()
    expect(within(dialog).getByText('试试名称、ID 或别名的一部分。')).toBeInTheDocument()
  })

  it('结果被截断时给出提示', async () => {
    const search = vi.fn(async (query: string) => ({ query, results: SEARCH_RESULTS, truncated: true }))
    renderApp(basePort({ search }))
    const { dialog, input } = openSearch()
    fireEvent.change(input, { target: { value: '订单' } })
    await within(dialog).findByRole('option', { name: /订单同步 定时任务/ })
    expect(within(dialog).getByText('结果较多，仅显示前 2 条，请输入更具体的关键词。')).toBeInTheDocument()
  })

  it('搜索失败时显示原因，重试可恢复', async () => {
    const search = vi
      .fn()
      .mockRejectedValueOnce(new Error('索引不可用'))
      .mockResolvedValueOnce({ query: '订单', results: SEARCH_RESULTS })
    renderApp(basePort({ search }))
    const { dialog, input } = openSearch()
    fireEvent.change(input, { target: { value: '订单' } })
    expect(await within(dialog).findByText('搜索失败：索引不可用')).toBeInTheDocument()
    fireEvent.click(within(dialog).getByRole('button', { name: '重试' }))
    expect(await within(dialog).findByRole('option', { name: /订单同步 定时任务/ })).toBeInTheDocument()
    expect(search).toHaveBeenCalledTimes(2)
  })
})

describe('通知中心', () => {
  function notificationsPort(initial = notificationSnapshot([
    notificationItem('n1', { title: '备份完成', body: '每日备份已完成', targetPath: '/activity' }),
    notificationItem('n2', { title: '磁盘空间不足', level: 'warning', read: true }),
    notificationItem('n3', { title: '任务失败', level: 'error' }),
  ])) {
    const afterAll = notificationSnapshot(initial.items.map((item) => ({ ...item, read: true })))
    const loadNotifications = vi.fn(async () => initial)
    const markNotificationsRead = vi.fn(async (ids: readonly string[]) =>
      notificationSnapshot(
        initial.items.map((item) => (ids.includes(item.id) ? { ...item, read: true } : item)),
      ),
    )
    const markAllNotificationsRead = vi.fn(async () => afterAll)
    return { initial, afterAll, loadNotifications, markNotificationsRead, markAllNotificationsRead }
  }

  it('工具栏按钮显示未读数量，弹层列出通知、未读标记与原始时间', async () => {
    mockMatchMedia({ dark: false })
    const { loadNotifications, markNotificationsRead, markAllNotificationsRead } = notificationsPort()
    renderApp(basePort({ loadNotifications, markNotificationsRead, markAllNotificationsRead }))

    const trigger = await screen.findByRole('button', { name: '通知中心，2 条未读' })
    expect(trigger.querySelector('[data-unread-badge]')).toHaveTextContent('2')
    expect(trigger).toHaveAttribute('aria-haspopup', 'dialog')

    fireEvent.click(trigger)
    const dialog = screen.getByRole('dialog', { name: '通知中心' })
    expect(within(dialog).getByText('2 条未读')).toBeInTheDocument()

    const unreadItem = within(dialog).getByRole('button', { name: /备份完成/ })
    expect(within(unreadItem).getByText('未读')).toBeInTheDocument()
    expect(within(unreadItem).getByText('每日备份已完成')).toBeInTheDocument()
    const time = unreadItem.querySelector('time')
    expect(time).not.toBeNull()
    expect(time).toHaveAttribute('title', '2026-12-26T01:02:03.000Z')
    expect(time).toHaveAttribute('dateTime', '2026-12-26T01:02:03.000Z')

    const readItem = within(dialog).getByRole('button', { name: /磁盘空间不足/ })
    expect(within(readItem).queryByText('未读')).toBeNull()
    expect(within(dialog).getByText('警告')).toBeInTheDocument()
    expect(within(dialog).getByText('错误')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '全部标为已读' })).toBeEnabled()
    expect(within(dialog).getByRole('button', { name: '查看全部活动' })).toBeInTheDocument()
  })

  it('“全部标为已读”调用真实端口，成功后清空未读徽标', async () => {
    const { loadNotifications, markNotificationsRead, markAllNotificationsRead } = notificationsPort()
    renderApp(basePort({ loadNotifications, markNotificationsRead, markAllNotificationsRead }))
    const trigger = await screen.findByRole('button', { name: '通知中心，2 条未读' })
    fireEvent.click(trigger)
    const dialog = screen.getByRole('dialog', { name: '通知中心' })

    fireEvent.click(within(dialog).getByRole('button', { name: '全部标为已读' }))
    await waitFor(() => expect(markAllNotificationsRead).toHaveBeenCalledTimes(1))
    expect(markNotificationsRead).not.toHaveBeenCalled()
    await waitFor(() => expect(trigger).toHaveAttribute('aria-label', '通知中心，没有未读通知'))
    expect(trigger.querySelector('[data-unread-badge]')).toBeNull()
    expect(within(dialog).getByText('没有未读通知')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '全部标为已读' })).toBeDisabled()
  })

  it('缺少 markAllNotificationsRead 时退回到逐条标记未读通知', async () => {
    const { loadNotifications, markNotificationsRead } = notificationsPort()
    renderApp(basePort({ loadNotifications, markNotificationsRead }))
    const trigger = await screen.findByRole('button', { name: '通知中心，2 条未读' })
    fireEvent.click(trigger)
    const dialog = screen.getByRole('dialog', { name: '通知中心' })
    fireEvent.click(within(dialog).getByRole('button', { name: '全部标为已读' }))
    await waitFor(() => expect(markNotificationsRead).toHaveBeenCalledWith(['n1', 'n3']))
    await waitFor(() => expect(trigger).toHaveAttribute('aria-label', '通知中心，没有未读通知'))
  })

  it('点击未读通知会标记已读并跳转到目标路由，同时关闭弹层', async () => {
    const { loadNotifications, markNotificationsRead } = notificationsPort()
    renderApp(basePort({ loadNotifications, markNotificationsRead }))
    const trigger = await screen.findByRole('button', { name: '通知中心，2 条未读' })
    fireEvent.click(trigger)
    const dialog = screen.getByRole('dialog', { name: '通知中心' })
    fireEvent.click(within(dialog).getByRole('button', { name: /备份完成/ }))
    await waitFor(() => expect(markNotificationsRead).toHaveBeenCalledWith(['n1']))
    expect(window.location.pathname).toBe('/activity')
    expect(screen.queryByRole('dialog', { name: '通知中心' })).toBeNull()
    expect(await screen.findByRole('button', { name: '通知中心，1 条未读' })).toBeInTheDocument()
  })

  it('标记已读失败时在弹层内报告错误，不改变未读数量', async () => {
    const loadNotifications = vi.fn(async () =>
      notificationSnapshot([
        notificationItem('n1', { title: '备份完成' }),
        notificationItem('n2', { title: '任务失败', level: 'error' }),
      ]),
    )
    const markAllNotificationsRead = vi.fn(async () => {
      throw new Error('写入失败')
    })
    renderApp(basePort({ loadNotifications, markAllNotificationsRead, markNotificationsRead: vi.fn() }))
    const trigger = await screen.findByRole('button', { name: '通知中心，2 条未读' })
    fireEvent.click(trigger)
    const dialog = screen.getByRole('dialog', { name: '通知中心' })
    fireEvent.click(within(dialog).getByRole('button', { name: '全部标为已读' }))

    expect(await within(dialog).findByRole('alert')).toHaveTextContent('标记已读失败：写入失败')
    expect(within(dialog).getByText('2 条未读')).toBeInTheDocument()
    expect(trigger).toHaveAttribute('aria-label', '通知中心，2 条未读')
  })

  it('未接入通知接口时显示明确空态', async () => {
    renderApp(basePort())
    const trigger = screen.getByRole('button', { name: '通知中心' })
    expect(trigger.querySelector('[data-unread-badge]')).toBeNull()
    fireEvent.click(trigger)
    const dialog = screen.getByRole('dialog', { name: '通知中心' })
    expect(within(dialog).getByText('通知中心尚未接入')).toBeInTheDocument()
    expect(within(dialog).queryByRole('button', { name: '全部标为已读' })).toBeNull()
  })

  it('没有通知时显示空态，不出现未读徽标', async () => {
    const loadNotifications = vi.fn(async () => notificationSnapshot([]))
    renderApp(basePort({ loadNotifications }))
    const trigger = await screen.findByRole('button', { name: '通知中心，没有未读通知' })
    expect(trigger.querySelector('[data-unread-badge]')).toBeNull()
    fireEvent.click(trigger)
    const dialog = screen.getByRole('dialog', { name: '通知中心' })
    expect(within(dialog).getByText('当前没有通知')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: '全部标为已读' })).toBeDisabled()
  })

  it('通知加载失败时显示原因与重试，重试后恢复列表', async () => {
    const loadNotifications = vi
      .fn()
      .mockRejectedValueOnce(new Error('连接超时'))
      .mockResolvedValueOnce(notificationSnapshot([notificationItem('n1', { title: '备份完成' })]))
    renderApp(basePort({ loadNotifications }))
    const trigger = screen.getByRole('button', { name: '通知中心' })
    fireEvent.click(trigger)
    const dialog = screen.getByRole('dialog', { name: '通知中心' })
    expect(await within(dialog).findByText('通知加载失败：连接超时')).toBeInTheDocument()
    fireEvent.click(within(dialog).getByRole('button', { name: '重试' }))
    expect(await within(dialog).findByRole('button', { name: /备份完成/ })).toBeInTheDocument()
    await waitFor(() => expect(trigger).toHaveAttribute('aria-label', '通知中心，1 条未读'))
  })

  it('刷新按钮重新读取通知；Escape 与点击外部均可关闭并归还焦点', async () => {
    const loadNotifications = vi
      .fn()
      .mockResolvedValueOnce(notificationSnapshot([notificationItem('n1', { title: '旧通知' })]))
      .mockResolvedValue(notificationSnapshot([notificationItem('n2', { title: '新通知' })]))
    renderApp(basePort({ loadNotifications }))
    const trigger = await screen.findByRole('button', { name: '通知中心，1 条未读' })
    fireEvent.click(trigger)
    let dialog = screen.getByRole('dialog', { name: '通知中心' })
    expect(within(dialog).getByRole('button', { name: /旧通知/ })).toBeInTheDocument()

    fireEvent.click(within(dialog).getByRole('button', { name: '重新加载通知' }))
    await waitFor(() => expect(loadNotifications).toHaveBeenCalledTimes(2))
    expect(await within(dialog).findByRole('button', { name: /新通知/ })).toBeInTheDocument()

    fireEvent.keyDown(dialog, { key: 'Escape' })
    expect(screen.queryByRole('dialog', { name: '通知中心' })).toBeNull()
    expect(trigger).toHaveFocus()

    fireEvent.click(trigger)
    dialog = screen.getByRole('dialog', { name: '通知中心' })
    fireEvent.mouseDown(document.body)
    expect(screen.queryByRole('dialog', { name: '通知中心' })).toBeNull()
  })

  it('“查看全部活动”跳转全局活动并关闭弹层', async () => {
    const { loadNotifications, markNotificationsRead, markAllNotificationsRead } = notificationsPort()
    renderApp(basePort({ loadNotifications, markNotificationsRead, markAllNotificationsRead }))
    await screen.findByRole('button', { name: '通知中心，2 条未读' })
    fireEvent.click(screen.getByRole('button', { name: '通知中心，2 条未读' }))
    fireEvent.click(screen.getByRole('button', { name: '查看全部活动' }))
    expect(window.location.pathname).toBe('/activity')
    expect(screen.queryByRole('dialog', { name: '通知中心' })).toBeNull()
  })
})

describe('外观快捷入口', () => {
  it('弹层锚定工具栏按钮，aria-expanded 同步，点击外部关闭', async () => {
    mockMatchMedia({ dark: false })
    renderApp(basePort())
    const trigger = screen.getByRole('button', { name: /切换主题与密度/ })
    expect(trigger).toHaveAttribute('aria-expanded', 'false')
    fireEvent.click(trigger)
    expect(trigger).toHaveAttribute('aria-expanded', 'true')
    expect(screen.getByRole('dialog', { name: '外观与主题设置' })).toBeInTheDocument()

    fireEvent.mouseDown(document.body)
    expect(screen.queryByRole('dialog', { name: '外观与主题设置' })).toBeNull()
    expect(trigger).toHaveAttribute('aria-expanded', 'false')
  })

  it('在弹层中切换密度会更新根属性并调用保存接口', async () => {
    mockMatchMedia({ dark: false })
    const updateAppearance = vi.fn(async () => {
      throw new Error('不应调用')
    })
    renderApp(basePort({ updateAppearance }))
    fireEvent.click(screen.getByRole('button', { name: /切换主题与密度/ }))
    const popover = screen.getByRole('dialog', { name: '外观与主题设置' })
    await act(async () => {
      fireEvent.click(within(popover).getByRole('radio', { name: /紧凑/ }))
    })
    await waitFor(() => expect(updateAppearance).toHaveBeenCalledWith({ density: 'compact' }))
    // 后端拒绝后回滚到标准密度
    await waitFor(() => expect(document.documentElement.getAttribute('data-density')).toBe('comfortable'))
    expect(await within(popover).findByText('外观设置保存失败：不应调用')).toBeInTheDocument()
  })
})
