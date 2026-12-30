import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

const openUrlMock = vi.hoisted(() => vi.fn())

// opener 插件必须 mock：jsdom 没有 Tauri 桥，openUrl 会走 invoke 失败。
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: openUrlMock }))

import type { ShellPort } from '@/components/shell/contracts'
import {
  SAMPLE_TIME,
  navSnapshot,
  pagesPort,
  renderApp,
  serviceActionSnapshot,
  serviceDetail,
  serviceSession,
  serviceSessionHistoryItem,
  serviceSessionHistoryPage,
} from './helpers'

function basePort(overrides: Partial<ShellPort> = {}): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
    ...overrides,
  }
}

function renderService(port: ReturnType<typeof pagesPort>, path = '/services/s1') {
  const view = renderApp(basePort(), path, { pagesPort: port })
  const header = () => view.container.querySelector('header.pm-page__header') as HTMLElement
  return { ...view, header }
}

const readyActions = [
  { action: 'start', allowed: false, reason: 'service is already running' },
  { action: 'stop', allowed: true },
  { action: 'restart', allowed: true },
]

beforeEach(() => {
  openUrlMock.mockReset()
  openUrlMock.mockResolvedValue(undefined)
})

describe('4.4 服务详情页', () => {
  it('停止状态下禁用停止/重启并说明原因；页头展示状态、策略摘要与未接入说明', async () => {
    const port = pagesPort()
    renderService(port)

    expect(await screen.findByRole('button', { name: '启动' })).toBeEnabled()
    expect(within(screen.getByRole('main')).getByText('已停止')).toBeInTheDocument()
    expect(screen.getByText('当前未运行')).toBeInTheDocument()
    expect(screen.getByText('服务尚未就绪，暂无访问地址。')).toBeInTheDocument()
    expect(screen.getByText('随客户端启动：否')).toBeInTheDocument()
    expect(screen.getByText('自动重启：已开启')).toBeInTheDocument()

    const stop = screen.getByRole('button', { name: '停止' })
    expect(stop).toBeDisabled()
    expect(stop).toHaveAccessibleDescription('服务当前未运行')
    expect(stop).toHaveAttribute('title', '服务当前未运行')
    const restart = screen.getByRole('button', { name: '重新启动' })
    expect(restart).toBeDisabled()
    expect(restart).toHaveAccessibleDescription('服务当前未运行')

    expect(screen.getByText('当前没有活动会话。')).toBeInTheDocument()
    expect(await screen.findByText('还没有历史会话。')).toBeInTheDocument()
    expect(
      screen.getByText('在上方当前会话或历史会话中选择“查看日志”，即可查看该会话的日志。'),
    ).toBeInTheDocument()
    expect(screen.getByRole('heading', { level: 2, name: '策略' })).toBeInTheDocument()
    expect((screen.getByLabelText('重启退避（秒）') as HTMLInputElement).value).toBe('1, 2, 4')
    expect(screen.getByText(/AI 网关访问策略编辑、取消自动恢复/)).toBeInTheDocument()
    expect(port.getServiceDetail).toHaveBeenCalledWith('s1')
  })

  it('运行中的服务展示地址、打开/复制、会话与时长、就绪地址列表', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    const port = pagesPort({
      getServiceDetail: vi.fn().mockResolvedValue(
        serviceDetail({
          state: 'ready',
          summaryKind: 'running',
          readyUrl: 'http://127.0.0.1:8080/',
          readyMessage: '服务已监听端口',
          readyLinks: [
            { label: '管理后台', url: 'http://127.0.0.1:8080/admin' },
            { label: '健康检查', url: 'http://127.0.0.1:8080/health' },
          ],
          currentSession: serviceSession({ readyMessage: '服务已监听端口' }),
          allowedActions: readyActions,
        }),
      ),
    })
    renderService(port)

    expect(await screen.findByText('已就绪')).toBeInTheDocument()
    // 时长随墙钟增长（h:mm:ss / mm:ss 均可），用 \d+ 兼容三位以上小时
    expect(screen.getByText(/已运行 \d+:\d{2}/)).toBeInTheDocument()
    const openWeb = screen.getByRole('link', { name: '打开网页' })
    // WebView2 中 <a target="_blank"> 无法唤起系统浏览器：外链改为可访问链接按钮，
    // 经 opener 插件真实打开，不再携带 href/target。
    expect(openWeb).not.toHaveAttribute('href')
    fireEvent.click(openWeb)
    await waitFor(() => expect(openUrlMock).toHaveBeenCalledWith('http://127.0.0.1:8080/'))

    const copyButtons = screen.getAllByRole('button', { name: '复制访问地址' })
    expect(copyButtons).toHaveLength(3)
    fireEvent.click(copyButtons[0])
    await waitFor(() => expect(writeText).toHaveBeenCalledWith('http://127.0.0.1:8080/'))

    const current = screen.getByRole('region', { name: '当前会话' })
    expect(within(current).getByText('sess-1')).toBeInTheDocument()
    expect(within(current).getByText('4321')).toBeInTheDocument()
    expect(within(current).getByText('服务已监听端口')).toBeInTheDocument()

    const links = screen.getByRole('region', { name: '就绪地址' })
    const adminLink = within(links).getByRole('link', { name: '打开地址：管理后台' })
    expect(adminLink).not.toHaveAttribute('href')
    fireEvent.click(adminLink)
    await waitFor(() =>
      expect(openUrlMock).toHaveBeenLastCalledWith('http://127.0.0.1:8080/admin'),
    )
    expect(within(links).getByText('健康检查')).toBeInTheDocument()

    const start = screen.getByRole('button', { name: '启动' })
    expect(start).toBeDisabled()
    expect(start).toHaveAccessibleDescription('服务已经在运行')
    expect(screen.getByRole('button', { name: '停止' })).toBeEnabled()
    expect(screen.getByRole('button', { name: '重新启动' })).toBeEnabled()
  })

  it('启动提交成功后提示并重新读取权威详情，不把已受理显示为已就绪', async () => {
    const getServiceDetail = vi
      .fn()
      .mockResolvedValueOnce(serviceDetail())
      .mockResolvedValue(serviceDetail({ revision: 2 }))
    const startService = vi.fn().mockResolvedValue(serviceActionSnapshot({ state: 'starting' }))
    const port = pagesPort({ getServiceDetail, startService })
    renderService(port)

    fireEvent.click(await screen.findByRole('button', { name: '启动' }))
    await waitFor(() => expect(startService).toHaveBeenCalledWith('s1'))
    expect(
      await screen.findByText('已提交“启动”请求，正在重新读取服务状态。'),
    ).toBeInTheDocument()
    await waitFor(() => expect(getServiceDetail).toHaveBeenCalledTimes(2))
    // 不把“已受理”当成“已就绪”：仍以重读结果“已停止”为准
    const main = screen.getByRole('main')
    expect(within(main).getByText('已停止')).toBeInTheDocument()
    expect(within(main).queryByText('已就绪')).toBeNull()
  })

  it('重新启动失败时显示错误，并无论成败重新读取权威详情', async () => {
    const readyDetail = serviceDetail({
      state: 'ready',
      summaryKind: 'running',
      allowedActions: readyActions,
    })
    const getServiceDetail = vi
      .fn()
      .mockResolvedValueOnce(readyDetail)
      .mockResolvedValue(serviceDetail({ revision: 2 }))
    const restartService = vi
      .fn()
      .mockRejectedValue(
        Object.assign(new Error('服务定义不可用'), { code: 'unavailable', retryable: false }),
      )
    const port = pagesPort({ getServiceDetail, restartService })
    renderService(port)

    expect(await within(screen.getByRole('main')).findByText('已就绪')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '重新启动' }))
    await waitFor(() => expect(restartService).toHaveBeenCalledWith('s1'))
    expect(await screen.findByText('“重新启动”操作失败：服务定义不可用')).toBeInTheDocument()
    await waitFor(() => expect(getServiceDetail).toHaveBeenCalledTimes(2))
    const main = screen.getByRole('main')
    expect(await within(main).findByText('已停止')).toBeInTheDocument()
    expect(within(main).queryByText('已就绪')).toBeNull()
    expect(screen.queryByText(/已提交/)).toBeNull()
  })

  it('操作进行中显示对应进行中文案', async () => {
    const deferred: { resolve?: (value: ReturnType<typeof serviceActionSnapshot>) => void } = {}
    const startService = vi.fn(
      () =>
        new Promise<ReturnType<typeof serviceActionSnapshot>>((resolve) => {
          deferred.resolve = resolve
        }),
    )
    const port = pagesPort({ startService })
    renderService(port)

    fireEvent.click(await screen.findByRole('button', { name: '启动' }))
    const pending = await screen.findByRole('button', { name: '正在提交启动…' })
    expect(pending).toBeDisabled()
    expect(screen.getByRole('button', { name: '停止' })).toBeDisabled()
    deferred.resolve?.(serviceActionSnapshot())
    expect(
      await screen.findByText('已提交“启动”请求，正在重新读取服务状态。'),
    ).toBeInTheDocument()
  })

  it('等待重启时展示自动恢复信息与倒计时提示；最近会话可回退到上次会话', async () => {
    const future = new Date(Date.now() + 90_000).toISOString()
    const port = pagesPort({
      getServiceDetail: vi.fn().mockResolvedValue(
        serviceDetail({
          state: 'waiting_restart',
          summaryKind: 'waiting',
          restartAttempt: 2,
          restartBudgetUsed: 2,
          remainingRestarts: 1,
          nextRestartAt: future,
          recoveryChain: {
            chainId: 'chain-1',
            state: 'waiting_restart',
            restartAttempt: 2,
            restartBudgetUsed: 2,
            nextRestartAt: future,
            createdAt: SAMPLE_TIME,
            updatedAt: SAMPLE_TIME,
          },
          lastSession: serviceSession({
            state: 'crashed',
            sessionId: 'sess-old',
            triggerType: 'auto-start',
            finishedAt: SAMPLE_TIME,
            exitCode: 1,
            summary: '进程意外退出',
          }),
          allowedActions: [
            {
              action: 'start',
              allowed: false,
              reason: 'service is waiting to restart; stop or restart it',
            },
            { action: 'stop', allowed: true },
            { action: 'restart', allowed: true },
          ],
        }),
      ),
    })
    renderService(port)

    expect(await screen.findByText('等待重启')).toBeInTheDocument()
    expect(screen.getByRole('heading', { level: 2, name: '自动恢复' })).toBeInTheDocument()
    expect(screen.getByText('下次重启时间')).toBeInTheDocument()
    expect(screen.getByText(/将于 \d{2}:\d{2} 后重启/)).toBeInTheDocument()
    expect(
      screen.getByText('服务正在等待自动重启；取消自动恢复尚未接入，可在下方策略中调整自动重启、次数与退避。'),
    ).toBeInTheDocument()
    const start = screen.getByRole('button', { name: '启动' })
    expect(start).toBeDisabled()
    expect(start).toHaveAccessibleDescription('服务正在等待自动重启，请先停止或重新启动它')

    const last = screen.getByRole('region', { name: '历史会话' })
    expect(await within(last).findByText('上次会话')).toBeInTheDocument()
    expect(within(last).getByText('sess-old')).toBeInTheDocument()
    expect(within(last).getByText('随客户端启动')).toBeInTheDocument()
    expect(within(last).getByText('进程意外退出')).toBeInTheDocument()
    expect(screen.queryByText('还没有历史会话。')).toBeNull()
  })

  it('展示历史会话列表', async () => {
    const getServiceSessionHistory = vi.fn().mockResolvedValue(
      serviceSessionHistoryPage([
        serviceSessionHistoryItem({ sessionId: 'sess-2', state: 'ready', summary: '第二次启动' }),
        serviceSessionHistoryItem({
          sessionId: 'sess-1',
          state: 'stopped',
          finishedAt: SAMPLE_TIME,
          exitCode: 0,
          summary: null,
          logAvailable: false,
        }),
      ]),
    )
    const port = pagesPort({
      getServiceDetail: vi.fn().mockResolvedValue(
        serviceDetail({
          state: 'ready',
          summaryKind: 'running',
          currentSession: serviceSession({ sessionId: 'sess-live' }),
          allowedActions: readyActions,
        }),
      ),
      getServiceSessionHistory,
    })
    renderService(port)

    const history = await screen.findByRole('region', { name: '历史会话' })
    expect(await within(history).findByText('sess-2')).toBeInTheDocument()
    expect(getServiceSessionHistory).toHaveBeenCalledWith('s1', {})
    expect(within(history).getByText('第二次启动')).toBeInTheDocument()
    expect(within(history).getByText('sess-1')).toBeInTheDocument()
    expect(within(history).getByText('日志已清理')).toBeInTheDocument()
    expect(within(history).queryByText('上次会话')).toBeNull()
  })

  it('详情读取失败显示页面级错误并可重试', async () => {
    const getServiceDetail = vi
      .fn()
      .mockRejectedValueOnce(new Error('服务不存在'))
      .mockResolvedValue(serviceDetail())
    const port = pagesPort({ getServiceDetail })
    renderService(port)

    expect(
      await screen.findByRole('heading', { level: 2, name: '服务详情读取失败' }),
    ).toBeInTheDocument()
    expect(screen.getByText('无法读取服务“s1”的详情：服务不存在')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByRole('button', { name: '启动' })).toBeEnabled()
    expect(getServiceDetail).toHaveBeenCalledTimes(2)
  })
})
