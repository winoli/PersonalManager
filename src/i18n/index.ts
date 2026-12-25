import { zhCN, type MessageKey, type Messages } from './zh-CN'

export type { MessageKey, Messages }
export type MessageParams = Record<string, string | number>
export type LocaleCode = 'zh-CN'

const CATALOG: Record<LocaleCode, Messages> = {
  'zh-CN': zhCN,
}

let activeLocale: LocaleCode = 'zh-CN'

export function getLocale(): LocaleCode {
  return activeLocale
}

/** 仅内置 zh-CN；保留 setter 以便后续接入语言切换。 */
export function setLocale(locale: LocaleCode): void {
  activeLocale = locale
}

/**
 * 按 key 取文案并替换 `{name}` 占位符。
 * 找不到 key 时返回 key 本身，便于测试暴露遗漏。
 */
export function t(key: MessageKey, params?: MessageParams): string {
  const template: string | undefined = CATALOG[activeLocale]?.[key] ?? zhCN[key]
  if (template === undefined) return key
  if (!params) return template
  return template.replace(/\{(\w+)\}/g, (match, name: string) => {
    const value = params[name]
    return value === undefined ? match : String(value)
  })
}

function toDate(value: string | number | Date | null | undefined): Date | null {
  if (value === null || value === undefined || value === '') return null
  const date = value instanceof Date ? value : new Date(value)
  return Number.isNaN(date.getTime()) ? null : date
}

function pad(value: number, length = 2): string {
  return String(value).padStart(length, '0')
}

/**
 * 本地日期时间，如 `2026-12-26 09:05:12`。无效输入返回占位符。
 * 悬停的完整 RFC 3339 时间由调用方通过 title 属性提供。
 */
export function formatDateTime(value: string | number | Date | null | undefined): string {
  const date = toDate(value)
  if (!date) return t('common.dash')
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`
}

/** 本地月日与时分，如 `12-26 09:05`。 */
export function formatShortDateTime(value: string | number | Date | null | undefined): string {
  const date = toDate(value)
  if (!date) return t('common.dash')
  return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`
}

/** 本地时分秒（日志时间戳），如 `09:05:12`。 */
export function formatClockTime(value: string | number | Date | null | undefined): string {
  const date = toDate(value)
  if (!date) return t('common.dash')
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`
}

/** 本地时分秒加毫秒，如 `09:05:12.042`。 */
export function formatClockTimeMs(value: string | number | Date | null | undefined): string {
  const date = toDate(value)
  if (!date) return t('common.dash')
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}.${pad(date.getMilliseconds(), 3)}`
}

/** 保留原始 RFC 3339 字符串供 title 展示；无效/缺失返回占位符。 */
export function isoTitle(value: string | null | undefined): string {
  if (!value) return t('common.dash')
  return toDate(value) ? value : t('common.dash')
}
