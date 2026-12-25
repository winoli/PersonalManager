/** 外壳通用格式化工具（与具体主题无关）。 */

/** 从 unknown 错误中提取可展示的摘要文案。 */
export function errorMessage(error: unknown, fallback = '后端未提供错误详情'): string {
  if (error instanceof Error) {
    const message = error.message.trim()
    return message.length > 0 ? message : fallback
  }
  if (typeof error === 'string') {
    const message = error.trim()
    return message.length > 0 ? message : fallback
  }
  if (error && typeof error === 'object' && 'message' in error) {
    const message = String((error as { message: unknown }).message ?? '').trim()
    return message.length > 0 ? message : fallback
  }
  return fallback
}

const BYTE_UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB'] as const

/**
 * 以二进制单位格式化容量，保证带明确单位。
 * 例如 0 → "0 B"，1536 → "1.5 KiB"，268435456 → "256 MiB"。
 */
export function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes) || bytes < 0) return '—'
  if (bytes < 1024) return `${Math.round(bytes)} B`
  let value = bytes
  let unitIndex = 0
  while (value >= 1024 && unitIndex < BYTE_UNITS.length - 1) {
    value /= 1024
    unitIndex += 1
  }
  const rounded = value >= 100 ? value.toFixed(0) : value.toFixed(1)
  return `${rounded} ${BYTE_UNITS[unitIndex]}`
}

/** 千分位整数，用于行数等计数。 */
export function formatCount(count: number | null | undefined): string {
  if (count === null || count === undefined || !Number.isFinite(count)) return '—'
  return Math.max(0, Math.round(count)).toLocaleString('zh-CN')
}
