import type {
  PluginActionRunView,
  PluginPackageDetail,
  StartPluginActionRequest,
} from '@/api/client'
import type { PagesPort } from '@/components/pages/port'

export class PluginBridgeError extends Error {
  readonly code: string
  readonly details?: unknown

  constructor(code: string, message: string, details?: unknown) {
    super(message)
    this.name = 'PmBridgeError'
    this.code = code
    this.details = details
  }
}

export function notWired(capability: string): PluginBridgeError {
  return new PluginBridgeError(
    'unsupported_capability',
    `${capability} 尚未接入：当前后端没有对应的受控 Bridge 命令，宿主不会伪造结果。`,
  )
}

export function terminalAction(run: PluginActionRunView): boolean {
  return run.state !== 'running'
}

export function requireActionPermission(
  detail: PluginPackageDetail,
  actionId: string,
): void {
  if (!detail.permissions.includes('actions')) {
    throw new PluginBridgeError('forbidden', '当前插件未授予 actions 权限，动作已在启动前阻止。')
  }
  if (!detail.actionIds.includes(actionId)) {
    throw new PluginBridgeError('not_found', `动作 ${actionId} 不属于当前插件。`)
  }
}

export async function startPluginAction(
  port: PagesPort,
  detail: PluginPackageDetail,
  actionId: string,
  slot: string,
  payload: Record<string, unknown>,
  targetRegistrationId: string | null = null,
): Promise<PluginActionRunView> {
  requireActionPermission(detail, actionId)
  if (!port.startPluginAction) throw notWired('pm.action.start')
  let serialized: string
  try {
    serialized = JSON.stringify(payload ?? {})
  } catch {
    throw new PluginBridgeError('invalid_argument', '动作参数必须是可序列化的 JSON 对象。')
  }
  if (new TextEncoder().encode(serialized).length > 64 * 1024) {
    throw new PluginBridgeError('invalid_argument', '动作参数超过 64 KiB 上限。')
  }
  const request: StartPluginActionRequest = {
    registrationId: detail.registrationId,
    actionId,
    slot,
    payload: payload ?? {},
    targetRegistrationId,
  }
  return port.startPluginAction(request)
}

export async function waitForPluginAction(
  port: PagesPort,
  registrationId: string,
  initial: PluginActionRunView,
  shouldStop: () => boolean = () => false,
): Promise<PluginActionRunView> {
  let current = initial
  while (!terminalAction(current)) {
    if (shouldStop()) {
      throw new PluginBridgeError('cancelled', '插件视图已卸载或授权已撤销，本次等待已中断。')
    }
    if (!port.listPluginActionRuns) throw notWired('插件动作终态查询')
    await new Promise<void>((resolve) => setTimeout(resolve, 400))
    if (shouldStop()) {
      throw new PluginBridgeError('cancelled', '插件视图已卸载或授权已撤销，本次等待已中断。')
    }
    const runs = await port.listPluginActionRuns(registrationId, 200)
    const next = runs.find((run) => run.id === initial.id)
    if (!next) {
      throw new PluginBridgeError('not_found', `动作运行 ${initial.id} 已不在可读取的记录中。`)
    }
    current = next
  }
  return current
}
