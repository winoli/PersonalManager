import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type {
  ScheduleSpec,
  TaskDetail,
  TaskPolicyDto,
  TaskSchedulePreview,
  TaskScheduleSnapshot,
} from '@/api/client'
import {
  buildTaskPolicy,
  taskPolicyToForm,
} from '@/components/pages/policyModel'
import {
  buildScheduleSpec,
  scheduleToForm,
  type ScheduleFormState,
} from '@/components/pages/scheduleModel'
import type { ShellPort } from '@/components/shell/contracts'
import {
  SAMPLE_TIME,
  navSnapshot,
  pagesPort,
  renderApp,
  taskDetail,
  taskPolicyDto,
  taskPolicySnapshot,
  taskScheduleDeleteResult,
  taskSchedulePreview,
  taskScheduleSnapshot,
} from './helpers'

function basePort(overrides: Partial<ShellPort> = {}): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
    ...overrides,
  }
}

function renderTask(port: ReturnType<typeof pagesPort>) {
  return renderApp(basePort(), '/tasks/t1', { pagesPort: port })
}

function scheduleRegion(): HTMLElement {
  return screen.getByRole('region', { name: '计划' })
}

function policyRegion(): HTMLElement {
  return screen.getByRole('region', { name: '任务策略' })
}

const NEXT_OCCURRENCE = '2027-01-01T00:30:00.000Z'

function scheduleServer(initial: TaskScheduleSnapshot | null) {
  let current = initial
  let revision = 2
  const getTaskSchedule = vi.fn(async (): Promise<TaskScheduleSnapshot | null> => current)
  const saveTaskSchedule = vi.fn(
    async (
      _id: string,
      spec: ScheduleSpec,
      enabled?: boolean | null,
    ): Promise<TaskScheduleSnapshot> => {
      revision += 1
      const isEnabled = enabled ?? true
      const next: TaskScheduleSnapshot = {
        revision,
        scheduleId: current?.scheduleId ?? 'sch-1',
        registrationId: 't1',
        spec,
        enabled: isEnabled,
        lastScheduledAt: current?.lastScheduledAt ?? null,
        lastOccurrenceUtc: current?.lastOccurrenceUtc ?? null,
        nextOccurrenceUtc: isEnabled ? NEXT_OCCURRENCE : null,
      }
      current = next
      return next
    },
  )
  const setTaskScheduleEnabled = vi.fn(
    async (_id: string, enabled: boolean): Promise<TaskScheduleSnapshot> => {
      if (!current) {
        throw Object.assign(new Error('schedule not found'), { code: 'not_found', retryable: false })
      }
      revision += 1
      const next: TaskScheduleSnapshot = {
        ...current,
        revision,
        enabled,
        nextOccurrenceUtc: enabled ? NEXT_OCCURRENCE : null,
      }
      current = next
      return next
    },
  )
  const deleteTaskSchedule = vi.fn(async () => {
    const deleted = current !== null
    if (deleted) {
      revision += 1
      current = null
    }
    return { revision, registrationId: 't1', deleted }
  })
  return {
    getTaskSchedule,
    saveTaskSchedule,
    setTaskScheduleEnabled,
    deleteTaskSchedule,
    snapshot: () => current,
  }
}

function scheduleDetail(current: TaskScheduleSnapshot | null): TaskDetail {
  return taskDetail({
    schedule: current
      ? {
          scheduleId: current.scheduleId,
          spec: current.spec,
          enabled: current.enabled,
          lastOccurrenceUtc: current.lastOccurrenceUtc,
          nextOccurrenceUtc: current.nextOccurrenceUtc,
        }
      : {
          scheduleId: null,
          spec: null,
          enabled: false,
          lastOccurrenceUtc: null,
          nextOccurrenceUtc: null,
        },
  })
}

function schedulePort(initial: TaskScheduleSnapshot | null) {
  const server = scheduleServer(initial)
  const getTaskDetail = vi.fn(async () => scheduleDetail(server.snapshot()))
  const port = pagesPort({
    getTaskDetail,
    getTaskSchedule: server.getTaskSchedule,
    saveTaskSchedule: server.saveTaskSchedule,
    setTaskScheduleEnabled: server.setTaskScheduleEnabled,
    deleteTaskSchedule: server.deleteTaskSchedule,
  })
  return { port, server, getTaskDetail }
}

describe('任务计划编辑（每日 / 每周 / 固定间隔 / Cron）', () => {
  it('展示当前计划与初始表单；切换计划类型显示对应字段', async () => {
    const initial = taskScheduleSnapshot({
      lastOccurrenceUtc: '2026-12-25T01:00:00.000Z',
      nextOccurrenceUtc: SAMPLE_TIME,
    })
    const { port } = schedulePort(initial)
    renderTask(port)

    await screen.findByRole('button', { name: '保存计划' })
    const region = scheduleRegion()
    expect(within(region).getByText('当前计划')).toBeInTheDocument()
    expect(within(region).getByText('已启用')).toBeInTheDocument()
    expect(within(region).getByText('每天 09:00:00（Asia/Shanghai）')).toBeInTheDocument()
    expect(within(region).getByTitle(SAMPLE_TIME)).toBeInTheDocument()
    expect(within(region).getByTitle('2026-12-25T01:00:00.000Z')).toBeInTheDocument()
    expect(within(region).getByRole('button', { name: '停用计划' })).toBeEnabled()
    expect(within(region).getByRole('button', { name: '删除计划' })).toBeEnabled()

    const kind = within(region).getByLabelText('计划类型') as HTMLSelectElement
    expect(kind.value).toBe('daily')
    expect((within(region).getByLabelText('本地时间') as HTMLInputElement).value).toBe('09:00:00')
    expect((within(region).getByLabelText('时区（IANA）') as HTMLInputElement).value).toBe(
      'Asia/Shanghai',
    )
    expect(within(region).getByRole('checkbox', { name: '启用此计划' })).toBeChecked()

    fireEvent.change(kind, { target: { value: 'weekly' } })
    const weekday = within(region).getByLabelText('星期') as HTMLSelectElement
    expect(weekday.value).toBe('Mon')
    expect(Array.from(weekday.options).map((option) => option.textContent)).toEqual([
      '周一',
      '周二',
      '周三',
      '周四',
      '周五',
      '周六',
      '周日',
    ])

    fireEvent.change(kind, { target: { value: 'interval' } })
    expect((within(region).getByLabelText('间隔周期（秒）') as HTMLInputElement).value).toBe(
      '3600',
    )
    expect(within(region).getByLabelText('首次触发起点（本地时间）')).toBeInTheDocument()
    expect(within(region).queryByLabelText('时区（IANA）')).toBeNull()
    expect(within(region).queryByLabelText('本地时间')).toBeNull()

    fireEvent.change(kind, { target: { value: 'cron' } })
    expect((within(region).getByLabelText('Cron 表达式') as HTMLInputElement).value).toBe('')
    expect(within(region).getByLabelText('时区（IANA）')).toBeInTheDocument()

    fireEvent.change(kind, { target: { value: 'daily' } })
    expect((within(region).getByLabelText('本地时间') as HTMLInputElement).value).toBe('09:00:00')
    expect(within(region).getByRole('checkbox', { name: '启用此计划' })).toBeChecked()
  })

  it('预览未来 5 次：调用真实接口显示 5 条时间，迟到的旧预览不覆盖当前表单', async () => {
    const pending: Array<{
      resolve: (value: TaskSchedulePreview) => void
      reject: (cause: unknown) => void
    }> = []
    const previewTaskSchedule = vi.fn(
      () =>
        new Promise<TaskSchedulePreview>((resolve, reject) => {
          pending.push({ resolve, reject })
        }),
    )
    const port = pagesPort({
      previewTaskSchedule,
      getTaskSchedule: vi.fn().mockResolvedValue(null),
    })
    renderTask(port)

    await screen.findByRole('button', { name: '保存计划' })
    const region = scheduleRegion()
    expect(within(region).getByText('未设置计划')).toBeInTheDocument()
    expect(within(region).queryByRole('button', { name: '停用计划' })).toBeNull()
    expect(within(region).queryByRole('button', { name: '删除计划' })).toBeNull()

    fireEvent.change(within(region).getByLabelText('本地时间'), { target: { value: '10:30' } })
    fireEvent.change(within(region).getByLabelText('时区（IANA）'), {
      target: { value: 'Asia/Shanghai' },
    })
    fireEvent.click(within(region).getByRole('button', { name: '预览未来 5 次' }))

    expect(previewTaskSchedule).toHaveBeenCalledTimes(1)
    expect(previewTaskSchedule).toHaveBeenLastCalledWith(
      { type: 'daily', localTime: '10:30:00', timeZone: 'Asia/Shanghai' },
      5,
    )
    expect(within(region).getByRole('button', { name: '正在生成预览…' })).toBeDisabled()

    // 表单修改后旧预览作废：迟到的响应不得显示
    fireEvent.change(within(region).getByLabelText('本地时间'), { target: { value: '11:00' } })
    expect(within(region).getByRole('button', { name: '预览未来 5 次' })).toBeEnabled()
    await act(async () => {
      pending[0].resolve(
        taskSchedulePreview({
          occurrences: [
            '2026-12-26T02:30:00.000Z',
            '2026-12-27T02:30:00.000Z',
            '2026-12-28T02:30:00.000Z',
            '2026-12-29T02:30:00.000Z',
            '2026-12-30T02:30:00.000Z',
          ],
        }),
      )
    })
    expect(screen.queryByRole('region', { name: '未来 5 次执行预览' })).toBeNull()

    fireEvent.click(within(region).getByRole('button', { name: '预览未来 5 次' }))
    expect(previewTaskSchedule).toHaveBeenCalledTimes(2)
    expect(previewTaskSchedule).toHaveBeenLastCalledWith(
      { type: 'daily', localTime: '11:00:00', timeZone: 'Asia/Shanghai' },
      5,
    )
    await act(async () => {
      pending[1].resolve(
        taskSchedulePreview({
          occurrences: [
            '2027-01-01T03:00:00.000Z',
            '2027-01-02T03:00:00.000Z',
            '2027-01-03T03:00:00.000Z',
            '2027-01-04T03:00:00.000Z',
            '2027-01-05T03:00:00.000Z',
          ],
        }),
      )
    })
    const previewRegion = await screen.findByRole('region', { name: '未来 5 次执行预览' })
    const items = within(previewRegion).getAllByRole('listitem')
    expect(items).toHaveLength(5)
    expect(items[0]).toHaveAttribute('title', '2027-01-01T03:00:00.000Z')
    expect(items[0]).toHaveTextContent(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)
    expect(items[4]).toHaveAttribute('title', '2027-01-05T03:00:00.000Z')

    // 后端校验错误回显在预览区，不覆盖表单
    fireEvent.click(within(region).getByRole('button', { name: '预览未来 5 次' }))
    await act(async () => {
      pending[2].reject(
        Object.assign(new Error('invalid cron expression'), {
          code: 'validation',
          detail: 'invalid_schedule',
          retryable: false,
        }),
      )
    })
    expect(
      await within(region).findByText('无法预览执行时间：invalid cron expression'),
    ).toBeInTheDocument()
    expect(screen.queryByRole('region', { name: '未来 5 次执行预览' })).toBeNull()
  })

  it('本地校验阻止无效提交并显示字段错误（时间、时区、间隔、Cron）', async () => {
    const port = pagesPort({ getTaskSchedule: vi.fn().mockResolvedValue(null) })
    renderTask(port)
    await screen.findByRole('button', { name: '保存计划' })
    const region = scheduleRegion()

    fireEvent.change(within(region).getByLabelText('本地时间'), { target: { value: '' } })
    fireEvent.click(within(region).getByRole('button', { name: '预览未来 5 次' }))
    expect(
      within(region).getByText('请填写有效的本地时间（HH:MM 或 HH:MM:SS）。'),
    ).toBeInTheDocument()
    expect(port.previewTaskSchedule).not.toHaveBeenCalled()

    fireEvent.change(within(region).getByLabelText('本地时间'), { target: { value: '09:00' } })
    fireEvent.change(within(region).getByLabelText('时区（IANA）'), {
      target: { value: 'Bad/Zone' },
    })
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))
    expect(
      within(region).getByText('请填写有效的 IANA 时区，例如 Asia/Shanghai。'),
    ).toBeInTheDocument()
    expect(port.saveTaskSchedule).not.toHaveBeenCalled()

    fireEvent.change(within(region).getByLabelText('时区（IANA）'), { target: { value: 'UTC' } })
    fireEvent.change(within(region).getByLabelText('计划类型'), { target: { value: 'interval' } })
    fireEvent.change(within(region).getByLabelText('间隔周期（秒）'), { target: { value: '59' } })
    fireEvent.click(within(region).getByRole('button', { name: '预览未来 5 次' }))
    expect(within(region).getByText('请填写有效的首次触发起点。')).toBeInTheDocument()
    expect(within(region).getByText('间隔周期必须是不小于 60 的整数秒。')).toBeInTheDocument()
    expect(port.previewTaskSchedule).not.toHaveBeenCalled()

    fireEvent.change(within(region).getByLabelText('间隔周期（秒）'), { target: { value: '60' } })
    fireEvent.change(within(region).getByLabelText('首次触发起点（本地时间）'), {
      target: { value: '2026-12-30T09:00:00' },
    })
    expect(within(region).queryByText('间隔周期必须是不小于 60 的整数秒。')).toBeNull()

    fireEvent.change(within(region).getByLabelText('计划类型'), { target: { value: 'cron' } })
    fireEvent.change(within(region).getByLabelText('Cron 表达式'), {
      target: { value: '*/15 * * *' },
    })
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))
    expect(
      within(region).getByText('Cron 表达式必须是 5 个字段：分钟 小时 日 月 星期。'),
    ).toBeInTheDocument()
    expect(port.saveTaskSchedule).not.toHaveBeenCalled()
  })

  it('保存计划：各类型生成正确 ScheduleSpec，保存后经 getTaskSchedule 权威回读并刷新任务详情', async () => {
    const { port, server, getTaskDetail } = schedulePort(null)
    renderTask(port)
    await screen.findByRole('button', { name: '保存计划' })
    expect(getTaskDetail).toHaveBeenCalledTimes(1)
    const region = scheduleRegion()

    // 每日
    fireEvent.change(within(region).getByLabelText('本地时间'), { target: { value: '06:30' } })
    fireEvent.change(within(region).getByLabelText('时区（IANA）'), { target: { value: 'UTC' } })
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))
    await waitFor(() => expect(server.saveTaskSchedule).toHaveBeenCalledTimes(1))
    expect(server.saveTaskSchedule).toHaveBeenLastCalledWith(
      't1',
      { type: 'daily', localTime: '06:30:00', timeZone: 'UTC' },
      true,
    )
    expect(await within(region).findByText('计划已保存。')).toBeInTheDocument()
    await waitFor(() => expect(server.getTaskSchedule).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(getTaskDetail).toHaveBeenCalledTimes(2))
    expect(within(region).getByText('已启用')).toBeInTheDocument()
    expect(within(region).getByText('每天 06:30:00（UTC）')).toBeInTheDocument()
    expect(within(region).getByTitle(NEXT_OCCURRENCE)).toBeInTheDocument()

    // 每周（停用保存）
    fireEvent.change(within(region).getByLabelText('计划类型'), { target: { value: 'weekly' } })
    fireEvent.change(within(region).getByLabelText('星期'), { target: { value: 'Fri' } })
    fireEvent.change(within(region).getByLabelText('本地时间'), { target: { value: '08:15' } })
    fireEvent.click(within(region).getByRole('checkbox', { name: '启用此计划' }))
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))
    await waitFor(() => expect(server.saveTaskSchedule).toHaveBeenCalledTimes(2))
    expect(server.saveTaskSchedule).toHaveBeenLastCalledWith(
      't1',
      { type: 'weekly', localTime: '08:15:00', weekday: 'Fri', timeZone: 'UTC' },
      false,
    )
    expect(await within(region).findByText('每周 周五 08:15:00（UTC）')).toBeInTheDocument()
    expect(within(region).getByText('已停用')).toBeInTheDocument()
    expect(within(region).getByRole('button', { name: '启用计划' })).toBeInTheDocument()
    expect(within(region).queryByTitle(NEXT_OCCURRENCE)).toBeNull()
    await waitFor(() => expect(getTaskDetail).toHaveBeenCalledTimes(3))

    // 固定间隔
    const anchorLocal = '2026-12-30T09:00:00'
    fireEvent.change(within(region).getByLabelText('计划类型'), { target: { value: 'interval' } })
    fireEvent.change(within(region).getByLabelText('间隔周期（秒）'), { target: { value: '900' } })
    fireEvent.change(within(region).getByLabelText('首次触发起点（本地时间）'), {
      target: { value: anchorLocal },
    })
    fireEvent.click(within(region).getByRole('checkbox', { name: '启用此计划' }))
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))
    await waitFor(() => expect(server.saveTaskSchedule).toHaveBeenCalledTimes(3))
    expect(server.saveTaskSchedule).toHaveBeenLastCalledWith(
      't1',
      {
        type: 'interval',
        anchorAt: new Date(anchorLocal).toISOString(),
        periodSecs: 900,
      },
      true,
    )
    await waitFor(() => expect(getTaskDetail).toHaveBeenCalledTimes(4))

    // Cron：空白归一化为单空格
    fireEvent.change(within(region).getByLabelText('计划类型'), { target: { value: 'cron' } })
    fireEvent.change(within(region).getByLabelText('Cron 表达式'), {
      target: { value: '  */15   * * * * ' },
    })
    fireEvent.change(within(region).getByLabelText('时区（IANA）'), {
      target: { value: 'Asia/Shanghai' },
    })
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))
    await waitFor(() => expect(server.saveTaskSchedule).toHaveBeenCalledTimes(4))
    expect(server.saveTaskSchedule).toHaveBeenLastCalledWith(
      't1',
      { type: 'cron', expression: '*/15 * * * *', timeZone: 'Asia/Shanghai' },
      true,
    )
    expect(
      await within(region).findByText('Cron */15 * * * *（Asia/Shanghai）'),
    ).toBeInTheDocument()
    await waitFor(() => expect(getTaskDetail).toHaveBeenCalledTimes(5))
    expect(server.getTaskSchedule).toHaveBeenCalledTimes(4)
  })

  it('启停计划调用真实接口并经权威回读更新；失败保留原状态并回显原因', async () => {
    const { port, server, getTaskDetail } = schedulePort(taskScheduleSnapshot())
    renderTask(port)
    await screen.findByRole('button', { name: '停用计划' })
    const region = scheduleRegion()

    fireEvent.click(within(region).getByRole('button', { name: '停用计划' }))
    await waitFor(() => expect(server.setTaskScheduleEnabled).toHaveBeenCalledWith('t1', false))
    expect(await within(region).findByText('计划已停用。')).toBeInTheDocument()
    await waitFor(() => expect(within(region).getByText('已停用')).toBeInTheDocument())
    expect(within(region).getByRole('button', { name: '启用计划' })).toBeInTheDocument()
    await waitFor(() => expect(server.getTaskSchedule).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(getTaskDetail).toHaveBeenCalledTimes(2))
    expect(within(region).queryByTitle(SAMPLE_TIME)).toBeNull()

    server.setTaskScheduleEnabled.mockRejectedValueOnce(
      Object.assign(new Error('application is shutting down'), {
        code: 'unavailable',
        detail: 'shutting_down',
        retryable: false,
      }),
    )
    fireEvent.click(within(region).getByRole('button', { name: '启用计划' }))
    expect(
      await within(region).findByText('启用计划失败：application is shutting down'),
    ).toBeInTheDocument()
    expect(within(region).getByRole('button', { name: '启用计划' })).toBeInTheDocument()
    expect(server.getTaskSchedule).toHaveBeenCalledTimes(1)

    fireEvent.click(within(region).getByRole('button', { name: '启用计划' }))
    await waitFor(() => expect(server.setTaskScheduleEnabled).toHaveBeenLastCalledWith('t1', true))
    expect(await within(region).findByText('计划已启用。')).toBeInTheDocument()
    expect(await within(region).findByText('已启用')).toBeInTheDocument()
    expect(within(region).getByRole('button', { name: '停用计划' })).toBeInTheDocument()
    await waitFor(() => expect(getTaskDetail).toHaveBeenCalledTimes(3))
  })

  it('删除计划需要二次确认；确认后删除并回读为空', async () => {
    const { port, server, getTaskDetail } = schedulePort(taskScheduleSnapshot())
    renderTask(port)
    await screen.findByRole('button', { name: '删除计划' })
    const region = scheduleRegion()

    fireEvent.click(within(region).getByRole('button', { name: '删除计划' }))
    const confirm = within(region).getByRole('group', { name: '确认删除计划' })
    expect(
      within(confirm).getByText('删除后该任务不再按计划触发；已保存的触发记录不受影响。此操作不可撤销。'),
    ).toBeInTheDocument()
    expect(server.deleteTaskSchedule).not.toHaveBeenCalled()

    fireEvent.click(within(confirm).getByRole('button', { name: '取消' }))
    expect(within(region).queryByRole('group', { name: '确认删除计划' })).toBeNull()
    expect(server.deleteTaskSchedule).not.toHaveBeenCalled()

    fireEvent.click(within(region).getByRole('button', { name: '删除计划' }))
    fireEvent.click(within(region).getByRole('button', { name: '确认删除计划' }))
    await waitFor(() => expect(server.deleteTaskSchedule).toHaveBeenCalledWith('t1'))
    expect(await within(region).findByText('计划已删除。')).toBeInTheDocument()
    await waitFor(() => expect(within(region).getByText('未设置计划')).toBeInTheDocument())
    expect(within(region).queryByRole('button', { name: '删除计划' })).toBeNull()
    expect((within(region).getByLabelText('计划类型') as HTMLSelectElement).value).toBe('daily')
    expect((within(region).getByLabelText('本地时间') as HTMLInputElement).value).toBe('09:00:00')
    expect(within(region).getByRole('checkbox', { name: '启用此计划' })).toBeChecked()
    await waitFor(() => expect(server.getTaskSchedule).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(getTaskDetail).toHaveBeenCalledTimes(2))
  })

  it('删除时后端返回 deleted=false 提示计划已不存在并回读', async () => {
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(
        taskDetail({
          schedule: {
            scheduleId: 'sch-1',
            spec: { type: 'daily', localTime: '09:00:00', timeZone: 'UTC' },
            enabled: true,
            lastOccurrenceUtc: null,
            nextOccurrenceUtc: SAMPLE_TIME,
          },
        }),
      ),
      getTaskSchedule: vi.fn().mockResolvedValue(null),
      deleteTaskSchedule: vi
        .fn()
        .mockResolvedValue(taskScheduleDeleteResult({ deleted: false, revision: 4 })),
    })
    renderTask(port)
    await screen.findByRole('button', { name: '删除计划' })
    const region = scheduleRegion()
    fireEvent.click(within(region).getByRole('button', { name: '删除计划' }))
    fireEvent.click(within(region).getByRole('button', { name: '确认删除计划' }))
    expect(
      await within(region).findByText('计划已不存在，已重新读取计划状态。'),
    ).toBeInTheDocument()
    await waitFor(() => expect(within(region).getByText('未设置计划')).toBeInTheDocument())
  })

  it('保存失败与权威回读失败分别回显，且不伪造已保存状态', async () => {
    const denied = Object.assign(new Error('registration `demo.orders` is not trusted'), {
      code: 'forbidden',
      detail: 'trust_required',
      retryable: false,
    })
    const port = pagesPort({
      saveTaskSchedule: vi.fn().mockRejectedValue(denied),
      getTaskSchedule: vi.fn().mockResolvedValue(null),
    })
    const first = renderTask(port)
    await screen.findByRole('button', { name: '保存计划' })
    let region = scheduleRegion()
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))
    expect(
      await within(region).findByText('保存计划失败：registration `demo.orders` is not trusted'),
    ).toBeInTheDocument()
    expect(within(region).getByText('未设置计划')).toBeInTheDocument()
    expect(port.getTaskSchedule).not.toHaveBeenCalled()
    expect(port.getTaskDetail).toHaveBeenCalledTimes(1)
    first.unmount()

    // 保存成功但权威回读失败：给出警告，并以本次保存返回的状态保持界面一致，同时仍刷新任务详情
    const server = scheduleServer(null)
    const getTaskSchedule = vi.fn().mockRejectedValueOnce(new Error('计划读取超时'))
    const getTaskDetail = vi.fn(async () => scheduleDetail(server.snapshot()))
    const port2 = pagesPort({
      getTaskDetail,
      getTaskSchedule,
      saveTaskSchedule: server.saveTaskSchedule,
    })
    renderTask(port2)
    await screen.findByRole('button', { name: '保存计划' })
    region = scheduleRegion()
    fireEvent.change(within(region).getByLabelText('本地时间'), { target: { value: '07:00' } })
    fireEvent.change(within(region).getByLabelText('时区（IANA）'), { target: { value: 'UTC' } })
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))
    expect(
      await within(region).findByText(
        '操作已提交，但重新读取权威计划失败：计划读取超时',
      ),
    ).toBeInTheDocument()
    await waitFor(() => expect(server.saveTaskSchedule).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(getTaskDetail).toHaveBeenCalledTimes(2))
    // 使用本次操作返回的快照保持基线一致，而不是保留未保存的草稿
    expect(await within(region).findByText('每天 07:00:00（UTC）')).toBeInTheDocument()
    expect(within(region).getByText('已启用')).toBeInTheDocument()
  })

  it('避免重复提交：预览与保存进行中忽略重复点击', async () => {
    const previews: Array<{ resolve: (value: TaskSchedulePreview) => void }> = []
    const previewTaskSchedule = vi.fn(
      () =>
        new Promise<TaskSchedulePreview>((resolve) => {
          previews.push({ resolve })
        }),
    )
    const deferredSave: { resolve?: (value: TaskScheduleSnapshot) => void } = {}
    const saveTaskSchedule = vi.fn(
      () =>
        new Promise<TaskScheduleSnapshot>((resolve) => {
          deferredSave.resolve = resolve
        }),
    )
    const getTaskSchedule = vi.fn().mockResolvedValue(null)
    const port = pagesPort({ previewTaskSchedule, saveTaskSchedule, getTaskSchedule })
    const view = renderTask(port)
    await screen.findByRole('button', { name: '保存计划' })
    const region = scheduleRegion()

    const previewButton = within(region).getByRole('button', { name: '预览未来 5 次' })
    fireEvent.click(previewButton)
    fireEvent.click(previewButton)
    expect(previewTaskSchedule).toHaveBeenCalledTimes(1)
    expect(within(region).getByRole('button', { name: '正在生成预览…' })).toBeDisabled()
    await act(async () => {
      previews[0].resolve(taskSchedulePreview())
    })
    expect(await screen.findByRole('region', { name: '未来 5 次执行预览' })).toBeInTheDocument()

    const saveButton = within(region).getByRole('button', { name: '保存计划' })
    fireEvent.click(saveButton)
    fireEvent.click(saveButton)
    expect(saveTaskSchedule).toHaveBeenCalledTimes(1)
    expect(within(region).getByRole('button', { name: '正在保存计划…' })).toBeDisabled()
    await act(async () => {
      deferredSave.resolve?.(taskScheduleSnapshot())
    })
    await waitFor(() => expect(getTaskSchedule).toHaveBeenCalledTimes(1))
    expect(await within(region).findByText('计划已保存。')).toBeInTheDocument()
    view.unmount()
  })
})

describe('计划模型校验（纯函数）', () => {
  const formOf = (patch: Partial<ScheduleFormState>): ScheduleFormState => ({
    ...scheduleToForm(null),
    timeZone: 'Asia/Shanghai',
    ...patch,
  })

  it('每日/每周/Cron：时间归一化为 HH:MM:SS，并校验时间、时区与 Cron 字段数', () => {
    expect(buildScheduleSpec(formOf({ kind: 'daily', localTime: '09:05' }))).toEqual({
      ok: true,
      spec: { type: 'daily', localTime: '09:05:00', timeZone: 'Asia/Shanghai' },
    })
    expect(buildScheduleSpec(formOf({ kind: 'daily', localTime: '09:05:30' }))).toEqual({
      ok: true,
      spec: { type: 'daily', localTime: '09:05:30', timeZone: 'Asia/Shanghai' },
    })
    expect(buildScheduleSpec(formOf({ kind: 'weekly', localTime: '08:00', weekday: 'Fri' }))).toEqual({
      ok: true,
      spec: { type: 'weekly', localTime: '08:00:00', weekday: 'Fri', timeZone: 'Asia/Shanghai' },
    })
    for (const bad of ['', '9:05', '24:00', '09:60', '09:00:60', 'abc']) {
      const result = buildScheduleSpec(formOf({ localTime: bad }))
      expect(result.ok).toBe(false)
      if (!result.ok) {
        expect(result.errors.localTime).toBe('请填写有效的本地时间（HH:MM 或 HH:MM:SS）。')
      }
    }
    const badZone = buildScheduleSpec(formOf({ timeZone: 'Bad/Zone' }))
    expect(badZone.ok).toBe(false)
    if (!badZone.ok) {
      expect(badZone.errors.timeZone).toBe('请填写有效的 IANA 时区，例如 Asia/Shanghai。')
    }
    expect(buildScheduleSpec(formOf({ timeZone: 'UTC' })).ok).toBe(true)
    expect(
      buildScheduleSpec(formOf({ kind: 'cron', cronExpression: '0  9\t* * *', timeZone: 'UTC' })),
    ).toEqual({ ok: true, spec: { type: 'cron', expression: '0 9 * * *', timeZone: 'UTC' } })
    for (const bad of ['', '0 9 * *', '0 9 * * * *']) {
      const result = buildScheduleSpec(formOf({ kind: 'cron', cronExpression: bad, timeZone: 'UTC' }))
      expect(result.ok).toBe(false)
      if (!result.ok) {
        expect(result.errors.cron).toBe('Cron 表达式必须是 5 个字段：分钟 小时 日 月 星期。')
      }
    }
  })

  it('固定间隔：周期不少于 60 秒，锚点转换为 UTC，不需要时区', () => {
    const anchorLocal = '2026-12-30T09:00:00'
    expect(
      buildScheduleSpec(
        formOf({
          kind: 'interval',
          intervalPeriodSeconds: '60',
          intervalAnchorLocal: anchorLocal,
          timeZone: '',
        }),
      ),
    ).toEqual({
      ok: true,
      spec: { type: 'interval', anchorAt: new Date(anchorLocal).toISOString(), periodSecs: 60 },
    })
    const tooSmall = buildScheduleSpec(
      formOf({ kind: 'interval', intervalPeriodSeconds: '59', intervalAnchorLocal: anchorLocal }),
    )
    expect(tooSmall.ok).toBe(false)
    if (!tooSmall.ok) {
      expect(tooSmall.errors.intervalPeriod).toBe('间隔周期必须是不小于 60 的整数秒。')
    }
    for (const bad of ['', 'abc', '2026-12-30', '2026-12-30T25:00:00']) {
      const result = buildScheduleSpec(
        formOf({ kind: 'interval', intervalPeriodSeconds: '60', intervalAnchorLocal: bad }),
      )
      expect(result.ok).toBe(false)
      if (!result.ok) {
        expect(result.errors.intervalAnchor).toBe('请填写有效的首次触发起点。')
      }
    }
  })

  it('scheduleToForm 还原已保存的计划并提供默认值', () => {
    expect(
      scheduleToForm({ type: 'weekly', localTime: '08:15:00', weekday: 'Fri', timeZone: 'UTC' }),
    ).toMatchObject({ kind: 'weekly', localTime: '08:15:00', weekday: 'Fri', timeZone: 'UTC' })
    const interval = scheduleToForm({
      type: 'interval',
      anchorAt: '2026-12-30T01:00:00.000Z',
      periodSecs: 900,
    })
    expect(interval.kind).toBe('interval')
    expect(interval.intervalPeriodSeconds).toBe('900')
    expect(new Date(interval.intervalAnchorLocal).toISOString()).toBe(
      '2026-12-30T01:00:00.000Z',
    )
    expect(
      scheduleToForm({ type: 'cron', expression: '*/15 * * * *', timeZone: 'Asia/Shanghai' }),
    ).toMatchObject({ kind: 'cron', cronExpression: '*/15 * * * *', timeZone: 'Asia/Shanghai' })
    const none = scheduleToForm(null)
    expect(none).toMatchObject({ kind: 'daily', localTime: '09:00:00', weekday: 'Mon' })
    expect(none.timeZone.length).toBeGreaterThan(0)
  })
})

describe('任务策略编辑', () => {
  function detailWithPolicy(policy: TaskPolicyDto, overrides: Partial<TaskDetail> = {}): TaskDetail {
    return taskDetail({ policy, ...overrides })
  }

  it('展示当前策略；仅在重叠策略为允许并行时显示最大并行实例上限', async () => {
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(detailWithPolicy(taskPolicyDto())),
    })
    renderTask(port)
    await screen.findByRole('button', { name: '保存任务策略' })
    const region = policyRegion()

    const overlap = within(region).getByLabelText('重叠策略') as HTMLSelectElement
    expect(overlap.value).toBe('skip')
    expect(Array.from(overlap.options).map((option) => option.textContent)).toEqual([
      '跳过（默认）',
      '排队一次',
      '允许并行',
    ])
    expect((within(region).getByLabelText('超时（秒）') as HTMLInputElement).value).toBe('')
    expect((within(region).getByLabelText('最大重试次数') as HTMLInputElement).value).toBe('0')
    expect((within(region).getByLabelText('重试间隔（秒）') as HTMLInputElement).value).toBe('30')
    expect((within(region).getByLabelText('停止宽限期（秒）') as HTMLInputElement).value).toBe('10')
    expect(within(region).queryByLabelText('最大并行实例上限')).toBeNull()

    fireEvent.change(overlap, { target: { value: 'parallel' } })
    expect((within(region).getByLabelText('最大并行实例上限') as HTMLInputElement).value).toBe('4')
    fireEvent.change(overlap, { target: { value: 'queue_one' } })
    expect(within(region).queryByLabelText('最大并行实例上限')).toBeNull()
  })

  it('展示已保存的超时、重试与并行上限值', async () => {
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(
        detailWithPolicy(
          taskPolicyDto({
            overlapPolicy: 'parallel',
            maxParallelExecutions: 6,
            timeoutSeconds: 120,
            maxRetries: 2,
            retryIntervalSeconds: 15,
            stopGraceSeconds: 20,
          }),
        ),
      ),
    })
    renderTask(port)
    await screen.findByRole('button', { name: '保存任务策略' })
    const region = policyRegion()
    expect((within(region).getByLabelText('最大并行实例上限') as HTMLInputElement).value).toBe('6')
    expect((within(region).getByLabelText('超时（秒）') as HTMLInputElement).value).toBe('120')
    expect((within(region).getByLabelText('最大重试次数') as HTMLInputElement).value).toBe('2')
    expect((within(region).getByLabelText('重试间隔（秒）') as HTMLInputElement).value).toBe('15')
    expect((within(region).getByLabelText('停止宽限期（秒）') as HTMLInputElement).value).toBe('20')
  })

  it('本地校验边界并阻止无效提交；边界内合法值可提交', async () => {
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(detailWithPolicy(taskPolicyDto())),
    })
    renderTask(port)
    await screen.findByRole('button', { name: '保存任务策略' })
    const region = policyRegion()
    const save = () => fireEvent.click(within(region).getByRole('button', { name: '保存任务策略' }))

    fireEvent.change(within(region).getByLabelText('超时（秒）'), { target: { value: '0' } })
    save()
    expect(
      within(region).getByText('超时必须在 1–604800 秒之间，留空表示不限制。'),
    ).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('超时（秒）'), { target: { value: '604801' } })
    save()
    expect(
      within(region).getByText('超时必须在 1–604800 秒之间，留空表示不限制。'),
    ).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('超时（秒）'), { target: { value: '' } })

    fireEvent.change(within(region).getByLabelText('最大重试次数'), { target: { value: '11' } })
    save()
    expect(within(region).getByText('最大重试次数必须在 0–10 之间。')).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('最大重试次数'), { target: { value: '10' } })

    fireEvent.change(within(region).getByLabelText('重试间隔（秒）'), { target: { value: '0' } })
    save()
    expect(within(region).getByText('重试间隔必须在 1–86400 秒之间。')).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('重试间隔（秒）'), { target: { value: '86401' } })
    save()
    expect(within(region).getByText('重试间隔必须在 1–86400 秒之间。')).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('重试间隔（秒）'), { target: { value: '30' } })

    fireEvent.change(within(region).getByLabelText('停止宽限期（秒）'), { target: { value: '0' } })
    save()
    expect(within(region).getByText('停止宽限期必须在 1–300 秒之间。')).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('停止宽限期（秒）'), { target: { value: '301' } })
    save()
    expect(within(region).getByText('停止宽限期必须在 1–300 秒之间。')).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('停止宽限期（秒）'), { target: { value: '10' } })

    fireEvent.change(within(region).getByLabelText('重叠策略'), { target: { value: 'parallel' } })
    fireEvent.change(within(region).getByLabelText('最大并行实例上限'), { target: { value: '17' } })
    save()
    expect(within(region).getByText('最大并行实例上限必须在 1–16 之间。')).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('最大并行实例上限'), { target: { value: '0' } })
    save()
    expect(within(region).getByText('最大并行实例上限必须在 1–16 之间。')).toBeInTheDocument()
    expect(port.updateTaskPolicy).not.toHaveBeenCalled()

    fireEvent.change(within(region).getByLabelText('最大并行实例上限'), { target: { value: '16' } })
    fireEvent.change(within(region).getByLabelText('最大重试次数'), { target: { value: '10' } })
    fireEvent.change(within(region).getByLabelText('超时（秒）'), { target: { value: '604800' } })
    fireEvent.change(within(region).getByLabelText('重试间隔（秒）'), { target: { value: '86400' } })
    fireEvent.change(within(region).getByLabelText('停止宽限期（秒）'), { target: { value: '300' } })
    save()
    await waitFor(() =>
      expect(port.updateTaskPolicy).toHaveBeenCalledWith('t1', {
        timeoutSeconds: 604800,
        maxRetries: 10,
        retryIntervalSeconds: 86400,
        stopGraceSeconds: 300,
        overlapPolicy: 'parallel',
        maxParallelExecutions: 16,
      }),
    )
  })

  it('保存策略后采用后端回执并据任务详情权威回读', async () => {
    const firstDetail = taskDetail({ policy: taskPolicyDto() })
    const secondDetail = taskDetail({
      revision: 3,
      policy: taskPolicyDto({
        timeoutSeconds: null,
        maxRetries: 4,
        retryIntervalSeconds: 15,
        stopGraceSeconds: 25,
        overlapPolicy: 'queue_one',
        maxParallelExecutions: 4,
      }),
    })
    const getTaskDetail = vi
      .fn()
      .mockResolvedValueOnce(firstDetail)
      .mockResolvedValue(secondDetail)
    const updateTaskPolicy = vi.fn(async (_id: string, policy: TaskPolicyDto) =>
      taskPolicySnapshot({ revision: 5, policy }),
    )
    const port = pagesPort({ getTaskDetail, updateTaskPolicy })
    renderTask(port)
    await screen.findByRole('button', { name: '保存任务策略' })
    const region = policyRegion()

    fireEvent.change(within(region).getByLabelText('重叠策略'), {
      target: { value: 'queue_one' },
    })
    fireEvent.change(within(region).getByLabelText('超时（秒）'), { target: { value: '120' } })
    fireEvent.change(within(region).getByLabelText('最大重试次数'), { target: { value: '2' } })
    fireEvent.change(within(region).getByLabelText('重试间隔（秒）'), { target: { value: '15' } })
    fireEvent.change(within(region).getByLabelText('停止宽限期（秒）'), {
      target: { value: '20' },
    })
    fireEvent.click(within(region).getByRole('button', { name: '保存任务策略' }))

    await waitFor(() => expect(updateTaskPolicy).toHaveBeenCalledTimes(1))
    expect(updateTaskPolicy).toHaveBeenCalledWith('t1', {
      timeoutSeconds: 120,
      maxRetries: 2,
      retryIntervalSeconds: 15,
      stopGraceSeconds: 20,
      overlapPolicy: 'queue_one',
      maxParallelExecutions: 4,
    })
    expect(await within(region).findByText('任务策略已保存。')).toBeInTheDocument()
    await waitFor(() => expect(getTaskDetail).toHaveBeenCalledTimes(2))
    // 权威回读后的值覆盖表单
    await waitFor(() =>
      expect((within(region).getByLabelText('最大重试次数') as HTMLInputElement).value).toBe('4'),
    )
    expect((within(region).getByLabelText('超时（秒）') as HTMLInputElement).value).toBe('')
    expect((within(region).getByLabelText('停止宽限期（秒）') as HTMLInputElement).value).toBe('25')
  })

  it('后端拒绝时回显原因并保留输入；保存进行中忽略重复点击', async () => {
    const forbidden = Object.assign(new Error('registration `demo.orders` is not trusted'), {
      code: 'forbidden',
      detail: 'trust_required',
      retryable: false,
    })
    const getTaskDetail = vi.fn().mockResolvedValue(taskDetail({ policy: taskPolicyDto() }))
    const updateTaskPolicy = vi.fn().mockRejectedValueOnce(forbidden)
    const port = pagesPort({ getTaskDetail, updateTaskPolicy })
    const first = renderTask(port)
    await screen.findByRole('button', { name: '保存任务策略' })
    let region = policyRegion()
    fireEvent.change(within(region).getByLabelText('最大重试次数'), { target: { value: '3' } })
    fireEvent.click(within(region).getByRole('button', { name: '保存任务策略' }))
    expect(
      await within(region).findByText(
        '保存任务策略失败：registration `demo.orders` is not trusted',
      ),
    ).toBeInTheDocument()
    expect((within(region).getByLabelText('最大重试次数') as HTMLInputElement).value).toBe('3')
    expect(getTaskDetail).toHaveBeenCalledTimes(1)
    first.unmount()

    const deferred: { resolve?: (value: ReturnType<typeof taskPolicySnapshot>) => void } = {}
    const pendingUpdate = vi.fn(
      () =>
        new Promise<ReturnType<typeof taskPolicySnapshot>>((resolve) => {
          deferred.resolve = resolve
        }),
    )
    const port2 = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(taskDetail({ policy: taskPolicyDto() })),
      updateTaskPolicy: pendingUpdate,
    })
    renderTask(port2)
    await screen.findByRole('button', { name: '保存任务策略' })
    region = policyRegion()
    const save = within(region).getByRole('button', { name: '保存任务策略' })
    fireEvent.click(save)
    fireEvent.click(save)
    expect(pendingUpdate).toHaveBeenCalledTimes(1)
    expect(within(region).getByRole('button', { name: '正在保存任务策略…' })).toBeDisabled()
    await act(async () => {
      deferred.resolve?.(taskPolicySnapshot())
    })
    expect(await within(region).findByText('任务策略已保存。')).toBeInTheDocument()
  })
})

describe('任务策略模型校验（纯函数）', () => {
  const base = taskPolicyToForm(taskPolicyDto())
  const build = (patch: Partial<typeof base>) => buildTaskPolicy({ ...base, ...patch })

  it('边界：超时可空或 1–604800、重试 0–10、间隔 1–86400、宽限 1–300、并行 1–16', () => {
    expect(build({})).toMatchObject({
      ok: true,
      policy: {
        timeoutSeconds: null,
        maxRetries: 0,
        retryIntervalSeconds: 30,
        stopGraceSeconds: 10,
        overlapPolicy: 'skip',
        maxParallelExecutions: 4,
      },
    })
    expect(build({ timeoutSeconds: '1' })).toMatchObject({
      ok: true,
      policy: { timeoutSeconds: 1 },
    })
    expect(build({ timeoutSeconds: '604800' }).ok).toBe(true)
    expect(build({ timeoutSeconds: '604801' })).toMatchObject({
      ok: false,
      errors: { timeoutSeconds: '超时必须在 1–604800 秒之间，留空表示不限制。' },
    })
    expect(build({ timeoutSeconds: '0' }).ok).toBe(false)
    expect(build({ timeoutSeconds: '1.5' }).ok).toBe(false)
    expect(build({ timeoutSeconds: 'abc' }).ok).toBe(false)
    expect(build({ maxRetries: '10' }).ok).toBe(true)
    expect(build({ maxRetries: '11' })).toMatchObject({
      ok: false,
      errors: { maxRetries: '最大重试次数必须在 0–10 之间。' },
    })
    expect(build({ maxRetries: '-1' }).ok).toBe(false)
    expect(build({ retryIntervalSeconds: '1' }).ok).toBe(true)
    expect(build({ retryIntervalSeconds: '86400' }).ok).toBe(true)
    expect(build({ retryIntervalSeconds: '86401' }).ok).toBe(false)
    expect(build({ stopGraceSeconds: '1' }).ok).toBe(true)
    expect(build({ stopGraceSeconds: '300' }).ok).toBe(true)
    expect(build({ stopGraceSeconds: '301' }).ok).toBe(false)
    expect(build({ overlapPolicy: 'parallel', maxParallelExecutions: '1' }).ok).toBe(true)
    expect(build({ overlapPolicy: 'parallel', maxParallelExecutions: '16' }).ok).toBe(true)
    expect(build({ overlapPolicy: 'parallel', maxParallelExecutions: '17' })).toMatchObject({
      ok: false,
      errors: { maxParallel: '最大并行实例上限必须在 1–16 之间。' },
    })
    expect(build({ overlapPolicy: 'parallel', maxParallelExecutions: '0' }).ok).toBe(false)
    // 非并行时忽略无效并行值并回退为默认 4；合法值原样保留
    expect(build({ overlapPolicy: 'skip', maxParallelExecutions: '0' })).toMatchObject({
      ok: true,
      policy: { maxParallelExecutions: 4 },
    })
    expect(build({ overlapPolicy: 'queue_one', maxParallelExecutions: '6' })).toMatchObject({
      ok: true,
      policy: { maxParallelExecutions: 6 },
    })
  })
})
