import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import { LogViewer, type LogLine, type LogStream } from '@/components/LogViewer'

import { countByDataAttribute } from './helpers'

function line(seq: number, stream: LogStream, text: string, timestamp?: string): LogLine {
  return timestamp === undefined ? { seq, stream, text } : { seq, stream, text, timestamp }
}

function manyLines(count: number, prefix = 'payload'): LogLine[] {
  return Array.from({ length: count }, (_, index) => line(index + 1, 'stdout', `${prefix} ${index}`))
}

function rowsOf(container: HTMLElement): HTMLElement[] {
  return Array.from(container.querySelectorAll<HTMLElement>('[data-log-line]'))
}

describe('LogViewer 基础渲染、令牌与元信息', () => {
  const sample = (): LogLine[] => [
    line(1, 'stdout', 'server ready on 127.0.0.1:8080', '2026-12-26T01:02:03.000Z'),
    line(2, 'stderr', 'connection refused: upstream', '2026-12-26T01:02:04.250Z'),
    line(3, 'protocol', '@@PM_EVENT {"type":"progress","value":50}', '2026-12-26T01:02:05.000Z'),
    line(4, 'warning', '@@PM_WARNING {"code":"quota"}', '2026-12-26T01:02:06.000Z'),
  ]

  it('渲染每行日志、流图标、原始时间 title 与大小/行数元信息', () => {
    const { container } = render(
      <LogViewer lines={sample()} totalBytes={1536} byteLimit={268435456} height={220} rowHeight={22} />,
    )

    const log = screen.getByRole('log', { name: '运行日志' })
    expect(log).toBeInTheDocument()
    expect(countByDataAttribute(container, 'data-log-line')).toBe(4)
    expect(screen.getByText('server ready on 127.0.0.1:8080')).toBeInTheDocument()
    expect(screen.getByText('connection refused: upstream')).toBeInTheDocument()

    // 不同流使用不同形状的图标（data-stream 位于行内图标上）
    const stdoutRow = rowsOf(container)[0]
    expect(stdoutRow).toHaveAttribute('data-stream', 'stdout')
    expect(stdoutRow.querySelector('[data-stream="stdout"]')).not.toBeNull()
    for (const stream of ['stderr', 'protocol', 'warning'] as const) {
      expect(container.querySelector(`[data-stream="${stream}"]`)).not.toBeNull()
    }

    const time = stdoutRow.querySelector('time')
    expect(time).not.toBeNull()
    expect(time).toHaveAttribute('title', '2026-12-26T01:02:03.000Z')
    expect(time).toHaveAttribute('dateTime', '2026-12-26T01:02:03.000Z')

    expect(screen.getByText('当前大小 1.5 KiB')).toBeInTheDocument()
    expect(screen.getByText('上限 256 MiB')).toBeInTheDocument()
    expect(screen.getByText('共 4 行')).toBeInTheDocument()

    const filters = screen.getByRole('group', { name: '日志流筛选' })
    expect(within(filters).getByRole('button', { name: '全部，4 行' })).toHaveAttribute('aria-pressed', 'true')
    expect(within(filters).getByRole('button', { name: '标准输出，1 行' })).toHaveAttribute('aria-pressed', 'false')
    expect(within(filters).getByRole('button', { name: '错误输出，1 行' })).toBeInTheDocument()
    expect(within(filters).getByRole('button', { name: '协议事件，1 行' })).toBeInTheDocument()
    expect(within(filters).getByRole('button', { name: '协议警告，1 行' })).toBeInTheDocument()

    // 默认跟随
    expect(screen.getByRole('button', { name: '暂停跟随' })).toBeInTheDocument()
    expect(screen.getByText('正在跟随')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '回到底部' })).toBeNull()
  })

  it('日志流筛选按流过滤并更新计数；筛选为空时提供重置筛选', () => {
    const lines = [
      line(1, 'stdout', 'out 1'),
      line(2, 'stderr', 'err 1'),
      line(3, 'stderr', 'err 2'),
      line(4, 'warning', 'warn 1'),
    ]
    const { container } = render(<LogViewer lines={lines} height={220} />)
    const filters = screen.getByRole('group', { name: '日志流筛选' })

    fireEvent.click(within(filters).getByRole('button', { name: '错误输出，2 行' }))
    expect(within(filters).getByRole('button', { name: '错误输出，2 行' })).toHaveAttribute('aria-pressed', 'true')
    expect(within(filters).getByRole('button', { name: '全部，4 行' })).toHaveAttribute('aria-pressed', 'false')
    expect(countByDataAttribute(container, 'data-log-line')).toBe(2)
    expect(screen.getByText('err 1')).toBeInTheDocument()
    expect(screen.queryByText('out 1')).toBeNull()
    expect(screen.getByText('显示 2 / 4 行')).toBeInTheDocument()
    expect(screen.getByText('共 4 行')).toBeInTheDocument()

    // 协议事件为 0 行 → 空筛选态
    fireEvent.click(within(filters).getByRole('button', { name: '协议事件，0 行' }))
    expect(screen.getByText('当前筛选条件下没有日志')).toBeInTheDocument()
    expect(countByDataAttribute(container, 'data-log-line')).toBe(0)

    fireEvent.click(screen.getByRole('button', { name: '重置筛选' }))
    expect(countByDataAttribute(container, 'data-log-line')).toBe(4)
    expect(within(filters).getByRole('button', { name: '全部，4 行' })).toHaveAttribute('aria-pressed', 'true')
  })

  it('无日志时显示空态，不渲染日志区域', () => {
    const { container } = render(<LogViewer lines={[]} />)
    expect(screen.getByText('暂无日志输出')).toBeInTheDocument()
    expect(screen.queryByRole('log')).toBeNull()
    expect(countByDataAttribute(container, 'data-log-line')).toBe(0)
    const copy = screen.getByRole('button', { name: '复制日志' })
    expect(copy).toBeDisabled()
    expect(copy).toHaveAttribute('title', '没有可复制的日志')
  })
})

describe('LogViewer 搜索与命中导航', () => {
  const lines = (): LogLine[] => [
    line(1, 'stdout', 'login ok for alice', '2026-12-26T01:02:03.000Z'),
    line(2, 'stdout', 'logout ok for alice', '2026-12-26T01:02:04.000Z'),
    line(3, 'stderr', 'login failed for bob', '2026-12-26T01:02:05.000Z'),
  ]

  it('搜索高亮命中、显示当前/总数、支持上下导航与循环', () => {
    const { container } = render(<LogViewer lines={lines()} height={220} />)
    const input = screen.getByLabelText('搜索日志')

    fireEvent.change(input, { target: { value: 'login' } })
    expect(screen.getByText('1 / 2')).toBeInTheDocument()
    const marks = Array.from(container.querySelectorAll('mark'))
    expect(marks).toHaveLength(2)
    expect(marks[0]).toHaveTextContent('login')
    expect(marks.every((mark) => mark.textContent === 'login')).toBe(true)

    const currentRow = () => rowsOf(container).find((row) => row.getAttribute('data-current') === 'true')
    expect(currentRow()).toHaveTextContent('login ok for alice')

    fireEvent.keyDown(input, { key: 'Enter' })
    expect(screen.getByText('2 / 2')).toBeInTheDocument()
    expect(currentRow()).toHaveTextContent('login failed for bob')

    fireEvent.keyDown(input, { key: 'Enter', shiftKey: true })
    expect(screen.getByText('1 / 2')).toBeInTheDocument()
    expect(currentRow()).toHaveTextContent('login ok for alice')

    fireEvent.click(screen.getByRole('button', { name: '上一处匹配' }))
    expect(screen.getByText('2 / 2')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '下一处匹配' }))
    expect(screen.getByText('1 / 2')).toBeInTheDocument()

    // 搜索大小写不敏感
    fireEvent.change(input, { target: { value: 'LOGIN' } })
    expect(screen.getByText('1 / 2')).toBeInTheDocument()
  })

  it('无匹配时显示“无匹配”并禁用导航；Escape 清除搜索', () => {
    const { container } = render(<LogViewer lines={lines()} height={220} />)
    const input = screen.getByLabelText('搜索日志')
    fireEvent.change(input, { target: { value: 'not-in-log' } })
    expect(screen.getByText('无匹配')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '上一处匹配' })).toBeDisabled()
    expect(screen.getByRole('button', { name: '下一处匹配' })).toBeDisabled()
    expect(container.querySelectorAll('mark')).toHaveLength(0)
    expect(container.querySelector('[data-current="true"]')).toBeNull()

    fireEvent.keyDown(input, { key: 'Escape' })
    expect(input).toHaveValue('')
    expect(screen.queryByText('无匹配')).toBeNull()
    expect(container.querySelectorAll('mark')).toHaveLength(0)
  })

  it('Ctrl+F 仅在焦点位于查看器内或页面主体时聚焦搜索框', () => {
    const { container } = render(
      <div>
        <button type="button">外部按钮</button>
        <LogViewer lines={lines()} height={220} />
      </div>,
    )
    const input = screen.getByLabelText('搜索日志')
    const outside = screen.getByRole('button', { name: '外部按钮' })
    const viewport = screen.getByRole('log')

    outside.focus()
    fireEvent.keyDown(outside, { key: 'f', ctrlKey: true })
    expect(input).not.toHaveFocus()

    outside.blur()
    expect(document.body).toHaveFocus()
    fireEvent.keyDown(viewport, { key: 'f', ctrlKey: true })
    expect(input).toHaveFocus()
    expect(container.querySelector('.pm-log')).not.toBeNull()
  })
})

describe('LogViewer 虚拟滚动、跟随与订阅', () => {
  it('大批量日志只渲染可见窗口；滚动到底部显示末行', () => {
    const total = 50_000
    const { container } = render(
      <LogViewer lines={manyLines(total)} height={320} rowHeight={22} defaultFollowing={false} />,
    )

    const initialRows = rowsOf(container)
    expect(initialRows.length).toBeGreaterThan(10)
    expect(initialRows.length).toBeLessThanOrEqual(30)
    expect(screen.getByText('payload 0')).toBeInTheDocument()
    expect(screen.queryByText(`payload ${total - 1}`)).toBeNull()
    expect(screen.getByText('共 50,000 行')).toBeInTheDocument()

    const viewport = screen.getByRole('log')
    viewport.scrollTop = total * 22
    fireEvent.scroll(viewport)
    expect(screen.getByText(`payload ${total - 1}`)).toBeInTheDocument()
    const bottomRows = rowsOf(container)
    expect(bottomRows.length).toBeLessThanOrEqual(30)
    expect(bottomRows[bottomRows.length - 1]).toHaveTextContent(`payload ${total - 1}`)
    // 滚动到底部后恢复跟随
    expect(screen.getByRole('button', { name: '暂停跟随' })).toBeInTheDocument()

    viewport.scrollTop = 0
    fireEvent.scroll(viewport)
    expect(screen.getByText('payload 0')).toBeInTheDocument()
    expect(screen.queryByText(`payload ${total - 1}`)).toBeNull()
  })

  it('订阅批次实时追加；暂停跟随后不再自动滚动，回到底部恢复；卸载时退订', async () => {
    let emit: ((batch: readonly LogLine[]) => void) | null = null
    const unsubscribe = vi.fn()
    const subscribe = vi.fn((onBatch: (batch: readonly LogLine[]) => void) => {
      emit = onBatch
      return unsubscribe
    })
    const initial = manyLines(60, 'initial')
    const view = render(
      <LogViewer lines={initial} subscribe={subscribe} height={220} rowHeight={22} />,
    )
    expect(subscribe).toHaveBeenCalledTimes(1)

    // 默认跟随：初始就在底部，可看到最后一行
    expect(await screen.findByText('initial 59')).toBeInTheDocument()

    act(() => {
      emit?.([line(1000, 'stdout', 'live 1')])
    })
    expect(await screen.findByText('live 1')).toBeInTheDocument()

    // 暂停跟随
    fireEvent.click(screen.getByRole('button', { name: '暂停跟随' }))
    expect(screen.getByRole('button', { name: '继续跟随' })).toBeInTheDocument()
    expect(screen.getByText('已暂停跟随')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '回到底部' })).toBeInTheDocument()

    const pausedBatch = Array.from({ length: 30 }, (_, index) =>
      line(2000 + index, 'stdout', `paused ${index}`),
    )
    act(() => {
      emit?.(pausedBatch)
    })
    expect(screen.queryByText('paused 0')).toBeNull()
    expect(screen.queryByText('paused 29')).toBeNull()

    fireEvent.click(screen.getByRole('button', { name: '回到底部' }))
    expect(await screen.findByText('paused 29')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '暂停跟随' })).toBeInTheDocument()
    expect(screen.getByText('正在跟随')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '回到底部' })).toBeNull()

    const rows = rowsOf(view.container)
    expect(rows.length).toBeLessThanOrEqual(30)

    view.unmount()
    expect(unsubscribe).toHaveBeenCalledTimes(1)
  })
})

describe('LogViewer 降级、截断、清理与复制', () => {
  it('loggingState=degraded 时顶部常驻警告条包含原因与截断时间，并显示已截断徽标', () => {
    const lines = [
      line(1, 'stdout', 'out 1'),
      line(2, 'stderr', 'err 1'),
      line(3, 'protocol', '@@PM_EVENT {}'),
    ]
    render(
      <LogViewer
        lines={lines}
        loggingState="degraded"
        degradedReason="日志写入积压，已停止落盘"
        truncatedAt="2026-12-26T01:02:03.000Z"
        truncated
        totalBytes={2048}
        byteLimit={1024}
      />,
    )

    const alert = screen.getByRole('alert')
    expect(within(alert).getByText('日志记录已降级')).toBeInTheDocument()
    expect(within(alert).getByText('原因：日志写入积压，已停止落盘')).toBeInTheDocument()
    const time = within(alert).getByText(/^截断时间：/).closest('time')
    expect(time).not.toBeNull()
    expect(time).toHaveAttribute('title', '2026-12-26T01:02:03.000Z')
    expect(time).toHaveAttribute('dateTime', '2026-12-26T01:02:03.000Z')

    const truncated = screen.getByText('已截断')
    expect(truncated).toHaveAttribute('title', '日志达到上限后已停止写入')
    expect(screen.getByText('当前大小 2.0 KiB')).toBeInTheDocument()
    expect(screen.getByText('上限 1.0 KiB')).toBeInTheDocument()
    // 警告条不随滚动消失（位于日志视口之外）
    expect(screen.getByRole('log').contains(alert)).toBe(false)
  })

  it('降级时缺少原因使用明确占位文案', () => {
    render(<LogViewer lines={[line(1, 'stdout', 'out')]} loggingState="degraded" />)
    expect(screen.getByText('原因：后端未提供具体原因')).toBeInTheDocument()
  })

  it('logAvailable=false 时显示“日志已按保留策略清理”，不渲染日志区域', () => {
    render(<LogViewer lines={[line(1, 'stdout', 'out')]} logAvailable={false} />)
    expect(screen.getByText('日志已按保留策略清理')).toBeInTheDocument()
    expect(screen.queryByRole('log')).toBeNull()
    expect(screen.queryByRole('button', { name: '复制日志' })).toBeNull()
    expect(screen.queryByRole('region', { name: '日志内容，共 0 行' })).toBeNull()
  })

  it('复制日志使用 onCopy 回调并报告复制的行数；可清除提示', async () => {
    const lines = [line(1, 'stdout', 'first line'), line(2, 'stderr', 'second line'), line(3, 'stdout', 'third line')]
    const onCopy = vi.fn(async (_text: string) => {})
    render(<LogViewer lines={lines} onCopy={onCopy} />)

    fireEvent.click(screen.getByRole('button', { name: '复制日志' }))
    await waitFor(() => expect(onCopy).toHaveBeenCalledTimes(1))
    const copied = onCopy.mock.calls[0][0]
    expect(copied).toContain('first line')
    expect(copied).toContain('second line')
    expect(copied).toContain('third line')
    expect(copied.split('\n')).toHaveLength(3)
    expect(await screen.findByText('已复制 3 行日志')).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '清除复制提示' }))
    expect(screen.queryByText('已复制 3 行日志')).toBeNull()
  })

  it('复制失败时显示错误原因', async () => {
    const onCopy = vi.fn(async () => {
      throw new Error('权限被拒绝')
    })
    render(<LogViewer lines={[line(1, 'stdout', 'a'), line(2, 'stdout', 'b')]} onCopy={onCopy} />)
    fireEvent.click(screen.getByRole('button', { name: '复制日志' }))
    expect(await screen.findByText('复制失败：权限被拒绝')).toBeInTheDocument()
  })

  it('没有剪贴板能力时禁用复制并说明原因；有剪贴板时写入文本', async () => {
    vi.stubGlobal('navigator', { clipboard: undefined })
    const first = render(<LogViewer lines={[line(1, 'stdout', 'a')]} />)
    const disabledCopy = screen.getByRole('button', { name: '复制日志' })
    expect(disabledCopy).toBeDisabled()
    expect(disabledCopy).toHaveAttribute('title', '当前环境不支持剪贴板，请通过桌面客户端复制')
    first.unmount()

    const writeText = vi.fn(async () => {})
    vi.stubGlobal('navigator', { clipboard: { writeText } })
    render(<LogViewer lines={[line(1, 'stdout', 'hello console')]} />)
    fireEvent.click(screen.getByRole('button', { name: '复制日志' }))
    await waitFor(() => expect(writeText).toHaveBeenCalledWith('hello console'))
    expect(await screen.findByText('已复制 1 行日志')).toBeInTheDocument()
  })
})

describe('LogViewer 受管日志扩展：行截断与可选流筛选', () => {
  it('lineTruncated 行显示“行已截断”标记、悬停说明与数据属性', () => {
    render(
      <LogViewer
        lines={[
          { seq: 1, stream: 'stdout', text: 'short line' },
          { seq: 2, stream: 'stderr', text: 'a very long line', lineTruncated: true },
        ]}
      />,
    )
    expect(screen.getByText('short line')).toBeInTheDocument()
    const marker = screen.getByText('行已截断')
    expect(marker).toHaveAttribute('data-line-truncated', 'true')
    expect(marker).toHaveAttribute('title', '该行超过单行上限，已截断显示')
  })

  it('availableStreams 只显示允许的流筛选按钮，行截断标记保持可选', () => {
    const lines = [
      line(1, 'stdout', 'out 1'),
      line(2, 'stderr', 'err 1'),
      line(3, 'stdout', 'out 2'),
    ]
    const { container } = render(
      <LogViewer lines={lines} availableStreams={['stdout', 'stderr']} height={220} />,
    )
    const filters = screen.getByRole('group', { name: '日志流筛选' })
    expect(within(filters).getByRole('button', { name: '全部，3 行' })).toBeInTheDocument()
    expect(within(filters).getByRole('button', { name: '标准输出，2 行' })).toBeInTheDocument()
    expect(within(filters).getByRole('button', { name: '错误输出，1 行' })).toBeInTheDocument()
    expect(within(filters).queryByRole('button', { name: /协议事件/ })).toBeNull()
    expect(within(filters).queryByRole('button', { name: /协议警告/ })).toBeNull()

    fireEvent.click(within(filters).getByRole('button', { name: '错误输出，1 行' }))
    expect(countByDataAttribute(container, 'data-log-line')).toBe(1)
    expect(screen.getByText('err 1')).toBeInTheDocument()
    expect(screen.queryByText('out 1')).toBeNull()
  })

  it('向前加载更早日志（prepend）时保持当前阅读位置不跳动', () => {
    const initial = Array.from({ length: 6 }, (_, index) =>
      line(10 + index * 10, 'stdout', `row ${10 + index * 10}`),
    )
    const view = render(
      <LogViewer lines={initial} height={44} rowHeight={22} defaultFollowing={false} />,
    )
    const viewport = screen.getByRole('log')
    viewport.scrollTop = 22
    fireEvent.scroll(viewport)
    expect(screen.getByText('row 20')).toBeInTheDocument()

    const earlier = [line(0, 'stdout', 'row 0'), line(5, 'stdout', 'row 5')]
    view.rerender(
      <LogViewer
        lines={[...earlier, ...initial]}
        height={44}
        rowHeight={22}
        defaultFollowing={false}
      />,
    )
    expect(screen.getByRole('log').scrollTop).toBe(66)
    expect(screen.getByText('row 20')).toBeInTheDocument()
  })
})
