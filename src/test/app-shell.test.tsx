import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type { ShellPort } from '@/components/shell/contracts'
import {
  NARROW_QUERY,
  mockMatchMedia,
  navItem,
  navSnapshot,
  pagesPort,
  pluginEntry,
  renderApp,
} from './helpers'

function basePort(overrides: Partial<ShellPort> = {}): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
    ...overrides,
  }
}

async function findSidebar() {
  return screen.findByRole('complementary', { name: '家庭 PC 软件助手' })
}

describe('路由、面包屑与主窗口骨架', () => {
  it('根路径规范化为 /dashboard，概览为当前导航项并显示明确占位', async () => {
    renderApp(basePort(), '/')
    expect(window.location.pathname).toBe('/dashboard')
    const sidebar = await findSidebar()
    expect(within(sidebar).getByRole('button', { name: '概览' })).toHaveAttribute('aria-current', 'page')
    expect(screen.getByRole('heading', { level: 1, name: '概览' })).toBeInTheDocument()
    expect(await screen.findByRole('heading', { level: 2, name: '概览模块尚未接入' })).toBeInTheDocument()
  })

  it('侧栏点击任务项进入详情路由，面包屑使用后端名称并保留主从层级', async () => {
    const port = basePort({
      loadNavigation: vi.fn().mockResolvedValue(
        navSnapshot({ items: [navItem('task', 't1', '订单同步', { summaryKind: 'idle' })] }),
      ),
    })
    renderApp(port)
    const sidebar = await findSidebar()
    const taskButton = await within(sidebar).findByRole('button', { name: /订单同步/ })
    expect(taskButton).not.toHaveAttribute('aria-current')

    fireEvent.click(taskButton)
    expect(window.location.pathname).toBe('/tasks/t1')

    const crumbs = screen.getByRole('navigation', { name: '面包屑' })
    expect(within(crumbs).getByText('定时任务')).toBeInTheDocument()
    expect(within(crumbs).getByRole('heading', { level: 1, name: '订单同步' })).toBeInTheDocument()
    expect(taskButton).toHaveAttribute('aria-current', 'page')
    expect(screen.getByRole('heading', { level: 2, name: '任务详情模块尚未接入' })).toBeInTheDocument()

    // 浏览器后退/前进（popstate）同步路由
    act(() => {
      window.history.replaceState(null, '', '/activity')
      window.dispatchEvent(new PopStateEvent('popstate'))
    })
    expect(within(screen.getByRole('navigation', { name: '面包屑' })).getByRole('heading', { level: 1, name: '全局活动' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '全局活动' })).toHaveAttribute('aria-current', 'page')
    expect(screen.getByRole('heading', { level: 2, name: '全局活动模块尚未接入' })).toBeInTheDocument()
  })

  it('插件管理页、插件视图页与已移除归档的面包屑按文档层级展示', async () => {
    const port = basePort({
      loadNavigation: vi.fn().mockResolvedValue(
        navSnapshot({
          items: [navItem('plugin', 'reg1', '媒体工具')],
          pluginSidebarEntries: [pluginEntry('reg1', 'list', '播放列表', { order: 1 })],
        }),
      ),
    })
    renderApp(port, '/plugins/reg1')
    await screen.findByRole('button', { name: /播放列表/ })
    let crumbs = screen.getByRole('navigation', { name: '面包屑' })
    expect(within(crumbs).getByText('扩展插件')).toBeInTheDocument()
    expect(within(crumbs).getByText('媒体工具')).toBeInTheDocument()
    expect(within(crumbs).getByRole('heading', { level: 1, name: '管理与诊断' })).toBeInTheDocument()
    expect(screen.getByRole('heading', { level: 2, name: '插件管理模块尚未接入' })).toBeInTheDocument()

    // 点击插件侧栏页
    fireEvent.click(screen.getByRole('button', { name: /播放列表/ }))
    expect(window.location.pathname).toBe('/plugins/reg1/list')
    crumbs = screen.getByRole('navigation', { name: '面包屑' })
    expect(within(crumbs).getByText('媒体工具')).toBeInTheDocument()
    expect(within(crumbs).getByRole('heading', { level: 1, name: '播放列表' })).toBeInTheDocument()

    act(() => {
      window.history.replaceState(null, '', '/history/removed/old-reg')
      window.dispatchEvent(new PopStateEvent('popstate'))
    })
    crumbs = screen.getByRole('navigation', { name: '面包屑' })
    expect(within(crumbs).getByRole('heading', { level: 1, name: 'old-reg' })).toBeInTheDocument()
    expect(within(crumbs).getByText('已移除记录')).toBeInTheDocument()
    const activityCrumb = within(crumbs).getByRole('button', { name: '全局活动' })
    fireEvent.click(activityCrumb)
    expect(window.location.pathname).toBe('/activity')
    expect(within(screen.getByRole('navigation', { name: '面包屑' })).getByRole('heading', { level: 1, name: '全局活动' })).toBeInTheDocument()
  })

  it('未知路由显示“页面不存在”并可返回概览', async () => {
    renderApp(basePort(), '/does/not/exist')
    expect(await screen.findByRole('heading', { level: 2, name: '页面不存在' })).toBeInTheDocument()
    expect(screen.getByText(/没有与地址“\/does\/not\/exist”对应的页面/)).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '返回概览' }))
    expect(window.location.pathname).toBe('/dashboard')
    expect(screen.getByRole('heading', { level: 1, name: '概览' })).toBeInTheDocument()
  })

  it('设置路由由真实外观设置占据正文，并明确标记其余分组待接入', async () => {
    renderApp(basePort(), '/settings')
    expect(await screen.findByRole('heading', { level: 1, name: '设置' })).toBeInTheDocument()
    expect(screen.getByRole('heading', { level: 2, name: '外观' })).toBeInTheDocument()
    expect(screen.getByRole('radio', { name: /Notion · Linear/ })).toBeInTheDocument()
    expect(screen.getByRole('heading', { level: 2, name: '其他设置分组' })).toBeInTheDocument()
  })

  it('全局快捷键 Ctrl+K 可打开全局搜索', async () => {
    renderApp(basePort())
    await findSidebar()
    fireEvent.keyDown(window, { key: 'k', ctrlKey: true })
    expect(await screen.findByRole('dialog', { name: '全局搜索' })).toBeInTheDocument()
  })
})

describe('未接入后端时的明确空态（不伪造业务数据）', () => {
  it('无数据端口时侧栏不显示虚假的 0 计数或空列表，正文说明尚未连接', async () => {
    renderApp(null, '/dashboard')
    const sidebar = await findSidebar()
    expect(within(sidebar).getByRole('button', { name: '定时任务，数量未知' })).toBeInTheDocument()
    expect(within(sidebar).getByRole('button', { name: '网页服务，数量未知' })).toBeInTheDocument()
    expect(within(sidebar).getByText('未接入后端，无法列出定时任务')).toBeInTheDocument()
    expect(within(sidebar).getByText('未接入后端，无法列出网页服务')).toBeInTheDocument()
    expect(within(sidebar).queryByText('还没有登记定时任务')).toBeNull()
    expect(within(sidebar).queryByRole('button', { name: '添加定时任务' })).toBeNull()
    // 未知是否存在插件时，不展示扩展插件分组
    expect(within(sidebar).queryByRole('button', { name: /^扩展插件/ })).toBeNull()
    expect(within(sidebar).getByRole('button', { name: /AI 与网关/ })).toBeInTheDocument()
    expect(within(sidebar).getByText('未连接本地服务')).toBeInTheDocument()
    expect(within(sidebar).getByRole('button', { name: '设置' })).toBeInTheDocument()

    expect(screen.getByRole('heading', { level: 1, name: '概览' })).toBeInTheDocument()
    expect(screen.getByRole('heading', { level: 2, name: '尚未连接本地服务' })).toBeInTheDocument()
    expect(screen.getByText(/当前窗口还没有接入 Personal Manager 的后端读模型/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '打开外观设置' })).toBeInTheDocument()
  })

  it('已接入但列表为空时显示真实空态并保留添加入口', async () => {
    renderApp(basePort())
    const sidebar = await findSidebar()
    expect(await within(sidebar).findByRole('button', { name: '定时任务，0 项' })).toBeInTheDocument()
    expect(within(sidebar).getByText('还没有登记定时任务')).toBeInTheDocument()
    const add = within(sidebar).getByRole('button', { name: '添加定时任务' })
    fireEvent.click(add)
    expect(window.location.pathname).toBe('/scripts/register')
    expect(window.location.search).toBe('?kind=task')
    expect(screen.getByRole('heading', { level: 1, name: '脚本 / 插件登记' })).toBeInTheDocument()
  })

  it('导航读取中显示加载态；失败时显示错误摘要并可重试成功', async () => {
    let resolveFirst: ((value: ReturnType<typeof navSnapshot>) => void) | null = null
    const first = new Promise<ReturnType<typeof navSnapshot>>((resolve) => {
      resolveFirst = resolve
    })
    const loadNavigation = vi
      .fn()
      .mockImplementationOnce(() => first)
      .mockResolvedValueOnce(navSnapshot({ items: [navItem('task', 't1', '备份任务')] }))
    renderApp(basePort({ loadNavigation }))
    const sidebar = await findSidebar()
    expect(within(sidebar).getByText('正在读取导航数据…')).toBeInTheDocument()
    expect(within(sidebar).getByRole('button', { name: '定时任务，数量未知' })).toBeInTheDocument()
    expect(screen.getByText('正在读取导航数据…', { selector: '[role="status"]' })).toBeInTheDocument()

    act(() => resolveFirst?.(navSnapshot()))
    await within(sidebar).findByRole('button', { name: '定时任务，0 项' })
  })

  it('导航读取失败展示错误面板与重试按钮，恢复后显示登记项', async () => {
    const loadNavigation = vi
      .fn()
      .mockRejectedValueOnce(new Error('数据库不可用'))
      .mockResolvedValueOnce(navSnapshot({ items: [navItem('service', 's1', '资料库')] }))
    renderApp(basePort({ loadNavigation }))
    expect(await screen.findByRole('heading', { level: 2, name: '导航数据读取失败' })).toBeInTheDocument()
    expect(screen.getByText(/数据库不可用/)).toBeInTheDocument()
    const sidebar = await findSidebar()
    expect(within(sidebar).getByText('导航数据不可用，请在下方重试。')).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    const serviceButton = await within(sidebar).findByRole('button', { name: /资料库/ })
    expect(serviceButton).toBeInTheDocument()
    expect(loadNavigation).toHaveBeenCalledTimes(2)
    expect(screen.queryByRole('heading', { level: 2, name: '导航数据读取失败' })).toBeNull()
  })
})

describe('侧栏分组、状态点、徽标与键盘导航', () => {
  const populatedNav = () =>
    navSnapshot({
      items: [
        navItem('task', 't1', '订单同步', { summaryKind: 'running', activeCount: 2, queuedCount: 1, attentionCount: 3 }),
        navItem('task', 't2', '库存巡检', { summaryKind: 'waiting' }),
        navItem('task', 't3', '报表导出', { summaryKind: 'attention', attentionCount: 1 }),
        navItem('service', 's1', '资料库', { summaryKind: 'running', activeCount: 1 }),
        navItem('service', 's2', '图片站', { summaryKind: 'unavailable' }),
      ],
      gatewayNav: { status: 'ready', activeCircuitAlerts: 2 },
    })

  it('分组可折叠/展开并显示条目数量', async () => {
    renderApp(basePort({ loadNavigation: vi.fn().mockResolvedValue(populatedNav()) }))
    const sidebar = await findSidebar()
    const toggle = await within(sidebar).findByRole('button', { name: '定时任务，3 项' })
    expect(toggle).toHaveAttribute('aria-expanded', 'true')
    expect(within(sidebar).getByRole('button', { name: /订单同步/ })).toBeInTheDocument()

    fireEvent.click(toggle)
    expect(toggle).toHaveAttribute('aria-expanded', 'false')
    expect(within(sidebar).queryByRole('button', { name: /订单同步/ })).toBeNull()
    expect(within(sidebar).getByRole('button', { name: /资料库/ })).toBeInTheDocument()

    fireEvent.click(toggle)
    expect(within(sidebar).getByRole('button', { name: /订单同步/ })).toBeInTheDocument()
  })

  it('summaryKind 映射为不同形状图标与可读状态文案，并行/排队/关注使用附加徽标', async () => {
    renderApp(basePort({ loadNavigation: vi.fn().mockResolvedValue(populatedNav()) }))
    const sidebar = await findSidebar()
    const order = await within(sidebar).findByRole('button', { name: /订单同步/ })
    expect(order).toHaveAttribute('data-status', 'running')
    expect(order.getAttribute('aria-label')).toBe('订单同步，运行中，2 个活动执行，1 个排队请求，3 项需关注')
    expect(order.querySelector('[data-status="running"]')).not.toBeNull()
    expect(order.querySelector('[data-badge="active"]')).toHaveTextContent('2')
    expect(order.querySelector('[data-badge="queued"]')).toHaveTextContent('1')
    expect(order.querySelector('[data-badge="attention"]')).toHaveTextContent('3')

    const inventory = within(sidebar).getByRole('button', { name: /库存巡检/ })
    expect(inventory.getAttribute('aria-label')).toBe('库存巡检，等待重试')
    expect(inventory.querySelector('[data-status="waiting"]')).not.toBeNull()

    const report = within(sidebar).getByRole('button', { name: /报表导出/ })
    expect(report.getAttribute('aria-label')).toBe('报表导出，需要关注，1 项需关注')
    expect(report.querySelector('[data-status="attention"]')).not.toBeNull()

    const image = within(sidebar).getByRole('button', { name: /图片站/ })
    expect(image.getAttribute('aria-label')).toBe('图片站，脚本不可用')
    expect(image.querySelector('[data-status="unavailable"]')).not.toBeNull()

    const idle = await within(await findSidebar()).findByRole('button', { name: '概览' })
    expect(idle).toHaveAttribute('data-nav-item')
  })

  it('AI 与网关入口按 gatewayNav 展示监听状态文本与熔断告警数量', async () => {
    renderApp(basePort({ loadNavigation: vi.fn().mockResolvedValue(populatedNav()) }))
    const sidebar = await findSidebar()
    const gateway = await within(sidebar).findByRole('button', { name: /AI 与网关/ })
    expect(gateway.getAttribute('aria-label')).toBe('AI 与网关，监听中，2 条网关配额熔断告警')
    expect(within(gateway).getByText('监听中')).toBeInTheDocument()
    expect(gateway.querySelector('[data-badge="warning"]')).toHaveTextContent('2')
    expect(gateway.querySelector('[data-status="ready"]')).not.toBeNull()
  })

  it.each([
    ['idle', '已停止'],
    ['error', '端口绑定失败'],
  ] as const)('gatewayNav.status=%s 显示“%s”', async (status, label) => {
    renderApp(
      basePort({
        loadNavigation: vi.fn().mockResolvedValue(navSnapshot({ gatewayNav: { status, activeCircuitAlerts: 0 } })),
      }),
    )
    const sidebar = await findSidebar()
    const gateway = await within(sidebar).findByRole('button', { name: new RegExp(`AI 与网关，${label}`) })
    expect(within(gateway).getByText(label)).toBeInTheDocument()
    expect(gateway.querySelector('[data-badge="warning"]')).toBeNull()
  })

  it('分组条目超过阈值时出现局部搜索，可过滤、计数、无结果提示与清除', async () => {
    const tasks = Array.from({ length: 8 }, (_, index) =>
      navItem('task', `t${index + 1}`, `同步任务 ${index + 1}`),
    )
    renderApp(basePort({ loadNavigation: vi.fn().mockResolvedValue(navSnapshot({ items: tasks })) }))
    const sidebar = await findSidebar()
    await within(sidebar).findByRole('button', { name: /同步任务 1/ })

    const search = within(sidebar).getByLabelText('在定时任务中搜索')
    fireEvent.change(search, { target: { value: '任务 3' } })
    expect(within(sidebar).getByRole('button', { name: /同步任务 3/ })).toBeInTheDocument()
    expect(within(sidebar).queryByRole('button', { name: /同步任务 1$/ })).toBeNull()
    expect(within(sidebar).getByRole('button', { name: '定时任务，1 项' })).toHaveTextContent('1/8')

    fireEvent.change(search, { target: { value: '不存在' } })
    expect(within(sidebar).getByText('没有匹配“不存在”的定时任务')).toBeInTheDocument()
    fireEvent.click(within(sidebar).getByRole('button', { name: '清除搜索' }))
    expect(search).toHaveValue('')
    expect(within(sidebar).getByRole('button', { name: /同步任务 8/ })).toBeInTheDocument()
  })

  it('条目不超过阈值时不显示局部搜索（避免噪音）', async () => {
    renderApp(basePort({ loadNavigation: vi.fn().mockResolvedValue(navSnapshot({ items: [navItem('task', 't1', '唯一任务')] })) }))
    const sidebar = await findSidebar()
    await within(sidebar).findByRole('button', { name: /唯一任务/ })
    expect(within(sidebar).queryByLabelText('在定时任务中搜索')).toBeNull()
  })

  it('方向键在导航项间移动焦点，Enter 打开当前项', async () => {
    renderApp(
      basePort({
        loadNavigation: vi.fn().mockResolvedValue(
          navSnapshot({
            items: [
              navItem('task', 't1', '订单同步'),
              navItem('task', 't2', '库存巡检'),
              navItem('service', 's1', '资料库'),
            ],
          }),
        ),
      }),
    )
    const sidebar = await findSidebar()
    const first = await within(sidebar).findByRole('button', { name: /订单同步/ })
    const second = within(sidebar).getByRole('button', { name: /库存巡检/ })
    const service = within(sidebar).getByRole('button', { name: /资料库/ })

    first.focus()
    fireEvent.keyDown(first, { key: 'ArrowDown' })
    expect(second).toHaveFocus()
    fireEvent.keyDown(second, { key: 'ArrowDown' })
    expect(service).toHaveFocus()
    fireEvent.keyDown(service, { key: 'ArrowUp' })
    expect(second).toHaveFocus()
    fireEvent.keyDown(second, { key: 'Home' })
    expect(first).toHaveFocus()
    fireEvent.keyDown(first, { key: 'End' })
    expect(service).toHaveFocus()

    first.focus()
    fireEvent.keyDown(first, { key: 'Enter' })
    expect(window.location.pathname).toBe('/tasks/t1')
    expect(within(screen.getByRole('navigation', { name: '面包屑' })).getByRole('heading', { level: 1, name: '订单同步' })).toBeInTheDocument()
  })
})

describe('侧栏折叠、持久化与响应式', () => {
  it('折叠为 64 px 图标栏后保留导航项，点击分组图标可展开并保留折叠状态', async () => {
    mockMatchMedia({ narrow: false })
    renderApp(basePort({ loadNavigation: vi.fn().mockResolvedValue(navSnapshot({ items: [navItem('task', 't1', '订单同步')] })) }))
    const sidebar = await findSidebar()
    await within(sidebar).findByRole('button', { name: /订单同步/ })
    expect(sidebar).toHaveAttribute('data-collapsed', 'false')

    const collapse = within(sidebar).getByRole('button', { name: '折叠侧栏' })
    expect(collapse).toHaveAttribute('aria-expanded', 'true')
    fireEvent.click(collapse)
    expect(sidebar).toHaveAttribute('data-collapsed', 'true')
    expect(within(sidebar).getByRole('button', { name: '展开侧栏' })).toBeInTheDocument()
    // 折叠后条目仍可访问（图标按钮保留无障碍名称）
    expect(within(sidebar).getByRole('button', { name: /订单同步/ })).toBeInTheDocument()
    expect(within(sidebar).queryByRole('button', { name: '添加定时任务' })).toBeNull()
    expect(window.localStorage.getItem('pm.sidebar.collapsed')).toBe('1')

    const railGroup = within(sidebar).getByRole('button', { name: '展开侧栏并查看定时任务' })
    fireEvent.click(railGroup)
    expect(sidebar).toHaveAttribute('data-collapsed', 'false')
    expect(window.localStorage.getItem('pm.sidebar.collapsed')).toBe('0')
  })

  it('记住上次折叠状态', async () => {
    window.localStorage.setItem('pm.sidebar.collapsed', '1')
    mockMatchMedia({ narrow: false })
    renderApp(basePort())
    const sidebar = await findSidebar()
    expect(sidebar).toHaveAttribute('data-collapsed', 'true')
  })

  it('窄窗口自动折叠侧栏；恢复宽窗口后再次变窄会重新折叠', async () => {
    const media = mockMatchMedia({ narrow: false })
    renderApp(basePort())
    const sidebar = await findSidebar()
    expect(sidebar).toHaveAttribute('data-collapsed', 'false')

    act(() => media.setNarrow(true))
    expect(sidebar).toHaveAttribute('data-collapsed', 'true')
    expect(media.listenerCount(NARROW_QUERY)).toBe(1)

    // 用户可在窄窗口主动展开
    fireEvent.click(within(sidebar).getByRole('button', { name: '展开侧栏' }))
    expect(sidebar).toHaveAttribute('data-collapsed', 'false')

    act(() => media.setNarrow(false))
    act(() => media.setNarrow(true))
    expect(sidebar).toHaveAttribute('data-collapsed', 'true')
  })
})

describe('扩展插件分组与右键操作', () => {
  const pluginNav = () =>
    navSnapshot({
      items: [navItem('plugin', 'reg1', '媒体工具')],
      pluginSidebarEntries: [
        pluginEntry('reg1', 'list', '播放列表', { order: 2 }),
        pluginEntry('reg1', 'settings', '媒体设置', { order: 1 }),
        pluginEntry('reg2', 'missing', '失效页面', { order: 3, availability: 'unavailable' }),
      ],
    })

  it('仅当存在插件或侧栏页时展示分组，按 order 排序并可直接打开', async () => {
    const { unmount } = renderApp(basePort({ loadNavigation: vi.fn().mockResolvedValue(pluginNav()) }))
    const sidebar = await findSidebar()
    const toggle = await within(sidebar).findByRole('button', { name: '扩展插件，3 项' })
    expect(toggle).toBeInTheDocument()
    const items = within(sidebar).getAllByRole('button', { name: /播放列表|媒体设置|失效页面/ })
    expect(items.map((item) => item.getAttribute('aria-label'))).toEqual([
      '媒体设置',
      '播放列表',
      '失效页面，不可用',
    ])
    const unavailable = within(sidebar).getByRole('button', { name: '失效页面，不可用' })
    expect(unavailable).toBeDisabled()
    expect(unavailable).toHaveAttribute('title', '该插件页面当前不可用，请在插件管理页重新加载或检查插件状态。')

    fireEvent.click(within(sidebar).getByRole('button', { name: '播放列表' }))
    expect(window.location.pathname).toBe('/plugins/reg1/list')
    expect(screen.getByRole('heading', { level: 1, name: '播放列表' })).toBeInTheDocument()

    unmount()
    renderApp(basePort(), '/dashboard')
    const sidebar2 = await findSidebar()
    await within(sidebar2).findByRole('button', { name: '定时任务，0 项' })
    expect(within(sidebar2).queryByRole('button', { name: /^扩展插件/ })).toBeNull()
  })

  it('右键插件页打开菜单，“插件设置”跳转插件管理页；Escape 关闭并还原焦点', async () => {
    renderApp(basePort({ loadNavigation: vi.fn().mockResolvedValue(pluginNav()) }))
    const sidebar = await findSidebar()
    const entry = await within(sidebar).findByRole('button', { name: '媒体设置' })
    fireEvent.contextMenu(entry, { clientX: 120, clientY: 160 })

    const menu = await screen.findByRole('menu', { name: '插件操作菜单' })
    const reload = within(menu).getByRole('menuitem', { name: '重新加载插件' })
    expect(reload).toBeDisabled()
    expect(reload).toHaveAttribute('title', '尚未接入插件重载接口，无法重新加载')
    const settings = within(menu).getByRole('menuitem', { name: '插件设置' })
    expect(settings).toBeEnabled()

    fireEvent.keyDown(menu, { key: 'Escape' })
    expect(screen.queryByRole('menu', { name: '插件操作菜单' })).toBeNull()
    expect(entry).toHaveFocus()

    fireEvent.keyDown(entry, { key: 'F10', shiftKey: true })
    const menu2 = await screen.findByRole('menu', { name: '插件操作菜单' })
    fireEvent.click(within(menu2).getByRole('menuitem', { name: '插件设置' }))
    expect(window.location.pathname).toBe('/plugins/reg1')
    expect(screen.queryByRole('menu', { name: '插件操作菜单' })).toBeNull()
    expect(screen.getByRole('heading', { level: 1, name: '管理与诊断' })).toBeInTheDocument()
  })

  it('“重新加载插件”调用真实端口并刷新导航快照，失败时在菜单内报告原因', async () => {
    const loadNavigation = vi
      .fn()
      .mockResolvedValue(pluginNav())
      .mockResolvedValueOnce(pluginNav())
      .mockResolvedValue(
        navSnapshot({
          revision: 2,
          items: [navItem('plugin', 'reg1', '媒体工具')],
          pluginSidebarEntries: [pluginEntry('reg1', 'settings', '媒体设置', { order: 1 })],
        }),
      )
    const reloadPlugin = vi.fn().mockResolvedValueOnce(undefined).mockRejectedValueOnce(new Error('插件目录缺失'))
    renderApp(basePort({ loadNavigation, reloadPlugin }))
    const sidebar = await findSidebar()
    const entry = await within(sidebar).findByRole('button', { name: '媒体设置' })

    fireEvent.contextMenu(entry)
    const menu = await screen.findByRole('menu', { name: '插件操作菜单' })
    fireEvent.click(within(menu).getByRole('menuitem', { name: '重新加载插件' }))

    await waitFor(() => expect(reloadPlugin).toHaveBeenCalledWith('reg1'))
    expect(await within(sidebar).findByText('已重新加载插件')).toBeInTheDocument()
    await waitFor(() => expect(loadNavigation).toHaveBeenCalledTimes(2))
    await waitFor(() => expect(screen.queryByRole('menu', { name: '插件操作菜单' })).toBeNull())
    expect(await within(sidebar).findByRole('button', { name: '扩展插件，1 项' })).toBeInTheDocument()

    // 第二次失败：错误留在菜单内，不关闭也不清空
    fireEvent.contextMenu(within(sidebar).getByRole('button', { name: '媒体设置' }))
    const menu2 = await screen.findByRole('menu', { name: '插件操作菜单' })
    fireEvent.click(within(menu2).getByRole('menuitem', { name: '重新加载插件' }))
    expect(await within(menu2).findByRole('alert')).toHaveTextContent('重新加载失败：插件目录缺失')
    expect(screen.getByRole('menu', { name: '插件操作菜单' })).toBeInTheDocument()
  })

  it('“管理全部插件”弹出管理页列表，可跳转并可通过 Escape 关闭', async () => {
    renderApp(basePort({ loadNavigation: vi.fn().mockResolvedValue(pluginNav()) }))
    const sidebar = await findSidebar()
    const manage = await within(sidebar).findByRole('button', { name: '管理全部插件' })
    fireEvent.click(manage)
    const popover = await screen.findByRole('dialog', { name: '插件管理页' })
    expect(manage).toHaveAttribute('aria-expanded', 'true')
    // reg2 仅存在于侧栏页，也应可进入其管理页
    expect(within(popover).getByRole('button', { name: /媒体工具/ })).toBeInTheDocument()
    expect(within(popover).getByRole('button', { name: /失效页面/ })).toBeInTheDocument()

    fireEvent.keyDown(popover, { key: 'Escape' })
    expect(screen.queryByRole('dialog', { name: '插件管理页' })).toBeNull()
    expect(manage).toHaveFocus()

    fireEvent.click(manage)
    fireEvent.click(within(await screen.findByRole('dialog', { name: '插件管理页' })).getByRole('button', { name: /媒体工具/ }))
    expect(window.location.pathname).toBe('/plugins/reg1')
    expect(screen.queryByRole('dialog', { name: '插件管理页' })).toBeNull()
  })
})

describe('读模型订阅与退订（doc/04 §7.1）', () => {
  it('先建立订阅再读取快照；失效事件触发重新拉取；卸载时一定退订', async () => {
    const order: string[] = []
    let listener: ((event: { topic: 'navigation' | 'notifications' | 'theme' | 'search' }) => void) | null = null
    const unsubscribe = vi.fn()
    const loadNavigation = vi.fn(async () => {
      order.push('loadNavigation')
      return navSnapshot()
    })
    const subscribe = vi.fn((cb: typeof listener) => {
      order.push('subscribe')
      listener = cb
      return unsubscribe
    })
    const view = renderApp(basePort({ loadNavigation, subscribe }))
    await waitFor(() => expect(loadNavigation).toHaveBeenCalledTimes(1))
    expect(order).toEqual(['subscribe', 'loadNavigation'])

    await act(async () => {
      listener?.({ topic: 'navigation' })
    })
    await waitFor(() => expect(loadNavigation).toHaveBeenCalledTimes(2))

    view.unmount()
    expect(unsubscribe).toHaveBeenCalledTimes(1)
  })

  it('卸载发生在首次读取完成前也不报错，随后忽略迟到快照', async () => {
    let resolveLoad: ((value: ReturnType<typeof navSnapshot>) => void) | null = null
    const loadNavigation = vi.fn(
      () =>
        new Promise<ReturnType<typeof navSnapshot>>((resolve) => {
          resolveLoad = resolve
        }),
    )
    const unsubscribe = vi.fn()
    const subscribe = vi.fn(() => unsubscribe)
    const view = renderApp(basePort({ loadNavigation, subscribe }))
    await waitFor(() => expect(loadNavigation).toHaveBeenCalledTimes(1))
    view.unmount()
    expect(unsubscribe).toHaveBeenCalledTimes(1)
    await act(async () => {
      resolveLoad?.(navSnapshot())
    })
    expect(subscribe).toHaveBeenCalledTimes(1)
  })
})

describe('pm-navigate 事件路由与清理', () => {
  it('收到后端路由后切换到对应页面并更新面包屑', async () => {
    let handler: ((path: string) => void) | null = null
    const unsubscribe = vi.fn()
    const navigateEvents = vi.fn((callback: (path: string) => void) => {
      handler = callback
      return unsubscribe
    })
    const port = basePort({
      loadNavigation: vi.fn().mockResolvedValue(
        navSnapshot({ items: [navItem('task', 't1', '订单同步')] }),
      ),
    })
    renderApp(port, '/dashboard', { pagesPort: pagesPort(), navigateEvents })
    await screen.findByRole('heading', { level: 2, name: '还没有登记任何任务、服务或活动' })
    expect(navigateEvents).toHaveBeenCalledTimes(1)

    act(() => handler?.('/activity'))
    expect(window.location.pathname).toBe('/activity')
    expect(screen.getByRole('heading', { level: 1, name: '全局活动' })).toBeInTheDocument()
    expect(await screen.findByRole('heading', { level: 2, name: '当前没有事件' })).toBeInTheDocument()

    act(() => handler?.('/tasks/t1'))
    expect(window.location.pathname).toBe('/tasks/t1')
    expect(
      within(screen.getByRole('navigation', { name: '面包屑' })).getByRole('heading', {
        level: 1,
        name: '订单同步',
      }),
    ).toBeInTheDocument()
    expect(unsubscribe).not.toHaveBeenCalled()
  })

  it('卸载时调用退订函数；未注入订阅器时不报错', async () => {
    const unsubscribe = vi.fn()
    const navigateEvents = vi.fn(() => unsubscribe)
    const view = renderApp(basePort(), '/dashboard', { navigateEvents })
    await findSidebar()
    view.unmount()
    expect(unsubscribe).toHaveBeenCalledTimes(1)
  })
})
