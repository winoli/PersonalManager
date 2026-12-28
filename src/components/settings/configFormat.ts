/**
 * 设置页配置导入导出的纯展示辅助：格式版本、设置项、策略摘要、导出文件名与下载。
 * 所有面向用户的文案都来自 `t()`；未知后端值原样展示，不猜测含义。
 */
import type {
  ConfigExportSettings,
  ConfigImportAction,
  ConfigServicePolicyDto,
  TaskPolicyDto,
} from '@/api/client'
import { t } from '@/i18n'

import { channelTypeLabel, notificationLevelLabel, routeScopeLabel } from './notificationModel'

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
    case 'quietHours':
      return t('config.preview.settingField.quietHours')
    case 'gateway':
      return t('config.preview.settingField.gateway')
    case 'notificationChannels':
      return t('config.preview.settingField.notificationChannels')
    case 'notificationRoutes':
      return t('config.preview.settingField.notificationRoutes')
    case 'aiProviders':
      return t('config.preview.settingField.aiProviders')
    case 'modelRoutes':
      return t('config.preview.settingField.modelRoutes')
    case 'externalCallers':
      return t('config.preview.settingField.externalCallers')
    default:
      return field
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function stringField(record: Record<string, unknown>, key: string): string | null {
  const value = record[key]
  return typeof value === 'string' && value.length > 0 ? value : null
}

function numberField(record: Record<string, unknown>, key: string): number | null {
  const value = record[key]
  return typeof value === 'number' && Number.isFinite(value) ? value : null
}

function formatList(values: unknown, describe: (item: unknown) => string): string {
  if (!Array.isArray(values)) return formatSettingScalar(values)
  if (values.length === 0) return t('config.preview.valueNone')
  return values.map(describe).join('、')
}

function describeQuietHours(value: unknown): string {
  if (!isRecord(value)) return formatSettingScalar(value)
  if (value.enabled !== true) return t('config.preview.quietHours.disabled')
  const start = stringField(value, 'start')
  const end = stringField(value, 'end')
  if (!start || !end) return t('config.preview.valueNone')
  return t('config.preview.quietHours.summary', {
    start,
    end,
    errorPolicy:
      value.allowError === true
        ? t('config.preview.quietHours.allowError')
        : t('config.preview.quietHours.blockError'),
  })
}

function describeGateway(value: unknown): string {
  if (!isRecord(value)) return formatSettingScalar(value)
  const parts: string[] = [
    value.enabled === true
      ? t('config.preview.gateway.enabled')
      : t('config.preview.gateway.disabled'),
  ]
  const port = numberField(value, 'port')
  if (port !== null) parts.push(t('config.preview.gateway.port', { port }))
  const host = stringField(value, 'listenHost')
  if (host) parts.push(t('config.preview.gateway.host', { host }))
  if (value.autoStart === true) parts.push(t('config.preview.gateway.autoStart'))
  return parts.join(' · ')
}

function describeNotificationChannel(value: unknown): string {
  if (!isRecord(value)) return formatSettingScalar(value)
  const name = stringField(value, 'name') ?? t('config.preview.valueNone')
  const type = channelTypeLabel(String(value.type ?? ''))
  const state =
    value.enabled === true
      ? t('config.preview.notificationChannel.enabled')
      : t('config.preview.notificationChannel.disabled')
  return t('config.preview.notificationChannel.item', { name, type, state })
}

function describeNotificationRoute(value: unknown): string {
  if (!isRecord(value)) return formatSettingScalar(value)
  const name = stringField(value, 'name') ?? t('config.preview.valueNone')
  const channels = Array.isArray(value.channelNames)
    ? value.channelNames.map(String).join('、') || t('config.preview.notificationRoute.noChannels')
    : t('config.preview.notificationRoute.noChannels')
  const parts: string[] = []
  const scope = stringField(value, 'sourceScope')
  if (scope) parts.push(routeScopeLabel(scope))
  const level = stringField(value, 'minLevel')
  if (level) parts.push(notificationLevelLabel(level))
  const suffix = parts.length > 0 ? `（${parts.join(' · ')}）` : ''
  return `${name} → ${channels}${suffix}`
}

function describeAiProvider(value: unknown): string {
  if (!isRecord(value)) return formatSettingScalar(value)
  const name = stringField(value, 'name') ?? t('config.preview.valueNone')
  const models = Array.isArray(value.models)
    ? value.models.map(String).join('、') || t('config.preview.aiProvider.noModels')
    : t('config.preview.aiProvider.noModels')
  return t('config.preview.aiProvider.item', { name, models })
}

function describeModelRoute(value: unknown): string {
  if (!isRecord(value)) return formatSettingScalar(value)
  const alias = stringField(value, 'alias') ?? t('config.preview.valueNone')
  const targets = Array.isArray(value.targets)
    ? value.targets
        .map((target) => {
          if (!isRecord(target)) return formatSettingScalar(target)
          const providerName = stringField(target, 'providerName') ?? t('config.preview.valueNone')
          const model = stringField(target, 'model') ?? t('config.preview.valueNone')
          return `${providerName} / ${model}`
        })
        .join(' → ') || t('config.preview.modelRoute.noTargets')
    : t('config.preview.modelRoute.noTargets')
  return t('config.preview.modelRoute.item', { alias, targets })
}

function describeExternalCaller(value: unknown): string {
  if (!isRecord(value)) return formatSettingScalar(value)
  const name = stringField(value, 'name') ?? t('config.preview.valueNone')
  const rpm = numberField(value, 'controlRpmLimit')
  if (rpm === null) return name
  return t('config.preview.externalCaller.item', { name, rpm })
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

/** 设置差异的值：已知枚举译为中文，对象/数组模块渲染为可读摘要而非原始 JSON。 */
export function formatSettingValue(field: string, value: unknown): string {
  switch (field) {
    case 'theme':
    case 'preferredLightTheme':
    case 'preferredDarkTheme':
      return formatThemeValue(value)
    case 'density':
      if (value === 'comfortable') return t('config.preview.density.comfortable')
      if (value === 'compact') return t('config.preview.density.compact')
      break
    case 'quietHours':
      return describeQuietHours(value)
    case 'gateway':
      return describeGateway(value)
    case 'notificationChannels':
      return formatList(value, describeNotificationChannel)
    case 'notificationRoutes':
      return formatList(value, describeNotificationRoute)
    case 'aiProviders':
      return formatList(value, describeAiProvider)
    case 'modelRoutes':
      return formatList(value, describeModelRoute)
    case 'externalCallers':
      return formatList(value, describeExternalCaller)
    default:
      break
  }
  return formatSettingScalar(value)
}

// ---------------------------------------------------------------------------
// 导出摘要模块
// ---------------------------------------------------------------------------

/**
 * 汇总导出文档包含的设置模块（外观 / 通知 / 网关 / AI / 调用方），
 * 登记项数量由调用方单独展示；未包含的模块不出现。
 */
export function describeExportModules(settings: ConfigExportSettings): string[] {
  const modules: string[] = [t('config.export.module.appearance')]
  if (settings.quietHours !== undefined) {
    modules.push(t('config.export.module.quietHours'))
  }
  if (settings.notificationChannels?.length) {
    modules.push(
      t('config.export.module.notificationChannels', {
        count: settings.notificationChannels.length,
      }),
    )
  }
  if (settings.notificationRoutes?.length) {
    modules.push(
      t('config.export.module.notificationRoutes', { count: settings.notificationRoutes.length }),
    )
  }
  if (settings.gateway !== undefined) modules.push(t('config.export.module.gateway'))
  if (settings.aiProviders?.length) {
    modules.push(
      t('config.export.module.aiProviders', { count: settings.aiProviders.length }),
    )
  }
  if (settings.modelRoutes?.length) {
    modules.push(t('config.export.module.modelRoutes', { count: settings.modelRoutes.length }))
  }
  if (settings.externalCallers?.length) {
    modules.push(
      t('config.export.module.externalCallers', { count: settings.externalCallers.length }),
    )
  }
  return modules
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
