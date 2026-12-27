import { fireEvent, screen, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { normalizeProtocolWarnings, groupProtocolWarnings } from '@/components/pages/protocolModel'
import { renderApp } from './helpers'
import { executionDetail, navSnapshot, pagesPort, SAMPLE_TIME, taskDetail } from './helpers'
import type { ShellPort } from '@/components/shell/contracts'
import { vi } from 'vitest'

function basePort(): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
  }
}

describe('协议诊断数据模型（doc/03 §21）', () => {
  it('宽容归一化对象与字符串形态的协议警告', () => {
    const warnings = normalizeProtocolWarnings([
      {
        runId: 'run-1',
        attempt: 1,
        code: 'unknown_event',
        message: '未知事件类型 demo.foo',
        createdAt: SAMPLE_TIME,
        seq: 3,
      },
      { code: 'invalid_json', detail: 'JSON 无法解析' },
      '裸字符串协议警告',
      42,
      null,
    ])
    expect(warnings).toHaveLength(3)
    expect(warnings[0]).toMatchObject({
      runId: 'run-1',
      attemptNo: 1,
      code: 'unknown_event',
      message: '未知事件类型 demo.foo',
      createdAt: SAMPLE_TIME,
      seq: 3,
    })
    expect(warnings[0].raw).toBeTruthy()
    expect(warnings[1]).toMatchObject({ runId: null, code: 'invalid_json', message: 'JSON 无法解析' })
    expect(warnings[2]).toMatchObject({ code: null, message: '裸字符串协议警告' })
  })

  it('按运行 / 尝试聚合，未归属运行的警告单独成组', () => {
    const normalized = normalizeProtocolWarnings([
      { runId: 'run-1', attempt: 1, code: 'unknown_event', message: 'a' },
      { runId: 'run-2', code: 'invalid_json', message: 'b' },
      { runId: 'run-1', attempt: 1, code: 'field_too_long', message: 'c' },
      { runId: 'run-1', attempt: 2, code: 'progress_invalid', message: 'd' },
      { message: 'e' },
    ])
    const groups = groupProtocolWarnings(normalized)
    expect(groups).toHaveLength(4)
    expect(groups[0]).toMatchObject({ runId: 'run-1', attemptNo: 1 })
    expect(groups[0].warnings.map((w) => w.message)).toEqual(['a', 'c'])
    expect(groups[1]).toMatchObject({ runId: 'run-2', attemptNo: null })
    expect(groups[2]).toMatchObject({ runId: 'run-1', attemptNo: 2 })
    expect(groups[3]).toMatchObject({ runId: null, attemptNo: null })
  })
})

describe('执行详情内的协议诊断区', () => {
  function taskPortWithResult(detail: ReturnType<typeof executionDetail>) {
    return pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(
        taskDetail({
          recentResult: {
            executionId: 'exec-1',
            requestId: 'req-1',
            status: 'failed',
            attempt: 1,
            startedAt: SAMPLE_TIME,
            finishedAt: SAMPLE_TIME,
            exitCode: 2,
            failureReason: 'non_zero_exit',
            summary: null,
          },
        }),
      ),
      getExecutionDetail: vi.fn().mockResolvedValue(detail),
    })
  }

  async function renderExpandedTask(detail: ReturnType<typeof executionDetail>) {
    renderApp(basePort(), '/tasks/t1', { pagesPort: taskPortWithResult(detail) })
    fireEvent.click(await screen.findByRole('button', { name: '查看执行详情' }))
  }

  it('有协议警告时按运行聚合展示，并支持展开原始诊断载荷', async () => {
    const detail = executionDetail({
      protocolWarnings: [
        {
          runId: 'run-1',
          attempt: 1,
          code: 'unknown_event',
          message: '未知事件类型 demo.foo',
          createdAt: SAMPLE_TIME,
          seq: 3,
          rawLine: '@@PM_EVENT {"type":"demo.foo"}',
        },
        {
          runId: 'run-1',
          attempt: 1,
          code: 'invalid_json',
          message: 'JSON 无法解析',
        },
      ],
    })
    await renderExpandedTask(detail)

    const region = await screen.findByRole('region', { name: '协议诊断' })
    expect(await within(region).findByText('2 条协议警告')).toBeInTheDocument()
    const group = await within(region).findByRole('listitem', { name: '运行 run-1 · 尝试 1' })
    expect(within(group).getByText('未知事件类型 demo.foo')).toBeInTheDocument()
    expect(within(group).getByText('unknown_event')).toBeInTheDocument()
    expect(within(group).getByText('JSON 无法解析')).toBeInTheDocument()
    expect(within(group).queryByText(/demo\.foo"?}/)).toBeNull()

    const toggles = within(group).getAllByRole('button', { name: '展开原始诊断载荷' })
    fireEvent.click(toggles[0])
    const payload = within(group).getByText((_, element) =>
      element?.tagName === 'PRE' && element.textContent?.includes('demo.foo'),
    )
    expect(payload).toBeInTheDocument()
    expect(
      within(group).getAllByRole('button', { name: '收起原始诊断载荷' }).length,
    ).toBeGreaterThan(0)
  })

  it('没有协议警告时显示诚实的空态，不伪造数据', async () => {
    await renderExpandedTask(executionDetail())

    const region = await screen.findByRole('region', { name: '协议诊断' })
    expect(
      await within(region).findByText(/协议警告的持久化尚未在后端接入/),
    ).toBeInTheDocument()
  })
})

describe('任务 / 服务 / 插件详情页的协议诊断入口', () => {
  it('任务详情页展开最近执行后显示协议诊断区', async () => {
    const detail = taskDetail({
      recentResult: {
        executionId: 'exec-1',
        requestId: 'req-1',
        status: 'failed',
        attempt: 1,
        startedAt: SAMPLE_TIME,
        finishedAt: SAMPLE_TIME,
        exitCode: 2,
        failureReason: 'non_zero_exit',
        summary: null,
      },
    })
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(detail),
      getExecutionDetail: vi.fn().mockResolvedValue(
        executionDetail({
          protocolWarnings: [{ runId: 'run-1', code: 'unknown_event', message: '未知事件' }],
        }),
      ),
    })
    renderApp(basePort(), '/tasks/t1', { pagesPort: port })

    const expand = await screen.findByRole('button', { name: '查看执行详情' })
    fireEvent.click(expand)
    const region = await screen.findByRole('region', { name: '协议诊断' })
    expect(await within(region).findByText('未知事件')).toBeInTheDocument()
  })

  it('服务详情页协议诊断区诚实说明尚未接入', async () => {
    const port = pagesPort()
    renderApp(basePort(), '/services/s1', { pagesPort: port })

    const region = await screen.findByRole('region', { name: '协议诊断' })
    expect(
      await within(region).findByText(/服务会话暂未提供协议警告数据通道/),
    ).toBeInTheDocument()
  })

  it('插件管理页按动作运行展示真实协议警告', async () => {
    const { pluginActionRun } = await import('./pluginFixtures')
    const { pluginDetail } = await import('./pluginFixtures')
    const port = pagesPort({
      getPluginPackageDetail: vi.fn().mockResolvedValue(
        pluginDetail({ registrationId: 'reg1' }),
      ),
      listPluginActionRuns: vi.fn().mockResolvedValue([
        pluginActionRun({
          id: 'run-1',
          actionId: 'load',
          state: 'succeeded',
          result: {
            runId: 'run-1',
            exitCode: 0,
            timedOut: false,
            cancelled: false,
            results: [],
            uiBlocks: [],
            artifacts: [],
            links: [],
            warnings: ['UnknownEvent: 未知事件类型 demo.foo', 'InvalidJson: JSON 无法解析'],
          },
        }),
        pluginActionRun({ id: 'run-2', actionId: 'sync', result: null }),
      ]),
    })
    renderApp(basePort(), '/plugins/reg1', { pagesPort: port })

    const region = await screen.findByRole('region', { name: '协议诊断' })
    expect(await within(region).findByText('未知事件类型 demo.foo')).toBeInTheDocument()
    expect(within(region).getByText('JSON 无法解析')).toBeInTheDocument()
    expect(within(region).getByText('run-1')).toBeInTheDocument()
    expect(within(region).getByText('load')).toBeInTheDocument()
  })

  it('插件没有带警告的运行时显示诚实空态', async () => {
    const { pluginActionRun } = await import('./pluginFixtures')
    const { pluginDetail } = await import('./pluginFixtures')
    const port = pagesPort({
      getPluginPackageDetail: vi.fn().mockResolvedValue(
        pluginDetail({ registrationId: 'reg1' }),
      ),
      listPluginActionRuns: vi.fn().mockResolvedValue([
        pluginActionRun({ id: 'run-1', result: { runId: 'run-1', exitCode: 0, timedOut: false, cancelled: false, results: [], uiBlocks: [], artifacts: [], links: [], warnings: [] } }),
      ]),
    })
    renderApp(basePort(), '/plugins/reg1', { pagesPort: port })

    const region = await screen.findByRole('region', { name: '协议诊断' })
    expect(
      await within(region).findByText(/动作运行没有协议警告记录/),
    ).toBeInTheDocument()
  })
})
