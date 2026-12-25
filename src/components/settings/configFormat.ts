/**
 * 设置页配置导入导出的纯展示辅助：格式版本、设置项、策略摘要、导出文件名与下载。
 * 所有面向用户的文案都来自 `t()`；未知后端值原样展示，不猜测含义。
 */
import type {
  ConfigImportAction,
  ConfigServicePolicyDto,
  TaskPolicyDto,
} from '@/api/client'
import { t } from '@/i18n'

function pad(value: number, length = 2): string {
  return String(value).padStart(length, '0')
}

/** formatVersion 到已发布格式名称的映射（v1.0=1、v1.1=2、v1.2=3）。 */
export function formatConfigVersion(version: number): string {
  switch (version) {
    case 3:
      return t('config.preview.format.v1_2')
    case 2:
      return t('config.preview.format.v1_1')
    case 1:
      return t('config.preview.format.v1_0')
    default:
      return t('config.preview.format.unknown', { version })
  }
}

export function formatSettingField(field: string): string {
  switch (field) {
    case 'theme':
      return t('config.preview.settingField.theme')
    case 'preferredLightTheme':
      return t('config.preview.settingField.preferredLightTheme')
    case 'preferredDarkTheme':
      return t('config.preview.settingField.preferredDarkTheme')
    case 'density':
      return t('config.preview.settingField.density')
    default:
      return field
  }
}

function formatSettingScalar(value: unknown): string {
  if (value === null || value === undefined) return t('config.preview.valueNone')
  if (typeof value === 'string') {
    return value.length > 0 ? value : t('config.preview.valueNone')
  }
  if (typeof value === 'number' || typeof value === 'boolean') return String(value)
  try {
    return JSON.stringify(value)
  } catch {
    return String(value)
  }
}

function formatThemeValue(value: unknown): string {
  if (typeof value !== 'string') return formatSettingScalar(value)
  switch (value) {
    case 'system':
      return t('config.preview.theme.system')
    case 'notion-linear':
      return t('config.preview.theme.notion_linear')
    case 'cyberpunk-2077':
      return t('config.preview.theme.cyberpunk_2077')
    default:
      return value
  }
}

/** 设置差异的值：已知枚举译为中文，其他标量原样展示。 */
export function formatSettingValue(field: string, value: unknown): string {
  if (field === 'theme' || field === 'preferredLightTheme' || field === 'preferredDarkTheme') {
    return formatThemeValue(value)
  }
  if (field === 'density') {
    if (value === 'comfortable') return t('config.preview.density.comfortable')
    if (value === 'compact') return t('config.preview.density.compact')
  }
  return formatSettingScalar(value)
}

export function configActionLabel(action: ConfigImportAction): string {
  switch (action) {
    case 'skip':
      return t('config.action.skip')
    case 'add':
      return t('config.action.add')
    case 'update_policy':
      return t('config.action.updatePolicy')
    case 'relocate':
      return t('config.action.relocate')
    default:
      // 后端未来新增动作时原样展示，不猜测文案。
      return String(action)
  }
}

function yesNo(value: boolean): string {
  return value ? t('common.yes') : t('common.no')
}

function overlapPolicyLabel(policy: string): string {
  switch (policy) {
    case 'skip':
      return t('config.overlap.skip')
    case 'queue_one':
      return t('config.overlap.queueOne')
    case 'parallel':
      return t('config.overlap.parallel')
    default:
      return policy
  }
}

export function describeTaskPolicy(policy: TaskPolicyDto): string {
  return t('config.item.taskPolicySummary', {
    timeout:
      policy.timeoutSeconds === null ? t('config.policy.none') : policy.timeoutSeconds,
    retries: policy.maxRetries,
    interval: policy.retryIntervalSeconds,
    grace: policy.stopGraceSeconds,
    overlap: overlapPolicyLabel(policy.overlapPolicy),
    parallel: policy.maxParallelExecutions,
  })
}

export function describeServicePolicy(policy: ConfigServicePolicyDto): string {
  return t('config.item.servicePolicySummary', {
    autoStart: yesNo(policy.autoStart),
    readyTimeout: policy.readyTimeoutSeconds,
    maxRestarts: policy.maxRestarts,
    backoff: policy.restartBackoffSeconds.join(', ') || t('config.policy.none'),
    stable: policy.stableResetSeconds,
    grace: policy.stopGraceSeconds,
    autoRestart: yesNo(policy.autoRestart),
  })
}

/** 导出文件名：`personal-manager-config-v3-YYYYMMDD-HHmmss.json`，时间无效时退回当前时间。 */
export function configExportFileName(exportedAt?: string | null): string {
  const parsed = exportedAt ? new Date(exportedAt) : new Date()
  const date = Number.isNaN(parsed.getTime()) ? new Date() : parsed
  const stamp = `${date.getFullYear()}${pad(date.getMonth() + 1)}${pad(date.getDate())}-${pad(
    date.getHours(),
  )}${pad(date.getMinutes())}${pad(date.getSeconds())}`
  return `personal-manager-config-v3-${stamp}.json`
}

export type DownloadOutcome = 'started' | 'unavailable'

/**
 * 通过浏览器/WebView 的 Blob 下载保存 JSON 文本。
 * 环境不支持 Blob 下载或调用失败时返回 `unavailable`，由界面引导复制 JSON 手动保存。
 */
export function downloadJsonFile(fileName: string, text: string): DownloadOutcome {
  try {
    if (
      typeof URL === 'undefined' ||
      typeof URL.createObjectURL !== 'function' ||
      typeof document === 'undefined'
    ) {
      return 'unavailable'
    }
    const blob = new Blob([text], { type: 'application/json' })
    const url = URL.createObjectURL(blob)
    const anchor = document.createElement('a')
    anchor.href = url
    anchor.download = fileName
    anchor.rel = 'noopener'
    document.body.appendChild(anchor)
    anchor.click()
    anchor.remove()
    if (typeof URL.revokeObjectURL === 'function') URL.revokeObjectURL(url)
    return 'started'
  } catch {
    return 'unavailable'
  }
}
