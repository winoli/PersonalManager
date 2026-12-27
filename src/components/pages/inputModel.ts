/**
 * 任务运行参数表单的纯模型（doc/01 §6.2.2、doc/03 §7.3）。
 *
 * - `parseInputSpecs` 把 `TaskDetail.inputSpecs`（登记时已校验的 manifest 声明）
 *   解析成受控表单规格；结构不完整的声明被忽略，后端仍是唯一权威。
 * - `validateDraft` 在前端复刻后端 `resolve_task_inputs` 的空串归一化、必填、
 *   类型、长度、数值范围、枚举项与本机路径校验，只发送已声明的键。
 * - 敏感（`secret: true`）值只存在于当前草稿和提交载荷中：不写 localStorage、
 *   不回显到错误信息，提交成功后由页面调用 `clearSecretValues` 清空。
 */

export type InputType =
  | 'string'
  | 'text'
  | 'number'
  | 'boolean'
  | 'select'
  | 'file'
  | 'directory'

export interface InputOption {
  value: string
  label: string
}

export interface InputSpec {
  key: string
  label: string
  type: InputType
  description: string | null
  required: boolean
  secret: boolean
  hasDefault: boolean
  defaultValue: unknown
  minLength: number | null
  maxLength: number | null
  pattern: string | null
  placeholder: string | null
  integer: boolean
  min: number | null
  max: number | null
  step: number | null
  unit: string | null
  options: readonly InputOption[]
  mustExist: boolean | null
  extensions: readonly string[]
}

export type InputErrorCode =
  | 'required'
  | 'type'
  | 'length'
  | 'pattern'
  | 'number'
  | 'integer'
  | 'range'
  | 'option'
  | 'path'
  | 'extension'

export interface InputError {
  code: InputErrorCode
  min?: number
  max?: number
  extensions?: string
}

export interface DraftValidation {
  valid: boolean
  errors: Record<string, InputError>
  /** 只在全部通过时给出；仅包含已声明且用户提供的键。 */
  payload: Record<string, unknown> | null
}

export type InputDraft = Record<string, unknown>

const INPUT_TYPES: readonly InputType[] = [
  'string',
  'text',
  'number',
  'boolean',
  'select',
  'file',
  'directory',
]

const DEFAULT_MAX_LENGTH: Record<'string' | 'text', number> = {
  string: 4096,
  text: 32768,
}

const LOCAL_DRIVE_PATH = /^[A-Za-z]:[\\/]/
const CONTROL_CHARACTERS = /[\u0000-\u001F\u007F]/
const PLAIN_NUMBER = /^[+-]?(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?$/

function asRecord(value: unknown): Record<string, unknown> | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null
  return value as Record<string, unknown>
}

function asString(value: unknown): string | null {
  return typeof value === 'string' ? value : null
}

function asNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null
}

function asBoolean(value: unknown): boolean {
  return value === true
}

function normalizeExtension(raw: string): string {
  const trimmed = raw.trim().toLowerCase()
  return trimmed.startsWith('.') ? trimmed : `.${trimmed}`
}

export function parseInputSpecs(raw: unknown): InputSpec[] {
  if (!Array.isArray(raw)) return []
  const specs: InputSpec[] = []
  const seen = new Set<string>()
  for (const item of raw) {
    const record = asRecord(item)
    if (!record) continue
    const key = asString(record.key)
    const label = asString(record.label)
    const type = asString(record.type) as InputType
    if (!key || !label || !INPUT_TYPES.includes(type)) continue
    if (seen.has(key)) continue
    seen.add(key)

    const options: InputOption[] = []
    if (Array.isArray(record.options)) {
      for (const option of record.options) {
        const optionRecord = asRecord(option)
        const value = optionRecord ? asString(optionRecord.value) : null
        if (value === null) continue
        options.push({ value, label: asString(optionRecord?.label) ?? value })
      }
    }
    const extensions: string[] = []
    if (Array.isArray(record.extensions)) {
      for (const extension of record.extensions) {
        const text = asString(extension)
        if (text !== null) extensions.push(text)
      }
    }

    specs.push({
      key,
      label,
      type,
      description: asString(record.description),
      required: asBoolean(record.required),
      secret: asBoolean(record.secret),
      hasDefault: record.default !== undefined && record.default !== null,
      defaultValue: record.default,
      minLength: asNumber(record.minLength),
      maxLength: asNumber(record.maxLength),
      pattern: asString(record.pattern),
      placeholder: asString(record.placeholder),
      integer: asBoolean(record.integer),
      min: asNumber(record.min),
      max: asNumber(record.max),
      step: asNumber(record.step),
      unit: asString(record.unit),
      options,
      mustExist: typeof record.mustExist === 'boolean' ? record.mustExist : null,
      extensions,
    })
  }
  return specs
}

/** 初始草稿：敏感项永不使用默认值预填。 */
export function defaultDraft(specs: readonly InputSpec[]): InputDraft {
  const draft: InputDraft = {}
  for (const spec of specs) {
    if (spec.secret) {
      draft[spec.key] = ''
      continue
    }
    if (spec.hasDefault) {
      const value = spec.defaultValue
      draft[spec.key] =
        typeof value === 'string' || typeof value === 'number' || typeof value === 'boolean'
          ? value
          : ''
      continue
    }
    draft[spec.key] = spec.type === 'boolean' ? false : ''
  }
  return draft
}

function isAbsent(spec: InputSpec, raw: unknown): boolean {
  if (raw === undefined || raw === null) return true
  if (typeof raw !== 'string') return false
  if (raw !== '') return false
  return spec.type !== 'boolean'
}

function toNumber(raw: unknown): number | null {
  if (typeof raw === 'number') return Number.isFinite(raw) ? raw : null
  if (typeof raw !== 'string') return null
  const trimmed = raw.trim()
  if (trimmed === '' || !PLAIN_NUMBER.test(trimmed)) return null
  const value = Number(trimmed)
  return Number.isFinite(value) ? value : null
}

function pathExtension(path: string): string | null {
  const separator = Math.max(path.lastIndexOf('\\'), path.lastIndexOf('/'))
  const name = separator >= 0 ? path.slice(separator + 1) : path
  const dot = name.lastIndexOf('.')
  if (dot <= 0 || dot === name.length - 1) return null
  return name.slice(dot).toLowerCase()
}

export function validateDraft(
  specs: readonly InputSpec[],
  draft: InputDraft,
): DraftValidation {
  const errors: Record<string, InputError> = {}
  const payload: Record<string, unknown> = {}

  for (const spec of specs) {
    const raw = draft[spec.key]
    if (isAbsent(spec, raw)) {
      // 后端会回退 manifest default；布尔缺省为 false；敏感项从不使用默认值。
      if (spec.type === 'boolean') continue
      if (spec.secret) {
        if (spec.required) errors[spec.key] = { code: 'required' }
        continue
      }
      if (spec.hasDefault) continue
      if (spec.required) errors[spec.key] = { code: 'required' }
      continue
    }

    switch (spec.type) {
      case 'string':
      case 'text': {
        if (typeof raw !== 'string') {
          errors[spec.key] = { code: 'type' }
          break
        }
        const min = spec.minLength ?? 0
        const max = spec.maxLength ?? DEFAULT_MAX_LENGTH[spec.type]
        const length = Array.from(raw).length
        if (length < min || length > max) {
          errors[spec.key] = { code: 'length', min, max }
          break
        }
        if (spec.pattern !== null) {
          let matched = true
          try {
            matched = new RegExp(spec.pattern).test(raw)
          } catch {
            // 客户端无法编译的模式交给后端裁决。
            matched = true
          }
          if (!matched) {
            errors[spec.key] = { code: 'pattern' }
            break
          }
        }
        payload[spec.key] = raw
        break
      }
      case 'number': {
        const value = toNumber(raw)
        if (value === null) {
          errors[spec.key] = { code: 'number' }
          break
        }
        if (spec.integer && !Number.isInteger(value)) {
          errors[spec.key] = { code: 'integer' }
          break
        }
        if (spec.min !== null && value < spec.min) {
          errors[spec.key] = { code: 'range', min: spec.min, max: spec.max ?? undefined }
          break
        }
        if (spec.max !== null && value > spec.max) {
          errors[spec.key] = { code: 'range', min: spec.min ?? undefined, max: spec.max }
          break
        }
        payload[spec.key] = value
        break
      }
      case 'boolean': {
        if (typeof raw !== 'boolean') {
          errors[spec.key] = { code: 'type' }
          break
        }
        payload[spec.key] = raw
        break
      }
      case 'select': {
        if (typeof raw !== 'string' || !spec.options.some((option) => option.value === raw)) {
          errors[spec.key] = { code: 'option' }
          break
        }
        payload[spec.key] = raw
        break
      }
      case 'file':
      case 'directory': {
        if (typeof raw !== 'string') {
          errors[spec.key] = { code: 'type' }
          break
        }
        if (!LOCAL_DRIVE_PATH.test(raw) || CONTROL_CHARACTERS.test(raw)) {
          errors[spec.key] = { code: 'path' }
          break
        }
        if (spec.type === 'file' && spec.extensions.length > 0) {
          const allowed = spec.extensions.map(normalizeExtension)
          const actual = pathExtension(raw)
          if (actual === null || !allowed.includes(actual)) {
            errors[spec.key] = { code: 'extension', extensions: allowed.join('、') }
            break
          }
        }
        payload[spec.key] = raw
        break
      }
    }
  }

  const valid = Object.keys(errors).length === 0
  return { valid, errors, payload: valid ? payload : null }
}

/**
 * 计划参数预设（doc/01 §6.2.2、doc/04 §4.3）：
 * - `scheduledInputsDraft` 用默认值初始化草稿并回填后端已存预设，敏感键永不进入草稿；
 * - `validateScheduledInputs` 复用 `validateDraft` 校验非敏感字段，并把
 *   “必填未满足 / 必填敏感项”单独列为阻止启用计划的原因（与后端 `enable_blockers` 一致）；
 * - `payload` 只在没有字段错误与启用阻断时给出，并再次剔除全部 `secret` 键。
 */
export interface ScheduledInputBlocker {
  code: 'required_secret' | 'required_missing'
  key: string
  label: string
}

export interface ScheduledInputsValidation {
  /** 非敏感字段的格式、范围、选项与路径等错误；必填缺失由 `blockers` 表达。 */
  errors: Record<string, InputError>
  /** 阻止启用定时计划的原因（按 manifest 声明顺序）。 */
  blockers: ScheduledInputBlocker[]
  /** 可提交到 `scheduledInputs` 的非敏感值；存在字段错误或启用阻断时为 null。 */
  payload: Record<string, unknown> | null
}

function providedPresetValue(raw: unknown): boolean {
  if (raw === undefined || raw === null) return false
  if (typeof raw === 'string') return raw !== ''
  return true
}

function withoutSecretKeys(
  specs: readonly InputSpec[],
  values: Record<string, unknown>,
): Record<string, unknown> {
  const secretKeys = new Set(specs.filter((spec) => spec.secret).map((spec) => spec.key))
  const payload: Record<string, unknown> = {}
  for (const [key, value] of Object.entries(values)) {
    if (!secretKeys.has(key)) payload[key] = value
  }
  return payload
}

export function scheduledInputsDraft(specs: readonly InputSpec[], preset: unknown): InputDraft {
  const base = defaultDraft(specs)
  const record = asRecord(preset)
  if (!record) return base
  const editable = specs.filter((spec) => !spec.secret)
  return refillDraft(editable, record, base) ?? base
}

export function validateScheduledInputs(
  specs: readonly InputSpec[],
  draft: InputDraft,
): ScheduledInputsValidation {
  const editable = specs.filter((spec) => !spec.secret)
  const validation = validateDraft(editable, draft)
  const errors: Record<string, InputError> = {}
  for (const [key, error] of Object.entries(validation.errors)) {
    // 必填缺失不影响停用保存，只作为启用阻断原因。
    if (error.code === 'required') continue
    errors[key] = error
  }

  const blockers: ScheduledInputBlocker[] = []
  for (const spec of specs) {
    if (!spec.required) continue
    if (spec.secret) {
      blockers.push({ code: 'required_secret', key: spec.key, label: spec.label })
      continue
    }
    if (spec.type === 'boolean' || spec.hasDefault) continue
    if (providedPresetValue(draft[spec.key])) continue
    blockers.push({ code: 'required_missing', key: spec.key, label: spec.label })
  }

  const ready = Object.keys(errors).length === 0 && blockers.length === 0
  const payload = ready ? withoutSecretKeys(specs, validation.payload ?? {}) : null
  return { errors, blockers, payload }
}

/** 提交成功后清空敏感值，避免留在表单或后续渲染中。 */
export function clearSecretValues(
  specs: readonly InputSpec[],
  draft: InputDraft,
): InputDraft {
  const next: InputDraft = { ...draft }
  for (const spec of specs) {
    if (spec.secret) next[spec.key] = ''
  }
  return next
}

/**
 * 用上次手动运行的非敏感值回填草稿；敏感项与类型不兼容的键保持不变。
 * 返回 null 表示没有可回填的值。
 */
export function refillDraft(
  specs: readonly InputSpec[],
  lastManualInputs: unknown,
  current: InputDraft,
): InputDraft | null {
  const record = asRecord(lastManualInputs)
  if (!record) return null
  const next: InputDraft = { ...current }
  let changed = false
  for (const spec of specs) {
    if (spec.secret) continue
    const value = record[spec.key]
    if (value === undefined || value === null) continue
    const compatible =
      (spec.type === 'number' && typeof value === 'number') ||
      (spec.type === 'boolean' && typeof value === 'boolean') ||
      (spec.type !== 'number' && spec.type !== 'boolean' && typeof value === 'string')
    if (!compatible) continue
    next[spec.key] = value
    changed = true
  }
  return changed ? next : null
}
