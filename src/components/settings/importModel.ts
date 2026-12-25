/**
 * 配置导入的逐项选择状态与请求构造（纯函数，便于测试）。
 *
 * 安全默认：
 * - 所有登记项默认「跳过」；
 * - 信任确认与随客户端启动确认默认关闭；
 * - 未确认信任的新增/重新定位、缺少目录的重新定位、不支持的模块都会在提交前被拦截。
 * 后端仍会再次校验并在一个事务中应用；本模块不改变后端裁决。
 */
import type {
  ConfigImportAction,
  ConfigImportApplyRequest,
  ConfigImportDecision,
  ConfigImportPreview,
  ConfigImportPreviewItem,
} from '@/api/client'
import { t } from '@/i18n'

export interface ItemDecision {
  action: ConfigImportAction
  /** 重新定位时使用的目录；默认预填配置中的目录。 */
  directory: string
  trustConfirmed: boolean
  autoStartConfirmed: boolean
}

export type DecisionMap = Record<number, ItemDecision>

export function defaultDecision(item: ConfigImportPreviewItem): ItemDecision {
  return {
    action: 'skip',
    directory: item.directory,
    trustConfirmed: false,
    autoStartConfirmed: false,
  }
}

export function createDecisions(preview: ConfigImportPreview): DecisionMap {
  const next: DecisionMap = {}
  for (const item of preview.registrations) {
    next[item.index] = defaultDecision(item)
  }
  return next
}

export function decisionFor(
  decisions: DecisionMap,
  item: ConfigImportPreviewItem,
): ItemDecision {
  return decisions[item.index] ?? defaultDecision(item)
}

export function actionNeedsTrust(action: ConfigImportAction): boolean {
  return action === 'add' || action === 'relocate'
}

export function isUnsupportedBlocked(preview: ConfigImportPreview): boolean {
  return preview.unsupportedModules.length > 0 || !preview.canApply
}

export function hasApplicableChanges(
  preview: ConfigImportPreview,
  decisions: DecisionMap,
  applySettings: boolean,
): boolean {
  if (applySettings && preview.settingsDiff.length > 0) return true
  return preview.registrations.some((item) => decisionFor(decisions, item).action !== 'skip')
}

/** 冲突处理步骤的阻断原因；没有阻断时为 null。 */
export function validationBlockedReason(
  preview: ConfigImportPreview,
  decisions: DecisionMap,
): string | null {
  if (isUnsupportedBlocked(preview)) return t('config.import.blockedUnsupported')
  for (const item of preview.registrations) {
    const decision = decisionFor(decisions, item)
    if (decision.action === 'skip') continue
    const name = item.displayName || item.manifestId
    if (decision.action === 'relocate' && decision.directory.trim().length === 0) {
      return t('config.item.relocateMissingFor', { name })
    }
    if (actionNeedsTrust(decision.action) && !decision.trustConfirmed) {
      return t('config.item.trustMissingFor', { name })
    }
  }
  return null
}

/** 确认步骤「应用导入」的阻断原因；没有可应用变更时也会阻止提交。 */
export function applyBlockedReason(
  preview: ConfigImportPreview,
  decisions: DecisionMap,
  applySettings: boolean,
): string | null {
  const validation = validationBlockedReason(preview, decisions)
  if (validation) return validation
  if (!hasApplicableChanges(preview, decisions, applySettings)) {
    return t('config.confirm.noChanges')
  }
  return null
}

/**
 * 构造 `applyConfigImport` 请求：沿用产生预览时的同一份 `content` 与 `previewToken`。
 * 跳过的登记项不携带信任/自启确认；只有重新定位才传目录。
 */
export function buildApplyRequest(
  content: string,
  preview: ConfigImportPreview,
  decisions: DecisionMap,
  applySettings: boolean,
): ConfigImportApplyRequest {
  const items: ConfigImportDecision[] = preview.registrations.map((item) => {
    const decision = decisionFor(decisions, item)
    const action = decision.action
    const entry: ConfigImportDecision = {
      index: item.index,
      action,
      trustConfirmed:
        action !== 'skip' && actionNeedsTrust(action) && decision.trustConfirmed,
      autoStartConfirmed:
        action !== 'skip' && item.autoStartRequested && decision.autoStartConfirmed,
    }
    if (action === 'relocate') entry.directory = decision.directory.trim()
    return entry
  })
  return {
    content,
    previewToken: preview.previewToken,
    applySettings: applySettings && preview.settingsDiff.length > 0,
    decisions: items,
  }
}
