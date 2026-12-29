import { beforeEach, describe, expect, it, vi } from 'vitest'

const listenMock = vi.hoisted(() => vi.fn())
const eventState = vi.hoisted(() => ({
  listener: null as ((event: { payload: unknown }) => void) | null,
  unlisten: vi.fn(),
}))

vi.mock('@tauri-apps/api/event', () => ({ listen: listenMock }))

import { waitForPluginAction } from '@/features/plugins/actionRunner'
import type { PluginActionRunView } from '@/api/client'
import { pagesPort } from './helpers'
import { pluginActionRun } from './pluginFixtures'

const REG_ID = '019ac200-1122-7000-8000-000000000001'
const RUN_ID = '019ac2a0-4c91-7000-8a11-3f2b1c9d0e11'

function runningRun(): PluginActionRunView {
  return pluginActionRun({ state: 'running', finishedAt: null, result: null })
}

function actionEvent(overrides: Record<string, unknown> = {}): { payload: unknown } {
  return {
    payload: {
      registrationId: REG_ID,
      runId: RUN_ID,
      status: 'succeeded',
      exitCode: 0,
      errorMessage: null,
      finishedAt: '2026-12-27T01:02:04.000Z',
      ...overrides,
    },
  }
}

beforeEach(() => {
  eventState.listener = null
  eventState.unlisten.mockClear()
  listenMock.mockReset()
  listenMock.mockImplementation(async (_event: string, handler: (e: { payload: unknown }) => void) => {
    eventState.listener = handler
    return eventState.unlisten
  })
})

describe('waitForPluginAction · pm-plugin-action 事件驱动（评审 2.2 前端）', () => {
  it('终态事件到达立即权威回读并返回，不等待 400ms 轮询；终态后退订', async () => {
    vi.useFakeTimers()
    try {
      const done = pluginActionRun()
      const listPluginActionRuns = vi.fn().mockResolvedValue([done])
      const port = pagesPort({ listPluginActionRuns })
      const promise = waitForPluginAction(port, REG_ID, runningRun())

      // 等事件订阅注册完成；未推进 400ms 定时器。
      await vi.advanceTimersByTimeAsync(0)
      expect(eventState.listener).not.toBeNull()
      expect(listenMock).toHaveBeenCalledWith('pm-plugin-action', expect.any(Function))

      eventState.listener?.(actionEvent())
      const result = await promise
      expect(result.state).toBe('succeeded')
      // 事件只负责唤醒：终态以一次权威回读为准。
      expect(listPluginActionRuns).toHaveBeenCalledTimes(1)
      expect(listPluginActionRuns).toHaveBeenCalledWith(REG_ID, 200)
      // 终态返回后退订事件监听。
      expect(eventState.unlisten).toHaveBeenCalledTimes(1)
    } finally {
      vi.useRealTimers()
    }
  })

  it('其它 runId / 其它登记项的事件不唤醒本等待；并发等待互不干扰', async () => {
    vi.useFakeTimers()
    try {
      const done = pluginActionRun()
      const listPluginActionRuns = vi.fn().mockResolvedValue([done])
      const port = pagesPort({ listPluginActionRuns })
      const promise = waitForPluginAction(port, REG_ID, runningRun())
      await vi.advanceTimersByTimeAsync(0)

      eventState.listener?.(actionEvent({ runId: 'other-run' }))
      eventState.listener?.(actionEvent({ registrationId: 'other-reg' }))
      await vi.advanceTimersByTimeAsync(0)
      expect(listPluginActionRuns).not.toHaveBeenCalled()

      // 兜底：兜底轮询节奏仍是 400ms，事件桥可用时事件优先唤醒。
      await vi.advanceTimersByTimeAsync(400)
      const result = await promise
      expect(result.state).toBe('succeeded')
      expect(eventState.unlisten).toHaveBeenCalledTimes(1)
    } finally {
      vi.useRealTimers()
    }
  })

  it('failed / timeout 事件同样唤醒，终态语义保持不变（正常返回终态运行记录）', async () => {
    vi.useFakeTimers()
    try {
      const failed = pluginActionRun({ state: 'failed', exitCode: 2, result: null })
      const listPluginActionRuns = vi.fn().mockResolvedValue([failed])
      const port = pagesPort({ listPluginActionRuns })
      const promise = waitForPluginAction(port, REG_ID, runningRun())
      await vi.advanceTimersByTimeAsync(0)

      eventState.listener?.(actionEvent({ status: 'failed', exitCode: 2, errorMessage: 'boom' }))
      const result = await promise
      expect(result.state).toBe('failed')
      expect(eventState.unlisten).toHaveBeenCalledTimes(1)
    } finally {
      vi.useRealTimers()
    }
  })

  it('事件桥不可用时静默回退现有 400ms 轮询行为', async () => {
    vi.useFakeTimers()
    try {
      listenMock.mockRejectedValue(new Error('no bridge'))
      const done = pluginActionRun()
      let calls = 0
      const listPluginActionRuns = vi.fn(async () => {
        calls += 1
        return calls >= 2 ? [done] : [runningRun()]
      })
      const port = pagesPort({ listPluginActionRuns })
      const promise = waitForPluginAction(port, REG_ID, runningRun())

      await vi.advanceTimersByTimeAsync(400)
      expect(listPluginActionRuns).toHaveBeenCalledTimes(1)
      await vi.advanceTimersByTimeAsync(400)
      const result = await promise
      expect(result.state).toBe('succeeded')
      expect(listPluginActionRuns).toHaveBeenCalledTimes(2)
    } finally {
      vi.useRealTimers()
    }
  })

  it('shouldStop 中断等待时退订事件监听', async () => {
    vi.useFakeTimers()
    try {
      const listPluginActionRuns = vi.fn().mockResolvedValue([runningRun()])
      const port = pagesPort({ listPluginActionRuns })
      let stopped = false
      const promise = waitForPluginAction(port, REG_ID, runningRun(), () => stopped)
      // 先挂上 rejection 断言，避免中断发生在等待间隙时成为 unhandled rejection。
      const expectation = expect(promise).rejects.toMatchObject({ code: 'cancelled' })
      await vi.advanceTimersByTimeAsync(0)
      stopped = true
      await vi.advanceTimersByTimeAsync(400)
      await expectation
      expect(eventState.unlisten).toHaveBeenCalledTimes(1)
    } finally {
      vi.useRealTimers()
    }
  })
})
