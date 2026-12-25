/**
 * 任务计划的表单模型与本地校验（纯函数）。
 *
 * 后端 `ScheduleSpec::validate` 与调度引擎是最终权威：
 * - daily / weekly 保存本地时刻 `HH:MM:SS` 与 IANA 时区；
 * - interval 保存 UTC 锚点与不少于 60 秒的周期，不使用时区；
 * - cron 为固定五字段（分钟 小时 日 月 星期），不支持秒与年份。
 * 这里只做与后端一致的基础边界检查，并阻止明显无效的输入提交。
 */
import type { ScheduleSpec } from '@/api/client'
import { t } from '@/i18n'

export type ScheduleKind = ScheduleSpec['type']
export type Weekday = 'Mon' | 'Tue' | 'Wed' | 'Thu' | 'Fri' | 'Sat' | 'Sun'

export const WEEKDAYS: readonly Weekday[] = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun']

export type ScheduleField =
  | 'localTime'
  | 'weekday'
  | 'timeZone'
  | 'intervalPeriod'
  | 'intervalAnchor'
  | 'cron'

export type ScheduleFieldErrors = Partial<Record<ScheduleField, string>>

export interface ScheduleFormState {
  kind: ScheduleKind
  /** 用户输入的本地时间（`HH:MM` 或 `HH:MM:SS`）。 */
  localTime: string
  weekday: Weekday
  /** IANA 时区 ID（daily / weekly / cron 使用）。 */
  timeZone: string
  /** 固定间隔周期（秒，字符串形式便于受控输入）。 */
  intervalPeriodSeconds: string
  /** 固定间隔首次触发起点（本地 datetime-local 值）。 */
  intervalAnchorLocal: string
  cronExpression: string
}

export type ScheduleBuildResult =
  | { ok: true; spec: ScheduleSpec }
  | { ok: false; errors: ScheduleFieldErrors }

function pad(value: number): string {
  return String(value).padStart(2, '0')
}

export function isValidTimeZone(value: string): boolean {
  const zone = value.trim()
  if (zone.length === 0) return false
  try {
    new Intl.DateTimeFormat('en-US', { timeZone: zone })
    return true
  } catch {
    return false
  }
}

/** 浏览器本地时区；无法检测时回退 UTC。 */
export function defaultTimeZone(): string {
  try {
    const zone = Intl.DateTimeFormat().resolvedOptions().timeZone
    if (typeof zone === 'string' && zone.length > 0 && isValidTimeZone(zone)) return zone
  } catch {
    // 回退 UTC
  }
  return 'UTC'
}

/** RFC 3339 时间转 datetime-local 值（本地时间 `YYYY-MM-DDTHH:mm:ss`）；无效返回空串。 */
export function formatLocalDateTime(iso: string): string {
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) return ''
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(
    date.getHours(),
  )}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`
}

const LOCAL_DATE_TIME_PATTERN = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2})?$/

/** datetime-local 本地时间转 UTC RFC 3339；格式或时刻无效返回 null。 */
export function localDateTimeToIso(value: string): string | null {
  const text = value.trim()
  if (!LOCAL_DATE_TIME_PATTERN.test(text)) return null
  const date = new Date(text)
  if (Number.isNaN(date.getTime())) return null
  return date.toISOString()
}

const TIME_PATTERN = /^(\d{2}):(\d{2})(?::(\d{2}))?$/

/** 本地时间归一化为 `HH:MM:SS`；无效返回 null。 */
export function normalizeLocalTime(value: string): string | null {
  const match = TIME_PATTERN.exec(value.trim())
  if (!match) return null
  const hours = Number(match[1])
  const minutes = Number(match[2])
  const seconds = match[3] === undefined ? 0 : Number(match[3])
  if (hours > 23 || minutes > 59 || seconds > 59) return null
  return `${pad(hours)}:${pad(minutes)}:${pad(seconds)}`
}

function normalizeWeekday(value: string): Weekday {
  const candidate = (value.charAt(0).toUpperCase() + value.slice(1).toLowerCase()) as Weekday
  return WEEKDAYS.includes(candidate) ? candidate : 'Mon'
}

function parseInteger(value: string): number | null {
  const text = value.trim()
  if (!/^-?\d+$/.test(text)) return null
  const parsed = Number(text)
  return Number.isSafeInteger(parsed) ? parsed : null
}

function normalizeCron(raw: string): string {
  return raw
    .trim()
    .split(/\s+/)
    .filter((part) => part.length > 0)
    .join(' ')
}

/** 用已保存的 ScheduleSpec（或空）初始化表单；默认值：每日 09:00:00、本机时区、周一。 */
export function scheduleToForm(spec: ScheduleSpec | null): ScheduleFormState {
  const base: ScheduleFormState = {
    kind: 'daily',
    localTime: '09:00:00',
    weekday: 'Mon',
    timeZone: defaultTimeZone(),
    intervalPeriodSeconds: '3600',
    intervalAnchorLocal: '',
    cronExpression: '',
  }
  if (!spec) return base
  switch (spec.type) {
    case 'daily':
      return { ...base, kind: 'daily', localTime: spec.localTime, timeZone: spec.timeZone }
    case 'weekly':
      return {
        ...base,
        kind: 'weekly',
        localTime: spec.localTime,
        weekday: normalizeWeekday(spec.weekday),
        timeZone: spec.timeZone,
      }
    case 'interval':
      return {
        ...base,
        kind: 'interval',
        intervalPeriodSeconds: String(spec.periodSecs),
        intervalAnchorLocal: formatLocalDateTime(spec.anchorAt),
      }
    case 'cron':
      return { ...base, kind: 'cron', cronExpression: spec.expression, timeZone: spec.timeZone }
    default:
      return base
  }
}

/** 校验并构造 ScheduleSpec；字段错误按字段名返回。 */
export function buildScheduleSpec(form: ScheduleFormState): ScheduleBuildResult {
  const errors: ScheduleFieldErrors = {}
  const timeZone = form.timeZone.trim()
  if (form.kind !== 'interval' && !isValidTimeZone(timeZone)) {
    errors.timeZone = t('task.schedule.error.timeZone')
  }

  switch (form.kind) {
    case 'daily': {
      const localTime = normalizeLocalTime(form.localTime)
      if (!localTime) errors.localTime = t('task.schedule.error.localTime')
      if (Object.keys(errors).length > 0 || !localTime) return { ok: false, errors }
      return { ok: true, spec: { type: 'daily', localTime, timeZone } }
    }
    case 'weekly': {
      const localTime = normalizeLocalTime(form.localTime)
      if (!localTime) errors.localTime = t('task.schedule.error.localTime')
      if (!WEEKDAYS.includes(form.weekday)) {
        errors.weekday = t('task.schedule.error.weekday')
      }
      if (Object.keys(errors).length > 0 || !localTime) return { ok: false, errors }
      return {
        ok: true,
        spec: { type: 'weekly', localTime, weekday: form.weekday, timeZone },
      }
    }
    case 'interval': {
      const periodSecs = parseInteger(form.intervalPeriodSeconds)
      if (periodSecs === null || periodSecs < 60) {
        errors.intervalPeriod = t('task.schedule.error.intervalPeriod')
      }
      const anchorAt = localDateTimeToIso(form.intervalAnchorLocal)
      if (!anchorAt) errors.intervalAnchor = t('task.schedule.error.intervalAnchor')
      if (Object.keys(errors).length > 0 || periodSecs === null || !anchorAt) {
        return { ok: false, errors }
      }
      return { ok: true, spec: { type: 'interval', anchorAt, periodSecs } }
    }
    case 'cron': {
      const expression = normalizeCron(form.cronExpression)
      if (expression.length === 0 || expression.split(' ').length !== 5) {
        errors.cron = t('task.schedule.error.cron')
      }
      if (Object.keys(errors).length > 0) return { ok: false, errors }
      return { ok: true, spec: { type: 'cron', expression, timeZone } }
    }
    default:
      return { ok: false, errors }
  }
}
