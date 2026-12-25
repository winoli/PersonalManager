/** 运行时长与倒计时的本地化显示（`mm:ss` / `h:mm:ss`，与语言无关）。 */

function pad(value: number): string {
  return String(value).padStart(2, '0')
}

export function formatDurationMs(ms: number): string {
  const totalSeconds = Math.floor(Math.max(0, ms) / 1000)
  const hours = Math.floor(totalSeconds / 3600)
  const minutes = Math.floor((totalSeconds % 3600) / 60)
  const seconds = totalSeconds % 60
  if (hours > 0) return `${hours}:${pad(minutes)}:${pad(seconds)}`
  return `${pad(minutes)}:${pad(seconds)}`
}

function parseTime(value: string | null | undefined): number | null {
  if (!value) return null
  const parsed = Date.parse(value)
  return Number.isNaN(parsed) ? null : parsed
}

/** 从开始时间到 `now` 的已运行时长；开始时间无效时返回 null。 */
export function formatElapsed(start: string | null | undefined, now: number): string | null {
  const startedAt = parseTime(start)
  if (startedAt === null) return null
  return formatDurationMs(now - startedAt)
}

/** 距目标时间的倒计时；已过期显示 `00:00`。目标时间无效时返回 null。 */
export function formatCountdown(target: string | null | undefined, now: number): string | null {
  const targetAt = parseTime(target)
  if (targetAt === null) return null
  return formatDurationMs(targetAt - now)
}

/** 开始到结束之间的耗时；任一无效或早于开始（时钟偏差）时返回 null 或 0。 */
export function formatSpan(
  start: string | null | undefined,
  finish: string | null | undefined,
): string | null {
  const startedAt = parseTime(start)
  const finishedAt = parseTime(finish)
  if (startedAt === null || finishedAt === null) return null
  return formatDurationMs(Math.max(0, finishedAt - startedAt))
}
