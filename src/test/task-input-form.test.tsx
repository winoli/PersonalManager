import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type { ShellPort } from '@/components/shell/contracts'
import {
  parseInputSpecs,
  refillDraft,
  validateDraft,
  defaultDraft,
} from '@/components/pages/inputModel'
import { navSnapshot, pagesPort, renderApp, requestReceipt, taskDetail } from './helpers'

function basePort(overrides: Partial<ShellPort> = {}): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
    ...overrides,
  }
}

function renderTask(port: ReturnType<typeof pagesPort>, path = '/tasks/t1') {
  const view = renderApp(basePort(), path, { pagesPort: port })
  const header = () => view.container.querySelector('header.pm-page__header') as HTMLElement
  return { ...view, header }
}

/** 运行参数表单（页头）与计划参数预设表单（设置区）同时存在，查询时限定到运行表单。 */
async function runForm(): Promise<HTMLElement> {
  return await screen.findByRole('group', { name: '运行参数' })
}

const fullSpecs = [
  { key: 'query', label: '查询', type: 'string', required: true, maxLength: 8 },
  { key: 'note', label: '备注', type: 'text' },
  { key: 'token', label: '令牌', type: 'string', secret: true },
  { key: 'count', label: '数量', type: 'number', integer: true, min: 1, max: 5 },
  { key: 'force', label: '强制', type: 'boolean' },
  {
    key: 'mode',
    label: '模式',
    type: 'select',
    options: [
      { value: 'fast', label: '快速' },
      { value: 'safe', label: '稳妥' },
    ],
  },
  { key: 'file', label: '文件', type: 'file', extensions: ['.txt'] },
  { key: 'dir', label: '目录', type: 'directory' },
]

describe('4.3 任务运行参数表单', () => {
  it('按声明渲染受控控件，敏感项掩码且不预填', async () => {
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(
        taskDetail({
          inputSpecs: [
            { key: 'query', label: '查询', type: 'string', required: true },
            { key: 'token', label: '令牌', type: 'string', secret: true, default: 'leak' },
            { key: 'force', label: '强制', type: 'boolean' },
          ],
        }),
      ),
    })
    renderTask(port)

    const run = await runForm()
    const query = await within(run).findByLabelText(/查询/)
    expect(query).toHaveAttribute('type', 'text')
    const token = within(run).getByLabelText(/令牌/) as HTMLInputElement
    expect(token).toHaveAttribute('type', 'password')
    expect(token.value).toBe('')
    expect(within(run).getByLabelText(/强制/)).toHaveAttribute('type', 'checkbox')
    expect(run).toHaveAccessibleName('运行参数')
    expect(screen.getByRole('button', { name: '运行' })).toBeDisabled()
  })

  it('必填、数值、枚举与路径校验不通过时不提交', async () => {
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(taskDetail({ inputSpecs: fullSpecs })),
    })
    renderTask(port)

    const run = await runForm()
    await within(run).findByLabelText(/查询/)
    fireEvent.change(within(run).getByLabelText(/数量/), { target: { value: '9' } })
    fireEvent.change(within(run).getByLabelText(/模式/), { target: { value: 'unknown' } })
    fireEvent.change(within(run).getByLabelText(/文件/), {
      target: { value: '\\\\server\\share\\a.txt' },
    })
    fireEvent.change(within(run).getByLabelText(/目录/), { target: { value: 'relative\\dir' } })

    expect(await within(run).findByText('此项为必填。')).toBeInTheDocument()
    expect(within(run).getByText('数值需在 1 到 5 之间。')).toBeInTheDocument()
    expect(within(run).getAllByText('请输入本机盘符绝对路径。')).toHaveLength(2)
    const runButton = screen.getByRole('button', { name: '运行' })
    expect(runButton).toBeDisabled()
    fireEvent.click(runButton)
    expect(port.runTask).not.toHaveBeenCalled()

    fireEvent.change(within(run).getByLabelText(/数量/), { target: { value: '2' } })
    expect(within(run).queryByText('数值需在 1 到 5 之间。')).toBeNull()
    fireEvent.change(within(run).getByLabelText(/数量/), { target: { value: '2.5' } })
    expect(within(run).getByText('必须为整数。')).toBeInTheDocument()
    fireEvent.change(within(run).getByLabelText(/文件/), {
      target: { value: 'D:\\data\\a.exe' },
    })
    expect(within(run).getByText('文件扩展名必须为 .txt。')).toBeInTheDocument()
    fireEvent.change(within(run).getByLabelText(/查询/), { target: { value: '123456789' } })
    expect(within(run).getByText('长度需在 0 到 8 个字符之间。')).toBeInTheDocument()
  })

  it('校验通过后只发送已声明键，提交成功后清空敏感值', async () => {
    const runTask = vi.fn().mockResolvedValue(requestReceipt({ requestId: 'req-inputs' }))
    const port = pagesPort({
      runTask,
      getTaskDetail: vi.fn().mockResolvedValue(taskDetail({ inputSpecs: fullSpecs })),
    })
    renderTask(port)

    const run = await runForm()
    fireEvent.change(await within(run).findByLabelText(/查询/), { target: { value: 'backup' } })
    fireEvent.change(within(run).getByLabelText(/备注/), { target: { value: '' } })
    fireEvent.change(within(run).getByLabelText(/令牌/), { target: { value: 's3cret' } })
    fireEvent.change(within(run).getByLabelText(/数量/), { target: { value: '3' } })
    fireEvent.click(within(run).getByLabelText(/强制/))
    fireEvent.change(within(run).getByLabelText(/模式/), { target: { value: 'safe' } })
    fireEvent.change(within(run).getByLabelText(/文件/), { target: { value: 'D:\\data\\a.txt' } })
    fireEvent.change(within(run).getByLabelText(/目录/), { target: { value: 'D:\\data' } })

    const runButton = screen.getByRole('button', { name: '运行' })
    expect(runButton).toBeEnabled()
    fireEvent.click(runButton)

    await waitFor(() => expect(runTask).toHaveBeenCalledTimes(1))
    expect(runTask.mock.calls[0][0]).toBe('t1')
    expect(runTask.mock.calls[0][1]).toEqual({
      query: 'backup',
      token: 's3cret',
      count: 3,
      force: true,
      mode: 'safe',
      file: 'D:\\data\\a.txt',
      dir: 'D:\\data',
    })
    expect(typeof runTask.mock.calls[0][2]).toBe('string')
    expect(await screen.findByText('req-inputs')).toBeInTheDocument()
    await waitFor(() =>
      expect((within(run).getByLabelText(/令牌/) as HTMLInputElement).value).toBe(''),
    )
  })

  it('提交结果待确认时重试沿用同一幂等键与同一组参数', async () => {
    const runTask = vi
      .fn()
      .mockRejectedValueOnce(new Error('IPC 调用超时'))
      .mockResolvedValueOnce(requestReceipt({ requestId: 'req-retry' }))
    const port = pagesPort({
      runTask,
      getTaskDetail: vi.fn().mockResolvedValue(
        taskDetail({
          inputSpecs: [{ key: 'query', label: '查询', type: 'string', required: true }],
        }),
      ),
    })
    renderTask(port)

    fireEvent.change(await within(await runForm()).findByLabelText(/查询/), {
      target: { value: 'alpha' },
    })
    fireEvent.click(screen.getByRole('button', { name: '运行' }))
    const panel = await screen.findByRole('alert', { name: '提交结果待确认' })
    const firstKey = runTask.mock.calls[0][2]

    fireEvent.click(withinPanel(panel, '重试同一提交'))
    await waitFor(() => expect(runTask).toHaveBeenCalledTimes(2))
    expect(runTask.mock.calls[1][2]).toBe(firstKey)
    expect(runTask.mock.calls[1][1]).toEqual({ query: 'alpha' })
  })

  it('回填上次手动运行值时跳过敏感项', async () => {
    const port = pagesPort({
      getTaskDetail: vi.fn().mockResolvedValue(
        taskDetail({
          inputSpecs: [
            { key: 'query', label: '查询', type: 'string', required: true },
            { key: 'token', label: '令牌', type: 'string', secret: true },
          ],
          lastManualInputs: { query: 'previous', token: 'must-not-appear' },
        }),
      ),
    })
    renderTask(port)

    const run = await runForm()
    await within(run).findByLabelText(/查询/)
    fireEvent.click(screen.getByRole('button', { name: '回填上次手动运行值' }))
    expect((within(run).getByLabelText(/查询/) as HTMLInputElement).value).toBe('previous')
    expect((within(run).getByLabelText(/令牌/) as HTMLInputElement).value).toBe('')
    // 回填只作用于运行表单，不会把上次手动值写入计划参数预设。
    const preset = screen.getByRole('group', { name: '计划参数预设' })
    expect((within(preset).getByLabelText(/查询/) as HTMLInputElement).value).toBe('')
    expect((within(preset).getByLabelText(/令牌/) as HTMLInputElement).value).toBe('')
  })

  it('模型：忽略结构不完整的声明并复刻后端归一化', () => {
    const specs = parseInputSpecs([
      { key: 'a', label: 'A', type: 'string', default: 'x' },
      { name: 'legacy', type: 'string' },
      { key: 'a', label: 'dup', type: 'string' },
      { key: 'b', label: 'B', type: 'unknown' },
      'nope',
    ])
    expect(specs.map((spec) => spec.key)).toEqual(['a'])

    const typed = parseInputSpecs(fullSpecs)
    const draft = defaultDraft(typed)
    expect(draft.token).toBe('')
    expect(draft.force).toBe(false)
    const missing = validateDraft(typed, draft)
    expect(missing.valid).toBe(false)
    expect(missing.errors.query.code).toBe('required')
    expect(missing.payload).toBeNull()

    const filled = validateDraft(typed, {
      ...draft,
      query: 'ok',
      note: '',
      count: '2',
      mode: 'fast',
      file: 'D:\\x\\y.txt',
      dir: 'D:\\x',
    })
    expect(filled.valid).toBe(true)
    expect(filled.payload).toEqual({
      query: 'ok',
      count: 2,
      force: false,
      mode: 'fast',
      file: 'D:\\x\\y.txt',
      dir: 'D:\\x',
    })
    expect(validateDraft(typed, { ...draft, query: 'ok', mode: 'unknown' }).errors.mode.code).toBe(
      'option',
    )

    expect(refillDraft(typed, { query: 'q', count: '2' }, draft)).toEqual({
      ...draft,
      query: 'q',
    })
    expect(refillDraft(typed, null, draft)).toBeNull()
  })
})

function withinPanel(panel: HTMLElement, name: string): HTMLElement {
  const button = Array.from(panel.querySelectorAll('button')).find(
    (candidate) => candidate.textContent?.trim() === name,
  )
  if (!button) throw new Error(`button not found: ${name}`)
  return button
}
