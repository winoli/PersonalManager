import { fireEvent, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type { ShellPort } from '@/components/shell/contracts'
import {
  navSnapshot,
  pagesPort,
  precheckResult,
  registerResult,
  renderApp,
} from './helpers'

function basePort(overrides: Partial<ShellPort> = {}): ShellPort {
  return {
    loadNavigation: vi.fn().mockResolvedValue(navSnapshot()),
    ...overrides,
  }
}

function renderRegister(port: ReturnType<typeof pagesPort>, shell: ShellPort = basePort(), path = '/scripts/register') {
  return renderApp(shell, path, { pagesPort: port })
}

async function findDirectoryInput(): Promise<HTMLInputElement> {
  return (await screen.findByLabelText('扩展包目录')) as HTMLInputElement
}

describe('4.6 脚本 / 插件登记向导', () => {
  it('未填写目录时提示必填且不调用预检', async () => {
    const port = pagesPort()
    renderRegister(port)
    await findDirectoryInput()

    fireEvent.click(screen.getByRole('button', { name: '预检' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('请先填写扩展包目录。')
    expect(port.precheckRegistration).not.toHaveBeenCalled()
  })

  it('预检 → 必须勾选信任 → 提交 → 回执、复制、刷新导航并可打开任务详情', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', {
      value: { writeText },
      configurable: true,
    })
    const loadNavigation = vi.fn().mockResolvedValue(navSnapshot())
    const port = pagesPort({
      precheckRegistration: vi.fn().mockResolvedValue(
        precheckResult({
          canonicalPath: 'C:\\Canonical\\orders',
          requiresTrustConfirmation: true,
        }),
      ),
      registerPackage: vi.fn().mockResolvedValue(registerResult()),
    })
    renderRegister(port, basePort({ loadNavigation }))

    const input = await findDirectoryInput()
    fireEvent.change(input, { target: { value: '  C:\\Scripts\\orders  ' } })
    fireEvent.click(screen.getByRole('button', { name: '预检' }))

    expect(await screen.findByRole('heading', { level: 2, name: '预检结果' })).toBeInTheDocument()
    expect(port.precheckRegistration).toHaveBeenCalledWith('C:\\Scripts\\orders')
    expect(screen.getByText('demo.orders')).toBeInTheDocument()
    expect(screen.getByText('sha256:abcdef')).toBeInTheDocument()

    const submit = screen.getByRole('button', { name: '提交登记' })
    expect(submit).toBeDisabled()
    expect(submit).toHaveAccessibleDescription('请先勾选信任确认，才能提交登记。')
    expect(submit).toHaveAttribute('title', '请先勾选信任确认，才能提交登记。')
    expect(screen.getByText(/沙箱只约束前端界面/)).toBeInTheDocument()

    const trust = screen.getByRole('checkbox', { name: /我已了解风险并信任此扩展包/ })
    expect(trust).not.toBeChecked()
    fireEvent.click(trust)
    expect(trust).toBeChecked()
    expect(submit).toBeEnabled()

    fireEvent.change(screen.getByLabelText('显示名称（可选）'), {
      target: { value: '我的订单' },
    })
    fireEvent.click(submit)

    await waitFor(() =>
      expect(port.registerPackage).toHaveBeenCalledWith({
        directory: 'C:\\Canonical\\orders',
        trustConfirmed: true,
        displayName: '我的订单',
      }),
    )
    expect(await screen.findByText('已登记')).toBeInTheDocument()
    expect(await screen.findByText('reg-1')).toBeInTheDocument()
    expect(screen.getByText('已确认信任')).toBeInTheDocument()
    await waitFor(() => expect(loadNavigation).toHaveBeenCalledTimes(2))
    // 成功后隐藏登记表单
    expect(screen.queryByLabelText('扩展包目录')).toBeNull()

    fireEvent.click(screen.getByRole('button', { name: '复制登记项 ID' }))
    await waitFor(() => expect(writeText).toHaveBeenCalledWith('reg-1'))
    expect(screen.getByRole('button', { name: '复制登记项 ID' })).toHaveTextContent('已复制')

    fireEvent.click(screen.getByRole('button', { name: '打开任务详情' }))
    expect(window.location.pathname).toBe('/tasks/reg-1')
    await waitFor(() => expect(port.getTaskDetail).toHaveBeenCalledWith('reg-1'))
  })

  it('路径冲突时展示说明、禁用提交并在修改目录后要求重新预检', async () => {
    const port = pagesPort({
      precheckRegistration: vi.fn().mockResolvedValue(
        precheckResult({
          pathConflict: {
            registrationId: 'reg-old',
            manifestId: 'demo.orders',
            path: 'C:\\Scripts\\orders',
          },
        }),
      ),
    })
    renderRegister(port)
    const input = await findDirectoryInput()
    fireEvent.change(input, { target: { value: 'C:\\Scripts\\orders' } })
    fireEvent.click(screen.getByRole('button', { name: '预检' }))

    const alert = await screen.findByRole('alert')
    expect(alert).toHaveTextContent('路径已被其他登记项占用')
    expect(alert).toHaveTextContent('reg-old')

    const submit = screen.getByRole('button', { name: '提交登记' })
    expect(submit).toBeDisabled()
    expect(submit).toHaveAccessibleDescription('存在冲突，修正后才能登记。')
    fireEvent.click(submit)
    expect(port.registerPackage).not.toHaveBeenCalled()

    fireEvent.change(input, { target: { value: 'C:\\Scripts\\orders-v2' } })
    expect(screen.queryByRole('heading', { level: 2, name: '预检结果' })).toBeNull()
    expect(screen.queryByRole('button', { name: '提交登记' })).toBeNull()
  })

  it('Manifest ID 冲突同样阻断提交', async () => {
    const port = pagesPort({
      precheckRegistration: vi.fn().mockResolvedValue(
        precheckResult({
          manifestIdConflict: {
            registrationId: 'reg-other',
            manifestId: 'demo.orders',
            path: 'D:\\Other\\orders',
          },
        }),
      ),
    })
    renderRegister(port)
    fireEvent.change(await findDirectoryInput(), { target: { value: 'C:\\Scripts\\orders' } })
    fireEvent.click(screen.getByRole('button', { name: '预检' }))

    const alert = await screen.findByRole('alert')
    expect(alert).toHaveTextContent('Manifest ID 已被占用')
    expect(alert).toHaveTextContent('reg-other')
    expect(alert).toHaveTextContent('D:\\Other\\orders')
    expect(screen.getByRole('button', { name: '提交登记' })).toBeDisabled()
  })

  it('预检失败与登记失败分别展示错误，失败时不刷新导航也不显示回执', async () => {
    const loadNavigation = vi.fn().mockResolvedValue(navSnapshot())
    const port = pagesPort({
      precheckRegistration: vi
        .fn()
        .mockRejectedValueOnce(new Error('未找到 manifest.json'))
        .mockResolvedValue(precheckResult()),
      registerPackage: vi.fn().mockRejectedValue(new Error('目录已被占用')),
    })
    renderRegister(port, basePort({ loadNavigation }))
    fireEvent.change(await findDirectoryInput(), { target: { value: 'C:\\Bad' } })
    fireEvent.click(screen.getByRole('button', { name: '预检' }))

    expect(await screen.findByRole('alert')).toHaveTextContent('预检未通过：未找到 manifest.json')
    expect(screen.queryByRole('heading', { level: 2, name: '预检结果' })).toBeNull()

    fireEvent.click(screen.getByRole('button', { name: '预检' }))
    const submit = await screen.findByRole('button', { name: '提交登记' })
    expect(submit).toBeEnabled()
    expect(screen.getByText('此扩展包不需要额外的信任确认。')).toBeInTheDocument()
    fireEvent.click(submit)

    expect(await screen.findByRole('alert')).toHaveTextContent('登记失败：目录已被占用')
    expect(port.registerPackage).toHaveBeenCalledWith({
      directory: 'C:\\Scripts\\orders',
      trustConfirmed: false,
    })
    expect(screen.queryByText('已登记')).toBeNull()
    expect(loadNavigation).toHaveBeenCalledTimes(1)
  })

  it('从“服务”入口进入时说明分组、提交后打开服务详情；可继续登记其他扩展包', async () => {
    const port = pagesPort({
      precheckRegistration: vi.fn().mockResolvedValue(
        precheckResult({
          kind: 'service',
          manifestId: 'demo.web',
          name: '资料库',
          canonicalPath: 'C:\\Services\\web',
        }),
      ),
      registerPackage: vi.fn().mockResolvedValue(
        registerResult({
          registrationId: 'reg-s',
          kind: 'service',
          manifestId: 'demo.web',
          name: '资料库',
          path: 'C:\\Services\\web',
          taskDefinitionId: null,
          serviceDefinitionId: 'def-s1',
        }),
      ),
    })
    renderRegister(port, basePort(), '/scripts/register?kind=service')
    expect(
      await screen.findByText('正在为“服务”分组添加登记项；预检会按目录中的 manifest 确定实际类型。'),
    ).toBeInTheDocument()

    fireEvent.change(await findDirectoryInput(), { target: { value: 'C:\\Services\\web' } })
    fireEvent.click(screen.getByRole('button', { name: '预检' }))

    const submit = await screen.findByRole('button', { name: '提交登记' })
    expect(submit).toBeEnabled()
    fireEvent.click(submit)

    expect(await screen.findByText('reg-s')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '打开任务详情' })).toBeNull()

    fireEvent.click(screen.getByRole('button', { name: '继续登记其他扩展包' }))
    const input = (await screen.findByLabelText('扩展包目录')) as HTMLInputElement
    expect(input.value).toBe('')
    expect(screen.queryByRole('heading', { level: 2, name: '预检结果' })).toBeNull()

    // 再次完成登记以验证服务详情跳转
    fireEvent.change(input, { target: { value: 'C:\\Services\\web' } })
    fireEvent.click(screen.getByRole('button', { name: '预检' }))
    fireEvent.click(await screen.findByRole('button', { name: '提交登记' }))
    const openService = await screen.findByRole('button', { name: '打开服务详情' })
    fireEvent.click(openService)
    expect(window.location.pathname).toBe('/services/reg-s')
    await waitFor(() => expect(port.getServiceDetail).toHaveBeenCalledWith('reg-s'))
  })

  it('提交中锁定按钮并显示进行中文案', async () => {
    const deferred: { resolve?: (value: ReturnType<typeof registerResult>) => void } = {}
    const port = pagesPort({
      registerPackage: vi.fn(
        () =>
          new Promise<ReturnType<typeof registerResult>>((resolve) => {
            deferred.resolve = resolve
          }),
      ),
    })
    renderRegister(port)
    fireEvent.change(await findDirectoryInput(), { target: { value: 'C:\\Scripts\\orders' } })
    fireEvent.click(screen.getByRole('button', { name: '预检' }))
    const submit = await screen.findByRole('button', { name: '提交登记' })
    fireEvent.click(submit)

    const pending = await screen.findByRole('button', { name: '正在登记…' })
    expect(pending).toBeDisabled()
    deferred.resolve?.(registerResult())
    expect(await screen.findByText('已登记')).toBeInTheDocument()
  })

  it('通过 ?directory= 查询参数预填扩展包目录（从已移除记录页跳入）', async () => {
    const port = pagesPort()
    renderRegister(port, basePort(), '/scripts/register?kind=task&directory=C%3A%5COrders')
    const input = (await findDirectoryInput()) as HTMLInputElement
    expect(input).toHaveValue('C:\\Orders')
  })
})
