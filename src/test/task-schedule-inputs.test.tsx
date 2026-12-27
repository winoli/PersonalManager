import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type { ScheduleSpec, TaskDetail, TaskScheduleSnapshot } from '@/api/client'
import {
  defaultDraft,
  parseInputSpecs,
  scheduledInputsDraft,
  validateScheduledInputs,
} from '@/components/pages/inputModel'
import type { ShellPort } from '@/components/shell/contracts'
import {
  SAMPLE_TIME,
  navSnapshot,
  pagesPort,
  renderApp,
  taskDetail,
  taskScheduleSnapshot,
} from './helpers'

function renderTask(port: ReturnType<typeof pagesPort>) {
  return renderApp(
    { loadNavigation: vi.fn().mockResolvedValue(navSnapshot()) } as ShellPort,
    '/tasks/t1',
    { pagesPort: port },
  )
}

function scheduleRegion(): HTMLElement {
  return screen.getByRole('region', { name: '计划' })
}

function presetGroup(): HTMLElement {
  return within(scheduleRegion()).getByRole('group', { name: '计划参数预设' })
}

function enableWarning(): HTMLElement {
  const warning = scheduleRegion().querySelector('#pm-schedule-enable-warning')
  if (!warning) throw new Error('enable warning not rendered')
  return warning as HTMLElement
}

const SPEC_QUERY = { key: 'query', label: '查询', type: 'string', required: true }

const SPEC_TOKEN_REQUIRED = {
  key: 'token',
  label: '令牌',
  type: 'string',
  secret: true,
  required: true,
  default: 'secret-default-must-not-render',
}

const DAILY_UTC: ScheduleSpec = { type: 'daily', localTime: '09:00:00', timeZone: 'UTC' }

function detailWith(
  inputSpecs: unknown[],
  scheduledInputs: unknown = null,
  overrides: Partial<TaskDetail> = {},
): TaskDetail {
  return taskDetail({ inputSpecs, scheduledInputs, ...overrides })
}

function scheduleFromSnapshot(snapshot: TaskScheduleSnapshot | null) {
  return snapshot
    ? {
        scheduleId: snapshot.scheduleId,
        spec: snapshot.spec,
        enabled: snapshot.enabled,
        lastOccurrenceUtc: snapshot.lastOccurrenceUtc,
        nextOccurrenceUtc: snapshot.nextOccurrenceUtc,
      }
    : {
        scheduleId: null,
        spec: null,
        enabled: false,
        lastOccurrenceUtc: null,
        nextOccurrenceUtc: null,
      }
}

/** 模拟后端：保存写入计划与预设，供 getTaskSchedule 权威回读。 */
function scheduleServer(initial: TaskScheduleSnapshot | null = null) {
  let current = initial
  let revision = initial?.revision ?? 2
  const getTaskSchedule = vi.fn(async (): Promise<TaskScheduleSnapshot | null> => current)
  const saveTaskSchedule = vi.fn(
    async (
      _id: string,
      spec: ScheduleSpec,
      enabled?: boolean | null,
      scheduledInputs?: Record<string, unknown> | null,
    ): Promise<TaskScheduleSnapshot> => {
      revision += 1
      const isEnabled = enabled ?? true
      const preset =
        scheduledInputs === undefined || scheduledInputs === null
          ? current?.scheduledInputs ?? null
          : scheduledInputs
      const next: TaskScheduleSnapshot = {
        revision,
        scheduleId: current?.scheduleId ?? 'sch-1',
        registrationId: 't1',
        spec,
        enabled: isEnabled,
        lastScheduledAt: current?.lastScheduledAt ?? null,
        lastOccurrenceUtc: current?.lastOccurrenceUtc ?? null,
        nextOccurrenceUtc: isEnabled ? SAMPLE_TIME : null,
        scheduledInputs: preset,
      }
      current = next
      return next
    },
  )
  return { getTaskSchedule, saveTaskSchedule, snapshot: () => current }
}

describe('任务计划 · 参数预设编辑', () => {
  it('渲染受控预设控件：非敏感项可由已保存预设回填，敏感项只读提示且不回显任何值', async () => {
    const specs = [
      { ...SPEC_QUERY, maxLength: 12 },
      SPEC_TOKEN_REQUIRED,
      { key: 'note', label: '备注', type: 'text' },
    ]
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(
        detailWith(specs, {
          query: 'backup',
          note: 'nightly',
          token: 'stored-secret-must-not-render',
        }),
      ),
      getTaskSchedule: vi.fn().mockResolvedValue(null),
    })
    renderTask(port)

    await screen.findByRole('group', { name: '计划参数预设' })
    const group = presetGroup()
    const query = within(group).getByLabelText(/查询/) as HTMLInputElement
    expect(query.value).toBe('backup')
    expect(query).toHaveAttribute('id', 'pm-schedule-input-query')
    expect(query).toBeEnabled()

    const note = within(group).getByLabelText(/备注/) as HTMLTextAreaElement
    expect(note.value).toBe('nightly')
    expect(note).toBeEnabled()

    const token = within(group).getByLabelText(/令牌/) as HTMLInputElement
    expect(token).toHaveAttribute('id', 'pm-schedule-input-token')
    expect(token).toHaveAttribute('type', 'password')
    expect(token).toBeDisabled()
    expect(token.value).toBe('')
    expect(within(group).getByText('敏感参数不支持保存计划预设')).toBeInTheDocument()
    expect(within(group).queryByRole('button', { name: '显示内容' })).toBeNull()
    expect(within(group).queryByRole('button', { name: '隐藏内容' })).toBeNull()

    // 运行表单与计划预设表单使用不同控件 id 且互不回显对方的值。
    const runGroup = screen.getByRole('group', { name: '运行参数' })
    const runQuery = within(runGroup).getByLabelText(/查询/) as HTMLInputElement
    expect(runQuery).toHaveAttribute('id', 'pm-task-input-query')
    expect(runQuery.value).toBe('')
    expect((within(runGroup).getByLabelText(/令牌/) as HTMLInputElement).value).toBe('')

    const html = document.body.innerHTML
    expect(html).not.toContain('stored-secret-must-not-render')
    expect(html).not.toContain('secret-default-must-not-render')
  })

  it('必填未满足或含必填敏感项：启用开关旁说明原因，勾选启用时拒绝提交；停用可保存但不提交预设', async () => {
    const specs = [
      SPEC_QUERY,
      SPEC_TOKEN_REQUIRED,
      { key: 'force', label: '强制', type: 'boolean', required: true },
    ]
    const server = scheduleServer(null)
    const getTaskDetail = vi.fn().mockResolvedValue(detailWith(specs))
    const port = pagesPort({
      getTaskDetail,
      getTaskSchedule: server.getTaskSchedule,
      saveTaskSchedule: server.saveTaskSchedule,
    })
    renderTask(port)

    await screen.findByRole('group', { name: '计划参数预设' })
    const region = scheduleRegion()
    const enable = within(region).getByRole('checkbox', { name: '启用此计划' })
    expect(enable).toBeChecked()
    expect(enable).toHaveAccessibleDescription(/当前计划无法启用/)

    const warning = enableWarning()
    expect(warning).toHaveTextContent('当前计划无法启用：')
    expect(warning).toHaveTextContent('必填参数「查询」（query）既无默认值也未填写计划预设，无法启用计划。')
    expect(warning).toHaveTextContent('必填敏感参数「令牌」（token）不支持保存计划预设，无法启用计划。')
    expect(warning).not.toHaveTextContent('强制')

    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))
    expect(await within(region).findByRole('alert')).toHaveTextContent('无法启用计划：')
    expect(server.saveTaskSchedule).not.toHaveBeenCalled()
    expect(server.getTaskSchedule).not.toHaveBeenCalled()
    expect(getTaskDetail).toHaveBeenCalledTimes(1)

    // 填写查询后只剩必填敏感项阻断。
    fireEvent.change(within(presetGroup()).getByLabelText(/查询/), {
      target: { value: 'backup' },
    })
    expect(enableWarning()).not.toHaveTextContent('「查询」')
    expect(enableWarning()).toHaveTextContent('必填敏感参数「令牌」')
    expect(within(region).queryByRole('alert')).toBeNull()

    // 取消启用后可保存计划；必填项未满足时不提交预设对象（保留后端已存预设）。
    fireEvent.click(enable)
    expect(enable).not.toBeChecked()
    fireEvent.change(within(region).getByLabelText('时区（IANA）'), { target: { value: 'UTC' } })
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))

    await waitFor(() => expect(server.saveTaskSchedule).toHaveBeenCalledTimes(1))
    expect(server.saveTaskSchedule).toHaveBeenLastCalledWith('t1', DAILY_UTC, false, null)
    expect(await within(region).findByText('计划已保存，但必填项尚未满足，计划参数预设未更新。')).toBeInTheDocument()
    await waitFor(() => expect(server.getTaskSchedule).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(getTaskDetail).toHaveBeenCalledTimes(2))
    expect(within(region).getByText('已停用')).toBeInTheDocument()
    // 权威回读没有预设，草稿回到默认值，不伪造已保存预设。
    expect((within(presetGroup()).getByLabelText(/查询/) as HTMLInputElement).value).toBe('')
  })

  it('复用 inputModel 校验：非敏感字段错误就地显示并阻止保存，修正后提交已校验的非敏感值', async () => {
    const specs = [
      { ...SPEC_QUERY, maxLength: 8 },
      { key: 'count', label: '数量', type: 'number', integer: true, min: 1, max: 5 },
      {
        key: 'mode',
        label: '模式',
        type: 'select',
        options: [
          { value: 'fast', label: '快速' },
          { value: 'safe', label: '稳妥' },
        ],
      },
      { key: 'token', label: '令牌', type: 'string', secret: true },
    ]
    const server = scheduleServer(null)
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(detailWith(specs)),
      getTaskSchedule: server.getTaskSchedule,
      saveTaskSchedule: server.saveTaskSchedule,
    })
    renderTask(port)

    await screen.findByRole('group', { name: '计划参数预设' })
    const region = scheduleRegion()
    const group = presetGroup()
    fireEvent.change(within(region).getByLabelText('时区（IANA）'), { target: { value: 'UTC' } })
    // 未填必填项前在启用开关旁说明原因；选填敏感项不阻断启用。
    expect(enableWarning()).toHaveTextContent('必填参数「查询」（query）')
    expect(enableWarning()).not.toHaveTextContent('令牌')
    fireEvent.change(within(group).getByLabelText(/查询/), { target: { value: 'backup' } })
    expect(region.querySelector('#pm-schedule-enable-warning')).toBeNull()
    fireEvent.change(within(group).getByLabelText(/数量/), { target: { value: '9' } })
    expect(within(group).getByText('数值需在 1 到 5 之间。')).toBeInTheDocument()

    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))
    expect(
      await within(region).findByText('请先修正计划参数预设中的错误。'),
    ).toBeInTheDocument()
    expect(server.saveTaskSchedule).not.toHaveBeenCalled()

    fireEvent.change(within(group).getByLabelText(/数量/), { target: { value: '2.5' } })
    expect(within(group).getByText('必须为整数。')).toBeInTheDocument()
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))
    expect(server.saveTaskSchedule).not.toHaveBeenCalled()

    fireEvent.change(within(group).getByLabelText(/数量/), { target: { value: '2' } })
    fireEvent.change(within(group).getByLabelText(/模式/), { target: { value: 'safe' } })
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))

    await waitFor(() => expect(server.saveTaskSchedule).toHaveBeenCalledTimes(1))
    expect(server.saveTaskSchedule).toHaveBeenLastCalledWith('t1', DAILY_UTC, true, {
      query: 'backup',
      count: 2,
      mode: 'safe',
    })
    const submitted = server.saveTaskSchedule.mock.calls[0][3] as Record<string, unknown>
    expect(submitted).not.toHaveProperty('token')
    expect(await within(region).findByText('计划已保存。')).toBeInTheDocument()
  })

  it('保存后经 getTaskSchedule 权威回读覆盖草稿；提交值不含任何敏感键', async () => {
    const specs = [
      {
        key: 'query',
        label: '查询',
        type: 'string',
        required: true,
        default: 'default-query',
      },
      { key: 'token', label: '令牌', type: 'string', secret: true },
      { key: 'force', label: '强制', type: 'boolean' },
    ]
    const initialSnapshot = taskScheduleSnapshot({
      scheduledInputs: { query: 'stored-query', token: 'stored-secret-must-not-submit' },
    })
    const savedSnapshot = taskScheduleSnapshot({
      revision: 3,
      scheduledInputs: { query: 'server-authoritative', force: true },
    })
    const readbackSnapshot = taskScheduleSnapshot({
      revision: 4,
      scheduledInputs: { query: 'readback-authoritative', force: false },
    })
    const saveTaskSchedule = vi.fn().mockResolvedValue(savedSnapshot)
    const getTaskSchedule = vi.fn().mockResolvedValue(readbackSnapshot)
    const getTaskDetail = vi.fn().mockResolvedValue(
      detailWith(specs, initialSnapshot.scheduledInputs, {
        schedule: scheduleFromSnapshot(initialSnapshot),
      }),
    )
    const port = pagesPort({ getTaskDetail, getTaskSchedule, saveTaskSchedule })
    renderTask(port)

    await screen.findByRole('group', { name: '计划参数预设' })
    const region = scheduleRegion()
    expect((within(presetGroup()).getByLabelText(/查询/) as HTMLInputElement).value).toBe(
      'stored-query',
    )
    expect((within(presetGroup()).getByLabelText(/令牌/) as HTMLInputElement).value).toBe('')

    fireEvent.change(within(presetGroup()).getByLabelText(/查询/), {
      target: { value: 'draft-query' },
    })
    fireEvent.click(within(presetGroup()).getByRole('checkbox', { name: /强制/ }))
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))

    await waitFor(() => expect(saveTaskSchedule).toHaveBeenCalledTimes(1))
    expect(saveTaskSchedule).toHaveBeenLastCalledWith(
      't1',
      { type: 'daily', localTime: '09:00:00', timeZone: 'Asia/Shanghai' },
      true,
      { query: 'draft-query', force: true },
    )
    const submitted = saveTaskSchedule.mock.calls[0][3] as Record<string, unknown>
    expect(submitted).not.toHaveProperty('token')
    expect(JSON.stringify(saveTaskSchedule.mock.calls[0])).not.toContain(
      'stored-secret-must-not-submit',
    )

    await waitFor(() => expect(getTaskSchedule).toHaveBeenCalledTimes(1))
    expect(await within(region).findByText('计划已保存。')).toBeInTheDocument()
    // 回读返回的权威预设覆盖正在编辑的草稿。
    expect((within(presetGroup()).getByLabelText(/查询/) as HTMLInputElement).value).toBe(
      'readback-authoritative',
    )
    expect(within(presetGroup()).getByRole('checkbox', { name: /强制/ })).not.toBeChecked()
    await waitFor(() => expect(getTaskDetail).toHaveBeenCalledTimes(2))
  })

  it('权威回读失败时以保存回执的 scheduledInputs 保持基线并给出警告', async () => {
    const specs = [{ ...SPEC_QUERY, default: 'seed' }]
    const savedSnapshot = taskScheduleSnapshot({
      revision: 5,
      scheduledInputs: { query: 'saved-preset' },
    })
    const saveTaskSchedule = vi.fn().mockResolvedValue(savedSnapshot)
    const getTaskSchedule = vi.fn().mockRejectedValueOnce(new Error('计划读取超时'))
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(detailWith(specs)),
      getTaskSchedule,
      saveTaskSchedule,
    })
    renderTask(port)

    await screen.findByRole('group', { name: '计划参数预设' })
    const region = scheduleRegion()
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))
    await waitFor(() => expect(saveTaskSchedule).toHaveBeenCalledTimes(1))
    expect(
      await within(region).findByText('操作已提交，但重新读取权威计划失败：计划读取超时'),
    ).toBeInTheDocument()
    expect((within(presetGroup()).getByLabelText(/查询/) as HTMLInputElement).value).toBe(
      'saved-preset',
    )
  })

  it('schedule_inputs_unsatisfied / invalid_scheduled_inputs 错误原样回显且不伪造保存成功', async () => {
    const specs = [SPEC_QUERY, { key: 'token', label: '令牌', type: 'string', secret: true }]
    const detail = detailWith(specs)
    const rejected = Object.assign(
      new Error('required input `query` has neither a manifest default nor a scheduled preset'),
      { code: 'validation', detail: 'schedule_inputs_unsatisfied', retryable: false },
    )
    const saveTaskSchedule = vi.fn().mockRejectedValueOnce(rejected)
    const getTaskSchedule = vi.fn().mockResolvedValue(null)
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(detail),
      saveTaskSchedule,
      getTaskSchedule,
    })
    const first = renderTask(port)

    await screen.findByRole('group', { name: '计划参数预设' })
    let region = scheduleRegion()
    fireEvent.change(within(presetGroup()).getByLabelText(/查询/), {
      target: { value: 'backup' },
    })
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))
    expect(await within(region).findByRole('alert')).toHaveTextContent(
      '保存计划失败：required input `query` has neither a manifest default nor a scheduled preset',
    )
    expect(getTaskSchedule).not.toHaveBeenCalled()
    expect(within(region).getByText('未设置计划')).toBeInTheDocument()
    expect((within(presetGroup()).getByLabelText(/查询/) as HTMLInputElement).value).toBe('backup')
    first.unmount()

    const invalid = Object.assign(
      new Error('secret input `token` must not be stored in scheduledInputs'),
      { code: 'validation', detail: 'invalid_scheduled_inputs', retryable: false },
    )
    const saveTaskSchedule2 = vi.fn().mockRejectedValueOnce(invalid)
    const getTaskSchedule2 = vi.fn().mockResolvedValue(null)
    const port2 = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(detail),
      saveTaskSchedule: saveTaskSchedule2,
      getTaskSchedule: getTaskSchedule2,
    })
    renderTask(port2)

    await screen.findByRole('group', { name: '计划参数预设' })
    region = scheduleRegion()
    fireEvent.change(within(presetGroup()).getByLabelText(/查询/), {
      target: { value: 'backup' },
    })
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))
    expect(await within(region).findByRole('alert')).toHaveTextContent(
      '保存计划失败：secret input `token` must not be stored in scheduledInputs',
    )
    expect(getTaskSchedule2).not.toHaveBeenCalled()
    expect(within(region).getByText('未设置计划')).toBeInTheDocument()
  })

  it('已保存计划的启用开关以真实 IPC 为准：schedule_inputs_unsatisfied 原样回显且不伪造已启用', async () => {
    const specs = [SPEC_QUERY]
    const initial = taskScheduleSnapshot({
      enabled: false,
      nextOccurrenceUtc: null,
      scheduledInputs: null,
    })
    const rejection = Object.assign(
      new Error('required input `query` has neither a manifest default nor a scheduled preset'),
      { code: 'validation', detail: 'schedule_inputs_unsatisfied', retryable: false },
    )
    const setTaskScheduleEnabled = vi.fn().mockRejectedValueOnce(rejection)
    const getTaskSchedule = vi.fn().mockResolvedValue(initial)
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(
        detailWith(specs, null, { schedule: scheduleFromSnapshot(initial) }),
      ),
      getTaskSchedule,
      setTaskScheduleEnabled,
    })
    renderTask(port)

    await screen.findByRole('group', { name: '计划参数预设' })
    const region = scheduleRegion()
    expect(within(region).getByText('已停用')).toBeInTheDocument()
    fireEvent.click(within(region).getByRole('button', { name: '启用计划' }))
    expect(
      await within(region).findByText(
        '启用计划失败：required input `query` has neither a manifest default nor a scheduled preset',
      ),
    ).toBeInTheDocument()
    expect(setTaskScheduleEnabled).toHaveBeenCalledWith('t1', true)
    expect(getTaskSchedule).not.toHaveBeenCalled()
    expect(within(region).getByText('已停用')).toBeInTheDocument()
    expect(within(region).getByRole('button', { name: '启用计划' })).toBeInTheDocument()
    // 表单侧同时说明无法启用的原因。
    expect(enableWarning()).toHaveTextContent('必填参数「查询」（query）')
  })

  it('没有声明输入的任务保持原有保存调用（不发送 scheduledInputs 参数）且不显示预设区', async () => {
    const server = scheduleServer(null)
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(taskDetail()),
      getTaskSchedule: server.getTaskSchedule,
      saveTaskSchedule: server.saveTaskSchedule,
    })
    renderTask(port)
    await screen.findByRole('button', { name: '保存计划' })
    const region = scheduleRegion()
    expect(within(region).queryByRole('group', { name: '计划参数预设' })).toBeNull()
    fireEvent.click(within(region).getByRole('button', { name: '保存计划' }))
    await waitFor(() => expect(server.saveTaskSchedule).toHaveBeenCalledTimes(1))
    expect(server.saveTaskSchedule.mock.calls[0]).toHaveLength(3)
    expect(await within(region).findByText('计划已保存。')).toBeInTheDocument()
  })
})

describe('计划参数预设模型（纯函数）', () => {
  it('scheduledInputsDraft：回填兼容的非敏感预设，忽略敏感键与不兼容类型', () => {
    const specs = parseInputSpecs([
      SPEC_QUERY,
      { key: 'flag', label: '强制', type: 'boolean', required: true },
      { key: 'unit', label: '单位', type: 'string', required: true, default: 'kg' },
      { key: 'token', label: '令牌', type: 'string', secret: true, default: 'leak' },
      { key: 'count', label: '数量', type: 'number', integer: true, min: 1, max: 5 },
    ])
    const empty = defaultDraft(specs)
    expect(empty).toMatchObject({ query: '', flag: false, unit: 'kg', token: '', count: '' })

    expect(
      scheduledInputsDraft(specs, {
        query: 'backup',
        flag: true,
        token: 'must-not-enter-draft',
        unknown: 'ignored',
        count: '3',
      }),
    ).toEqual({ query: 'backup', flag: true, unit: 'kg', token: '', count: '' })

    expect(scheduledInputsDraft(specs, { token: 'only-secret' })).toEqual(empty)
    expect(scheduledInputsDraft(specs, null)).toEqual(empty)
    expect(scheduledInputsDraft(specs, ['not', 'an', 'object'])).toEqual(empty)
  })

  it('validateScheduledInputs：必填缺失与必填敏感项是启用阻断，不是可填写字段错误', () => {
    const specs = parseInputSpecs([
      SPEC_QUERY,
      SPEC_TOKEN_REQUIRED,
      { key: 'flag', label: '强制', type: 'boolean', required: true },
      { key: 'unit', label: '单位', type: 'string', required: true, default: 'kg' },
    ])
    const draft = defaultDraft(specs)
    const initial = validateScheduledInputs(specs, draft)
    expect(initial.errors).toEqual({})
    expect(initial.payload).toBeNull()
    expect(initial.blockers).toEqual([
      { code: 'required_missing', key: 'query', label: '查询' },
      { code: 'required_secret', key: 'token', label: '令牌' },
    ])

    const queried = validateScheduledInputs(specs, { ...draft, query: 'backup' })
    expect(queried.errors).toEqual({})
    expect(queried.payload).toBeNull()
    expect(queried.blockers).toEqual([
      { code: 'required_secret', key: 'token', label: '令牌' },
    ])

    // 空字符串视为未提供；带默认值的必填项与布尔项不阻断启用。
    const blankQuery = validateScheduledInputs(specs, { ...draft, query: '' })
    expect(blankQuery.blockers.map((blocker) => blocker.key)).toEqual(['query', 'token'])
  })

  it('validateScheduledInputs：负载只含已校验的非敏感键；字段错误阻止提交', () => {
    const specs = parseInputSpecs([
      SPEC_QUERY,
      { key: 'token', label: '令牌', type: 'string', secret: true },
      { key: 'count', label: '数量', type: 'number', integer: true, min: 1, max: 5 },
      {
        key: 'mode',
        label: '模式',
        type: 'select',
        options: [{ value: 'fast', label: '快速' }],
      },
    ])
    const ok = validateScheduledInputs(specs, {
      query: 'backup',
      token: 'must-not-submit',
      count: '3',
      mode: 'fast',
    })
    expect(ok.errors).toEqual({})
    expect(ok.blockers).toEqual([])
    expect(ok.payload).toEqual({ query: 'backup', count: 3, mode: 'fast' })
    expect(ok.payload).not.toHaveProperty('token')

    const range = validateScheduledInputs(specs, { query: 'backup', count: '9' })
    expect(range.errors.count).toEqual({ code: 'range', min: 1, max: 5 })
    expect(range.payload).toBeNull()

    const option = validateScheduledInputs(specs, { query: 'backup', mode: 'unknown' })
    expect(option.errors.mode).toEqual({ code: 'option' })
    expect(option.payload).toBeNull()

    // 必填缺失不产生字段错误，只产生启用阻断。
    const missing = validateScheduledInputs(specs, { mode: 'fast' })
    expect(missing.errors).toEqual({})
    expect(missing.blockers).toEqual([
      { code: 'required_missing', key: 'query', label: '查询' },
    ])
    expect(missing.payload).toBeNull()
  })

  it('validateScheduledInputs：带默认值的必填项未填写时由默认值满足，负载可省略该键', () => {
    const specs = parseInputSpecs([
      { key: 'unit', label: '单位', type: 'string', required: true, default: 'kg' },
      { key: 'flag', label: '强制', type: 'boolean', required: true },
    ])
    const result = validateScheduledInputs(specs, { unit: '', flag: false })
    expect(result.errors).toEqual({})
    expect(result.blockers).toEqual([])
    expect(result.payload).toEqual({ flag: false })

    const bare = validateScheduledInputs(specs, {})
    expect(bare.errors).toEqual({})
    expect(bare.blockers).toEqual([])
    expect(bare.payload).toEqual({})
  })
})
