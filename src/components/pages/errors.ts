/**
 * 页面层的失败分类：区分“明确失败”和“提交结果待确认”。
 *
 * - 带 IPC 信封且 `retryable !== true` 的错误是明确失败（如校验、不可用、冲突），
 *   后端确定没有受理。
 * - `retryable === true` 或没有 IPC 信封（超时、传输中断等）时，后端可能已经
 *   受理请求，界面显示“提交结果待确认”，重试沿用同一个幂等键。
 */
import { errorMessage } from '@/components/shell/format'

export interface FailureInfo {
  message: string
  code: string | null
  /** IPC 信封里的机器可读细节（如 `preview_stale`），没有时为 null。 */
  detail: string | null
  retryable: boolean | null
  uncertain: boolean
}

export function describeFailure(error: unknown): FailureInfo {
  let code: string | null = null
  let detail: string | null = null
  let retryable: boolean | null = null
  if (error && typeof error === 'object') {
    const record = error as Record<string, unknown>
    if (typeof record.code === 'string' && record.code.length > 0) code = record.code
    if (typeof record.detail === 'string' && record.detail.length > 0) detail = record.detail
    if (typeof record.retryable === 'boolean') retryable = record.retryable
  }
  return {
    message: errorMessage(error),
    code,
    detail,
    retryable,
    uncertain: retryable === true || code === null,
  }
}
