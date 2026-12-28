/**
 * 协议诊断数据模型（doc/03 §21、doc/04 §15.3）。
 *
 * 后端把协议警告作为不透明的 `unknown[]` 返回（`getExecutionDetail`
 * 的 `protocolWarnings` 字段；插件动作运行则是 `result.warnings`
 * 字符串数组）。这里做宽容归一化：已知字段尽量提取，未知形状原样
 * 保留在 `raw` 供展开查看。绝不伪造警告内容。
 */

export interface NormalizedProtocolWarning {
  /** 列表渲染与展开状态用的稳定键。 */
  key: string
  /** 归属的运行 ID（尝试/动作运行）；后端未提供时为 null。 */
  runId: string | null
  /** 归属的尝试序号；无归属时为 null。 */
  attemptNo: number | null
  /** 机器可读警告码；未知形状时为 null。 */
  code: string | null
  /** 人类可读信息；未知形状回退为后端原始值的字符串形式。 */
  message: string
  createdAt: string | null
  seq: number | null
  /** 后端原始载荷（不含敏感输入），供“展开原始诊断载荷”。 */
  raw: unknown
}

export interface ProtocolWarningGroup {
  key: string
  runId: string | null
  attemptNo: number | null
  warnings: NormalizedProtocolWarning[]
}

function optionalString(value: unknown): string | null {
  return typeof value === 'string' && value.trim().length > 0 ? value.trim() : null
}

function optionalNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null
}

function asText(value: unknown): string {
  if (value === null || value === undefined) return ''
  if (typeof value === 'string') return value
  try {
    return JSON.stringify(value)
  } catch {
    return String(value)
  }
}

/** 把一段后端返回的协议警告（任意形状）归一化；空形状返回 null。 */
export function normalizeProtocolWarning(raw: unknown, index: number): NormalizedProtocolWarning | null {
  if (raw === null || raw === undefined) return null
  if (typeof raw === 'string') {
    if (raw.trim().length === 0) return null
    return {
      key: `w${index}`,
      runId: null,
      attemptNo: null,
      code: null,
      message: raw,
      createdAt: null,
      seq: null,
      raw,
    }
  }
  // 数字、布尔等原始值不构成可读的警告，丢弃而不是猜测含义。
  if (typeof raw !== 'object') {
    return null
  }
  const record = raw as Record<string, unknown>
  const message =
    optionalString(record.message) ??
    optionalString(record.detail) ??
    optionalString(record.text) ??
    asText(record.message ?? record.detail ?? record.text ?? '')
  if (!message) return null
  return {
    key: `w${index}`,
    runId:
      optionalString(record.runId) ??
      optionalString(record.run_id) ??
      optionalString(record.attemptId) ??
      optionalString(record.attempt_id),
    attemptNo:
      optionalNumber(record.attemptNo) ??
      optionalNumber(record.attempt_no) ??
      optionalNumber(record.attempt),
    code:
      optionalString(record.code) ??
      optionalString(record.warningCode) ??
      optionalString(record.warning_code),
    message,
    createdAt: optionalString(record.createdAt) ?? optionalString(record.created_at),
    seq: optionalNumber(record.seq),
    raw,
  }
}

/** 归一化一组协议警告；空形状与空字符串会被丢弃。 */
export function normalizeProtocolWarnings(
  raws: readonly unknown[] | null | undefined,
): NormalizedProtocolWarning[] {
  if (!raws) return []
  const result: NormalizedProtocolWarning[] = []
  raws.forEach((raw, index) => {
    const normalized = normalizeProtocolWarning(raw, index)
    if (normalized) result.push(normalized)
  })
  return result
}

/**
 * 插件动作运行的协议警告（doc/03 §21）：后端把每次运行的警告收集为
 * `result.warnings` 字符串数组，形如 `Code: message`。这里按运行分组，
 * 只整理形状，不改动后端文案。
 */
export interface PluginRunWarnings {
  runId: string
  actionId: string
  warnings: NormalizedProtocolWarning[]
}

export function pluginRunWarnings(
  runs: readonly { id: string; actionId: string; result: { warnings?: unknown[] } | null }[],
): PluginRunWarnings[] {
  const groups: PluginRunWarnings[] = []
  for (const run of runs) {
    const raws = run.result?.warnings ?? []
    if (!Array.isArray(raws) || raws.length === 0) continue
    const warnings = normalizeProtocolWarnings(raws).map((warning, index) => {
      // 后端格式为 `Code: message`；没有该形状时按纯文本处理。
      const text = warning.message
      const separator = text.indexOf(': ')
      if (separator <= 0) return warning
      return {
        ...warning,
        code: warning.code ?? text.slice(0, separator),
        message: text.slice(separator + 2),
        raw: raws[index],
      }
    })
    if (warnings.length === 0) continue
    groups.push({ runId: run.id, actionId: run.actionId, warnings })
  }
  return groups
}

/**
 * 按运行 / 尝试聚合：同 runId + attemptNo 的相邻警告分为一组；
 * 未归属运行的警告归入“未归属运行”组（置于最后）。
 */
export function groupProtocolWarnings(
  warnings: readonly NormalizedProtocolWarning[],
): ProtocolWarningGroup[] {
  const groups: ProtocolWarningGroup[] = []
  const index = new Map<string, ProtocolWarningGroup>()
  for (const warning of warnings) {
    const key = `${warning.runId ?? ''}|${warning.attemptNo ?? ''}`
    let group = index.get(key)
    if (!group) {
      group = { key, runId: warning.runId, attemptNo: warning.attemptNo, warnings: [] }
      index.set(key, group)
      groups.push(group)
    }
    group.warnings.push(warning)
  }
  // 未归属运行的组排到最后，便于聚焦有定位信息的警告。
  return groups.sort((a, b) => {
    const aUnknown = a.runId === null ? 1 : 0
    const bUnknown = b.runId === null ? 1 : 0
    return aUnknown - bUnknown
  })
}
