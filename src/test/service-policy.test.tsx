import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type { ServicePolicyDto } from '@/api/client'
import { buildServicePolicy, servicePolicyToForm } from '@/components/pages/policyModel'
import type { ShellPort } from '@/components/shell/contracts'
import {
  navSnapshot,
  pagesPort,
  renderApp,
  serviceDetail,
  servicePolicyDto,
  servicePolicySnapshot,
} from './helpers'

function basePort(overrides: Partial<ShellPort> = {}): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
    ...overrides,
  }
}

function renderService(port: ReturnType<typeof pagesPort>) {
  return renderApp(basePort(), '/services/s1', { pagesPort: port })
}

function policyRegion(): HTMLElement {
  return screen.getByRole('region', { name: '策略' })
}

describe('服务策略编辑', () => {
  it('展示服务策略表单与生效时机说明；自动重启关闭时给出独立说明', async () => {
    const port = pagesPort({ getServiceDetail: vi.fn().mockResolvedValue(serviceDetail()) })
    renderService(port)
    await screen.findByRole('button', { name: '保存服务策略' })

    expect(screen.getByRole('heading', { level: 2, name: '策略' })).toBeInTheDocument()
    const region = policyRegion()
    expect(region).toHaveTextContent('保存后不会立即启动、停止或重启服务')
    expect(region).toHaveTextContent('其余策略从下次启动或重启服务起生效')
    expect(within(region).getByRole('checkbox', { name: '打开客户端后自动启动' })).not.toBeChecked()
    expect((within(region).getByLabelText('就绪超时（秒）') as HTMLInputElement).value).toBe('30')

    const autoRestart = within(region).getByRole('checkbox', { name: '启用自动重启' })
    expect(autoRestart).toBeChecked()
    expect((within(region).getByLabelText('最大重启次数') as HTMLInputElement).value).toBe('3')
    expect((within(region).getByLabelText('重启退避（秒）') as HTMLInputElement).value).toBe(
      '1, 2, 4',
    )
    expect((within(region).getByLabelText('稳定重置窗口（秒）') as HTMLInputElement).value).toBe(
      '60',
    )
    expect((within(region).getByLabelText('停止宽限期（秒）') as HTMLInputElement).value).toBe('5')
    expect(within(region).queryByText(/自动重启已关闭/)).toBeNull()

    fireEvent.click(autoRestart)
    expect(
      within(region).getByText(
        '自动重启已关闭：服务失败后会保留启动失败或已崩溃状态，不进入自动重启；下面的次数与退避仍会保存，供以后开启时使用。',
      ),
    ).toBeInTheDocument()
    fireEvent.click(autoRestart)
    expect(within(region).queryByText(/自动重启已关闭/)).toBeNull()
    expect(within(region).getByText('保存后不会立即启动、停止或重启服务；自动启动在下次打开客户端时生效，其余策略从下次启动或重启服务起生效。')).toBeInTheDocument()
  })

  it('保存策略：自启与自动重启独立开关，提交完整 DTO，保存后按权威回读刷新且不触发启停', async () => {
    const first = serviceDetail({ state: 'stopped', summaryKind: 'idle' })
    const second = serviceDetail({
      revision: 2,
      state: 'stopped',
      summaryKind: 'idle',
      policy: servicePolicyDto({
        autoStart: true,
        readyTimeoutSeconds: 50,
        maxRestarts: 2,
        restartBackoffSeconds: [3, 6],
        autoRestartEnabled: false,
        stableResetSeconds: 120,
        stopGraceSeconds: 20,
      }),
    })
    const getServiceDetail = vi.fn().mockResolvedValueOnce(first).mockResolvedValue(second)
    const updateServicePolicy = vi.fn(async (_id: string, policy: ServicePolicyDto) =>
      servicePolicySnapshot({ revision: 6, policy }),
    )
    const port = pagesPort({ getServiceDetail, updateServicePolicy })
    renderService(port)
    await screen.findByRole('button', { name: '保存服务策略' })
    const region = policyRegion()

    fireEvent.click(within(region).getByRole('checkbox', { name: '打开客户端后自动启动' }))
    fireEvent.click(within(region).getByRole('checkbox', { name: '启用自动重启' }))
    fireEvent.change(within(region).getByLabelText('就绪超时（秒）'), { target: { value: '45' } })
    fireEvent.change(within(region).getByLabelText('最大重启次数'), { target: { value: '2' } })
    fireEvent.change(within(region).getByLabelText('重启退避（秒）'), {
      target: { value: '2, 4' },
    })
    fireEvent.change(within(region).getByLabelText('稳定重置窗口（秒）'), {
      target: { value: '120' },
    })
    fireEvent.change(within(region).getByLabelText('停止宽限期（秒）'), {
      target: { value: '20' },
    })
    fireEvent.click(within(region).getByRole('button', { name: '保存服务策略' }))

    await waitFor(() => expect(updateServicePolicy).toHaveBeenCalledTimes(1))
    expect(updateServicePolicy).toHaveBeenCalledWith('s1', {
      autoStart: true,
      readyTimeoutSeconds: 45,
      maxRestarts: 2,
      restartBackoffSeconds: [2, 4],
      autoRestartEnabled: false,
      stableResetSeconds: 120,
      stopGraceSeconds: 20,
    })
    expect(
      await within(region).findByText('服务策略已保存，将在下次启动或重启服务时生效。'),
    ).toBeInTheDocument()
    await waitFor(() => expect(getServiceDetail).toHaveBeenCalledTimes(2))

    // 权威回读覆盖表单
    await waitFor(() =>
      expect((within(region).getByLabelText('就绪超时（秒）') as HTMLInputElement).value).toBe(
        '50',
      ),
    )
    expect((within(region).getByLabelText('重启退避（秒）') as HTMLInputElement).value).toBe(
      '3, 6',
    )
    expect((within(region).getByLabelText('最大重启次数') as HTMLInputElement).value).toBe('2')
    expect(
      (within(region).getByLabelText('稳定重置窗口（秒）') as HTMLInputElement).value,
    ).toBe('120')
    expect((within(region).getByLabelText('停止宽限期（秒）') as HTMLInputElement).value).toBe(
      '20',
    )
    expect(within(region).getByRole('checkbox', { name: '启用自动重启' })).not.toBeChecked()
    expect(within(region).getByRole('checkbox', { name: '打开客户端后自动启动' })).toBeChecked()
    // 页头自启摘要随权威详情更新
    expect(await screen.findByText('随客户端启动：是')).toBeInTheDocument()
    // 保存策略不会触发任何启停操作
    expect(port.startService).not.toHaveBeenCalled()
    expect(port.stopService).not.toHaveBeenCalled()
    expect(port.restartService).not.toHaveBeenCalled()
  })

  it('本地校验边界并显示字段错误，不调用后端；边界内合法值可提交', async () => {
    const port = pagesPort({ getServiceDetail: vi.fn().mockResolvedValue(serviceDetail()) })
    renderService(port)
    await screen.findByRole('button', { name: '保存服务策略' })
    const region = policyRegion()
    const save = () => fireEvent.click(within(region).getByRole('button', { name: '保存服务策略' }))

    fireEvent.change(within(region).getByLabelText('就绪超时（秒）'), { target: { value: '0' } })
    save()
    expect(within(region).getByText('就绪超时必须在 1–3600 秒之间。')).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('就绪超时（秒）'), { target: { value: '3601' } })
    save()
    expect(within(region).getByText('就绪超时必须在 1–3600 秒之间。')).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('就绪超时（秒）'), { target: { value: '30' } })

    fireEvent.change(within(region).getByLabelText('最大重启次数'), { target: { value: '11' } })
    save()
    expect(within(region).getByText('最大重启次数必须在 0–10 之间。')).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('最大重启次数'), { target: { value: '-1' } })
    save()
    expect(within(region).getByText('最大重启次数必须在 0–10 之间。')).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('最大重启次数'), { target: { value: '3' } })

    fireEvent.change(within(region).getByLabelText('重启退避（秒）'), { target: { value: '' } })
    save()
    expect(
      within(region).getByText('重启退避需要 1–10 个 1–3600 的整数秒，用逗号分隔。'),
    ).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('重启退避（秒）'), { target: { value: '1, 0' } })
    save()
    expect(
      within(region).getByText('重启退避需要 1–10 个 1–3600 的整数秒，用逗号分隔。'),
    ).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('重启退避（秒）'), {
      target: { value: '1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11' },
    })
    save()
    expect(
      within(region).getByText('重启退避需要 1–10 个 1–3600 的整数秒，用逗号分隔。'),
    ).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('重启退避（秒）'), {
      target: { value: '1, 2, 4' },
    })

    fireEvent.change(within(region).getByLabelText('稳定重置窗口（秒）'), {
      target: { value: '59' },
    })
    save()
    expect(within(region).getByText('稳定重置窗口必须在 60–86400 秒之间。')).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('稳定重置窗口（秒）'), {
      target: { value: '86401' },
    })
    save()
    expect(within(region).getByText('稳定重置窗口必须在 60–86400 秒之间。')).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('稳定重置窗口（秒）'), {
      target: { value: '60' },
    })

    fireEvent.change(within(region).getByLabelText('停止宽限期（秒）'), { target: { value: '0' } })
    save()
    expect(within(region).getByText('停止宽限期必须在 1–300 秒之间。')).toBeInTheDocument()
    fireEvent.change(within(region).getByLabelText('停止宽限期（秒）'), {
      target: { value: '301' },
    })
    save()
    expect(within(region).getByText('停止宽限期必须在 1–300 秒之间。')).toBeInTheDocument()
    expect(port.updateServicePolicy).not.toHaveBeenCalled()

    fireEvent.change(within(region).getByLabelText('就绪超时（秒）'), { target: { value: '3600' } })
    fireEvent.change(within(region).getByLabelText('最大重启次数'), { target: { value: '10' } })
    fireEvent.change(within(region).getByLabelText('重启退避（秒）'), {
      target: { value: '1，3600' },
    })
    fireEvent.change(within(region).getByLabelText('稳定重置窗口（秒）'), {
      target: { value: '86400' },
    })
    fireEvent.change(within(region).getByLabelText('停止宽限期（秒）'), { target: { value: '300' } })
    save()
    await waitFor(() =>
      expect(port.updateServicePolicy).toHaveBeenCalledWith('s1', {
        autoStart: false,
        readyTimeoutSeconds: 3600,
        maxRestarts: 10,
        restartBackoffSeconds: [1, 3600],
        autoRestartEnabled: true,
        stableResetSeconds: 86400,
        stopGraceSeconds: 300,
      }),
    )
  })

  it('后端拒绝时回显原因并保留输入；保存进行中忽略重复点击', async () => {
    const forbidden = Object.assign(new Error('registration `demo.web` is not trusted'), {
      code: 'forbidden',
      detail: 'trust_required',
      retryable: false,
    })
    const getServiceDetail = vi.fn().mockResolvedValue(serviceDetail())
    const updateServicePolicy = vi.fn().mockRejectedValueOnce(forbidden)
    const port = pagesPort({ getServiceDetail, updateServicePolicy })
    const first = renderService(port)
    await screen.findByRole('button', { name: '保存服务策略' })
    let region = policyRegion()
    fireEvent.change(within(region).getByLabelText('就绪超时（秒）'), { target: { value: '45' } })
    fireEvent.click(within(region).getByRole('button', { name: '保存服务策略' }))
    expect(
      await within(region).findByText(
        '保存服务策略失败：registration `demo.web` is not trusted',
      ),
    ).toBeInTheDocument()
    expect((within(region).getByLabelText('就绪超时（秒）') as HTMLInputElement).value).toBe('45')
    expect(getServiceDetail).toHaveBeenCalledTimes(1)
    first.unmount()

    const deferred: { resolve?: (value: ReturnType<typeof servicePolicySnapshot>) => void } = {}
    const pendingUpdate = vi.fn(
      () =>
        new Promise<ReturnType<typeof servicePolicySnapshot>>((resolve) => {
          deferred.resolve = resolve
        }),
    )
    const port2 = pagesPort({
      getServiceDetail: vi.fn().mockResolvedValue(serviceDetail()),
      updateServicePolicy: pendingUpdate,
    })
    renderService(port2)
    await screen.findByRole('button', { name: '保存服务策略' })
    region = policyRegion()
    fireEvent.click(within(region).getByRole('checkbox', { name: '打开客户端后自动启动' }))
    const save = within(region).getByRole('button', { name: '保存服务策略' })
    fireEvent.click(save)
    fireEvent.click(save)
    expect(pendingUpdate).toHaveBeenCalledTimes(1)
    expect(within(region).getByRole('button', { name: '正在保存服务策略…' })).toBeDisabled()
    await act(async () => {
      deferred.resolve?.(
        servicePolicySnapshot({ policy: servicePolicyDto({ autoStart: true }) }),
      )
    })
    expect(
      await within(region).findByText('服务策略已保存，将在下次启动或重启服务时生效。'),
    ).toBeInTheDocument()
  })

  it('不可用或未信任时提示保存会被拒绝', async () => {
    const port = pagesPort({
      getServiceDetail: vi.fn().mockResolvedValue(
        serviceDetail({ available: false, trusted: false, summaryKind: 'unavailable' }),
      ),
    })
    renderService(port)
    await screen.findByRole('button', { name: '保存服务策略' })
    expect(
      screen.getByText('服务当前不可用或未确认信任，保存策略会被后端拒绝。'),
    ).toBeInTheDocument()
  })
})

describe('服务策略模型校验（纯函数）', () => {
  const base = servicePolicyToForm(servicePolicyDto())
  const build = (patch: Partial<typeof base>) => buildServicePolicy({ ...base, ...patch })

  it('边界：就绪超时 1–3600、最大重启 0–10、退避 1–10 项各 1–3600、稳定重置 60–86400、停止宽限 1–300', () => {
    expect(build({})).toMatchObject({
      ok: true,
      policy: {
        autoStart: false,
        autoRestartEnabled: true,
        readyTimeoutSeconds: 30,
        maxRestarts: 3,
        restartBackoffSeconds: [1, 2, 4],
        stableResetSeconds: 60,
        stopGraceSeconds: 5,
      },
    })
    expect(build({ readyTimeoutSeconds: '1' }).ok).toBe(true)
    expect(build({ readyTimeoutSeconds: '3600' }).ok).toBe(true)
    expect(build({ readyTimeoutSeconds: '0' })).toMatchObject({
      ok: false,
      errors: { readyTimeoutSeconds: '就绪超时必须在 1–3600 秒之间。' },
    })
    expect(build({ readyTimeoutSeconds: '3601' }).ok).toBe(false)
    expect(build({ maxRestarts: '0' }).ok).toBe(true)
    expect(build({ maxRestarts: '10' }).ok).toBe(true)
    expect(build({ maxRestarts: '11' })).toMatchObject({
      ok: false,
      errors: { maxRestarts: '最大重启次数必须在 0–10 之间。' },
    })
    expect(build({ maxRestarts: '-1' }).ok).toBe(false)
    expect(build({ restartBackoffSeconds: '1' }).ok).toBe(true)
    expect(build({ restartBackoffSeconds: '1, 2, 3, 4, 5, 6, 7, 8, 9, 10' }).ok).toBe(true)
    expect(build({ restartBackoffSeconds: '1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11' })).toMatchObject({
      ok: false,
      errors: { restartBackoffSeconds: '重启退避需要 1–10 个 1–3600 的整数秒，用逗号分隔。' },
    })
    expect(build({ restartBackoffSeconds: '' }).ok).toBe(false)
    expect(build({ restartBackoffSeconds: '1, 0' }).ok).toBe(false)
    expect(build({ restartBackoffSeconds: '1, 3601' }).ok).toBe(false)
    expect(build({ restartBackoffSeconds: '1, 1.5' }).ok).toBe(false)
    expect(build({ restartBackoffSeconds: '1，2 3' })).toMatchObject({
      ok: true,
      policy: { restartBackoffSeconds: [1, 2, 3] },
    })
    expect(build({ stableResetSeconds: '60' }).ok).toBe(true)
    expect(build({ stableResetSeconds: '86400' }).ok).toBe(true)
    expect(build({ stableResetSeconds: '59' })).toMatchObject({
      ok: false,
      errors: { stableResetSeconds: '稳定重置窗口必须在 60–86400 秒之间。' },
    })
    expect(build({ stableResetSeconds: '86401' }).ok).toBe(false)
    expect(build({ stopGraceSeconds: '1' }).ok).toBe(true)
    expect(build({ stopGraceSeconds: '300' }).ok).toBe(true)
    expect(build({ stopGraceSeconds: '0' }).ok).toBe(false)
    expect(build({ stopGraceSeconds: '301' })).toMatchObject({
      ok: false,
      errors: { stopGraceSeconds: '停止宽限期必须在 1–300 秒之间。' },
    })
    expect(build({ autoStart: true, autoRestartEnabled: false })).toMatchObject({
      ok: true,
      policy: { autoStart: true, autoRestartEnabled: false },
    })
  })

  it('servicePolicyToForm 还原已保存策略（含退避序列）', () => {
    const form = servicePolicyToForm(
      servicePolicyDto({
        autoStart: true,
        autoRestartEnabled: false,
        readyTimeoutSeconds: 45,
        maxRestarts: 2,
        restartBackoffSeconds: [3, 7, 11],
        stableResetSeconds: 120,
        stopGraceSeconds: 20,
      }),
    )
    expect(form).toEqual({
      autoStart: true,
      readyTimeoutSeconds: '45',
      autoRestartEnabled: false,
      maxRestarts: '2',
      restartBackoffSeconds: '3, 7, 11',
      stableResetSeconds: '120',
      stopGraceSeconds: '20',
    })
  })
})
