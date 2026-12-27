/**
 * 任务策略与服务策略的表单模型与本地校验（纯函数）。
 *
 * 边界与后端 `TaskPolicy::validate` / `ServicePolicy::validate` 保持一致：
 * - 任务：timeoutSeconds 可空或 1–604800；maxRetries 0–10；retryIntervalSeconds 1–86400；
 *   stopGraceSeconds 1–300；maxParallelExecutions 1–16。
 * - 服务：readyTimeoutSeconds 1–3600；maxRestarts 0–10；restartBackoffSeconds 1–10 项、每项 1–3600；
 *   stableResetSeconds 60–86400；stopGraceSeconds 1–300。
 * 后端仍是最终权威，保存失败的错误由界面回显。
 */
import type { OverlapPolicy, ServicePolicyDto, TaskPolicyDto } from '@/api/client'
import { t } from '@/i18n'

const DEFAULT_MAX_PARALLEL = 4

function parseInteger(raw: string): number | null {
  const text = raw.trim()
  if (!/^-?\d+$/.test(text)) return null
  const value = Number(text)
  return Number.isSafeInteger(value) ? value : null
}

// ---------------------------------------------------------------------------
// 任务策略
// ---------------------------------------------------------------------------

export interface TaskPolicyFormState {
  overlapPolicy: OverlapPolicy
  maxParallelExecutions: string
  timeoutSeconds: string
  maxRetries: string
  retryIntervalSeconds: string
  stopGraceSeconds: string
}

export type TaskPolicyField =
  | 'overlapPolicy'
  | 'maxParallel'
  | 'timeoutSeconds'
  | 'maxRetries'
  | 'retryIntervalSeconds'
  | 'stopGraceSeconds'

export type TaskPolicyFieldErrors = Partial<Record<TaskPolicyField, string>>

export type TaskPolicyBuildResult =
  | { ok: true; policy: TaskPolicyDto }
  | { ok: false; errors: TaskPolicyFieldErrors }

export function taskPolicyToForm(policy: TaskPolicyDto): TaskPolicyFormState {
  return {
    overlapPolicy: policy.overlapPolicy,
    maxParallelExecutions: String(policy.maxParallelExecutions),
    timeoutSeconds: policy.timeoutSeconds === null ? '' : String(policy.timeoutSeconds),
    maxRetries: String(policy.maxRetries),
    retryIntervalSeconds: String(policy.retryIntervalSeconds),
    stopGraceSeconds: String(policy.stopGraceSeconds),
  }
}

export function sameTaskPolicyForm(a: TaskPolicyFormState, b: TaskPolicyFormState): boolean {
  return (
    a.overlapPolicy === b.overlapPolicy &&
    a.maxParallelExecutions === b.maxParallelExecutions &&
    a.timeoutSeconds === b.timeoutSeconds &&
    a.maxRetries === b.maxRetries &&
    a.retryIntervalSeconds === b.retryIntervalSeconds &&
    a.stopGraceSeconds === b.stopGraceSeconds
  )
}

export function buildTaskPolicy(form: TaskPolicyFormState): TaskPolicyBuildResult {
  const errors: TaskPolicyFieldErrors = {}

  let timeoutSeconds: number | null = null
  const timeoutRaw = form.timeoutSeconds.trim()
  if (timeoutRaw.length > 0) {
    const parsed = parseInteger(timeoutRaw)
    if (parsed === null || parsed < 1 || parsed > 604800) {
      errors.timeoutSeconds = t('task.policy.errors.timeout')
    } else {
      timeoutSeconds = parsed
    }
  }

  const maxRetries = parseInteger(form.maxRetries)
  if (maxRetries === null || maxRetries < 0 || maxRetries > 10) {
    errors.maxRetries = t('task.policy.errors.maxRetries')
  }

  const retryIntervalSeconds = parseInteger(form.retryIntervalSeconds)
  if (
    retryIntervalSeconds === null ||
    retryIntervalSeconds < 1 ||
    retryIntervalSeconds > 86400
  ) {
    errors.retryIntervalSeconds = t('task.policy.errors.retryInterval')
  }

  const stopGraceSeconds = parseInteger(form.stopGraceSeconds)
  if (stopGraceSeconds === null || stopGraceSeconds < 1 || stopGraceSeconds > 300) {
    errors.stopGraceSeconds = t('task.policy.errors.stopGrace')
  }

  // 最大并行实例上限只在“允许并行”时有意义；后端对任何重叠策略都校验其范围，
  // 因此非并行时忽略无效草稿并回退到安全默认值，保留范围内的已填值。
  const parsedParallel = parseInteger(form.maxParallelExecutions)
  const parallelValid = parsedParallel !== null && parsedParallel >= 1 && parsedParallel <= 16
  let maxParallelExecutions = parallelValid ? (parsedParallel as number) : DEFAULT_MAX_PARALLEL
  if (form.overlapPolicy === 'parallel' && !parallelValid) {
    errors.maxParallel = t('task.policy.errors.maxParallel')
    maxParallelExecutions = DEFAULT_MAX_PARALLEL
  }

  if (
    Object.keys(errors).length > 0 ||
    maxRetries === null ||
    retryIntervalSeconds === null ||
    stopGraceSeconds === null
  ) {
    return { ok: false, errors }
  }

  return {
    ok: true,
    policy: {
      timeoutSeconds,
      maxRetries,
      retryIntervalSeconds,
      stopGraceSeconds,
      overlapPolicy: form.overlapPolicy,
      maxParallelExecutions,
    },
  }
}

// ---------------------------------------------------------------------------
// 服务策略
// ---------------------------------------------------------------------------

export interface ServicePolicyFormState {
  autoStart: boolean
  readyTimeoutSeconds: string
  autoRestartEnabled: boolean
  maxRestarts: string
  /** 逗号分隔的退避秒数序列，例如 `5, 15, 30`。 */
  restartBackoffSeconds: string
  stableResetSeconds: string
  stopGraceSeconds: string
}

export type ServicePolicyField =
  | 'readyTimeoutSeconds'
  | 'maxRestarts'
  | 'restartBackoffSeconds'
  | 'stableResetSeconds'
  | 'stopGraceSeconds'

export type ServicePolicyFieldErrors = Partial<Record<ServicePolicyField, string>>

export type ServicePolicyBuildResult =
  | { ok: true; policy: ServicePolicyDto }
  | { ok: false; errors: ServicePolicyFieldErrors }

export function servicePolicyToForm(policy: ServicePolicyDto): ServicePolicyFormState {
  return {
    autoStart: policy.autoStart,
    readyTimeoutSeconds: String(policy.readyTimeoutSeconds),
    autoRestartEnabled: policy.autoRestartEnabled,
    maxRestarts: String(policy.maxRestarts),
    restartBackoffSeconds: policy.restartBackoffSeconds.join(', '),
    stableResetSeconds: String(policy.stableResetSeconds),
    stopGraceSeconds: String(policy.stopGraceSeconds),
  }
}

export function sameServicePolicyForm(
  a: ServicePolicyFormState,
  b: ServicePolicyFormState,
): boolean {
  return (
    a.autoStart === b.autoStart &&
    a.readyTimeoutSeconds === b.readyTimeoutSeconds &&
    a.autoRestartEnabled === b.autoRestartEnabled &&
    a.maxRestarts === b.maxRestarts &&
    a.restartBackoffSeconds === b.restartBackoffSeconds &&
    a.stableResetSeconds === b.stableResetSeconds &&
    a.stopGraceSeconds === b.stopGraceSeconds
  )
}

/** 解析退避序列：支持英文/中文逗号与空白分隔；要求 1–10 项、每项 1–3600 的整数。 */
function parseBackoffList(raw: string): number[] | null {
  const items = raw
    .trim()
    .split(/[,，\s]+/)
    .filter((item) => item.length > 0)
  if (items.length < 1 || items.length > 10) return null
  const values: number[] = []
  for (const item of items) {
    const parsed = parseInteger(item)
    if (parsed === null || parsed < 1 || parsed > 3600) return null
    values.push(parsed)
  }
  return values
}

export function buildServicePolicy(form: ServicePolicyFormState): ServicePolicyBuildResult {
  const errors: ServicePolicyFieldErrors = {}

  const readyTimeoutSeconds = parseInteger(form.readyTimeoutSeconds)
  if (
    readyTimeoutSeconds === null ||
    readyTimeoutSeconds < 1 ||
    readyTimeoutSeconds > 3600
  ) {
    errors.readyTimeoutSeconds = t('service.policy.errors.readyTimeout')
  }

  const maxRestarts = parseInteger(form.maxRestarts)
  if (maxRestarts === null || maxRestarts < 0 || maxRestarts > 10) {
    errors.maxRestarts = t('service.policy.errors.maxRestarts')
   }

  const restartBackoffSeconds = parseBackoffList(form.restartBackoffSeconds)
  if (restartBackoffSeconds === null) {
    errors.restartBackoffSeconds = t('service.policy.errors.backoff')
  }

  const stableResetSeconds = parseInteger(form.stableResetSeconds)
  if (
    stableResetSeconds === null ||
    stableResetSeconds < 60 ||
    stableResetSeconds > 86400
  ) {
    errors.stableResetSeconds = t('service.policy.errors.stableReset')
  }

  const stopGraceSeconds = parseInteger(form.stopGraceSeconds)
  if (stopGraceSeconds === null || stopGraceSeconds < 1 || stopGraceSeconds > 300) {
    errors.stopGraceSeconds = t('service.policy.errors.stopGrace')
  }

  if (
    Object.keys(errors).length > 0 ||
    readyTimeoutSeconds === null ||
    maxRestarts === null ||
    restartBackoffSeconds === null ||
    stableResetSeconds === null ||
    stopGraceSeconds === null
  ) {
    return { ok: false, errors }
  }

  return {
    ok: true,
    policy: {
      autoStart: form.autoStart,
      readyTimeoutSeconds,
      maxRestarts,
      restartBackoffSeconds,
      autoRestartEnabled: form.autoRestartEnabled,
      stableResetSeconds,
      stopGraceSeconds,
    },
  }
}
