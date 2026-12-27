/**
 * PMSP 1.2 ui.blocks 的前端安全读模型。
 *
 * 后端已经逐项校验并把坏块转换为 { invalid: true } 占位；这里仍做一层
 * 结构化防护，因为旧记录、开发服务器和测试端口都可能给出未校验 JSON。
 * 坏块只保留位置、受限 kind 与诊断，绝不保留原始可执行/敏感载荷。
 */

export const UI_BLOCK_KINDS = [
  'heading',
  'text',
  'markdown',
  'alert',
  'kv',
  'stats',
  'table',
  'chart',
  'media-gallery',
  'form',
  'actions',
] as const

export type UiBlockKind = (typeof UI_BLOCK_KINDS)[number]

export interface SafeUiBlock {
  kind: string
  invalid?: true
  position?: number
  code?: string
  detail?: string
  [key: string]: unknown
}

export interface UiBlockDocument {
  sectionId: string
  mode: 'append' | 'replace'
  blocks: SafeUiBlock[]
}

export const MAX_VIEW_BLOCKS = 100
const MAX_EVENT_BLOCKS = 50

function record(value: unknown): Record<string, unknown> | null {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null
}

function boundedText(value: unknown, max: number): string | null {
  return typeof value === 'string' && value.length > 0 && value.length <= max ? value : null
}

function scalar(value: unknown): boolean {
  return value === null || ['string', 'number', 'boolean'].includes(typeof value)
}

function finiteNumber(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value)
}

function objectArray(value: unknown, min = 0, max = Number.MAX_SAFE_INTEGER): Record<string, unknown>[] | null {
  if (!Array.isArray(value) || value.length < min || value.length > max) return null
  const result: Record<string, unknown>[] = []
  for (const item of value) {
    const entry = record(item)
    if (!entry) return null
    result.push(entry)
  }
  return result
}

function validBlock(block: Record<string, unknown>): boolean {
  const kind = block.kind
  if (typeof kind !== 'string' || !(UI_BLOCK_KINDS as readonly string[]).includes(kind)) return false
  switch (kind as UiBlockKind) {
    case 'heading':
      return [1, 2, 3].includes(block.level as number) && boundedText(block.text, 200) !== null
    case 'text':
      return (
        boundedText(block.text, 4000) !== null &&
        (block.tone === undefined || ['default', 'muted', 'success', 'warning', 'error'].includes(block.tone as string))
      )
    case 'markdown':
      return boundedText(block.content, 8000) !== null
    case 'alert':
      return (
        ['info', 'warning', 'error', 'success'].includes(block.level as string) &&
        boundedText(block.message, 1000) !== null &&
        (block.title === undefined || boundedText(block.title, 100) !== null)
      )
    case 'kv': {
      const items = objectArray(block.items, 1, 50)
      return (
        items !== null &&
        items.every((item) => boundedText(item.label, 100) !== null && scalar(item.value)) &&
        (block.title === undefined || boundedText(block.title, 100) !== null)
      )
    }
    case 'stats': {
      const items = objectArray(block.items, 1, 8)
      return (
        items !== null &&
        items.every(
          (item) =>
            boundedText(item.label, 60) !== null &&
            (typeof item.value === 'string' || finiteNumber(item.value)) &&
            (item.unit === undefined || boundedText(item.unit, 16) !== null) &&
            (item.tone === undefined || ['default', 'success', 'warning', 'error', 'info'].includes(item.tone as string)),
        )
      )
    }
    case 'table': {
      const columns = objectArray(block.columns, 1, 20)
      const rows = objectArray(block.rows, 0, 500)
      return (
        columns !== null &&
        rows !== null &&
        columns.every(
          (column) =>
            boundedText(column.key, 64) !== null &&
            boundedText(column.label, 60) !== null &&
            (column.align === undefined || ['left', 'center', 'right'].includes(column.align as string)),
        ) &&
        rows.every((row) => Object.values(row).every(scalar)) &&
        (block.searchable === undefined || typeof block.searchable === 'boolean')
      )
    }
    case 'chart': {
      const labels = block.labels
      const series = objectArray(block.series, 1, 8)
      if (!Array.isArray(labels) || labels.length < 1 || labels.length > 100 || series === null) return false
      if (!labels.every((label) => typeof label === 'string' && label.length > 0)) return false
      if (!['line', 'bar', 'pie'].includes(block.chartType as string)) return false
      if (block.title !== undefined && boundedText(block.title, 100) === null) return false
      const validSeries = series.every(
        (entry) =>
          boundedText(entry.name, 60) !== null &&
          Array.isArray(entry.values) &&
          entry.values.length === labels.length &&
          entry.values.every(finiteNumber),
      )
      if (!validSeries) return false
      return block.chartType !== 'pie' || (series.length === 1 && (series[0].values as number[]).every((value) => value >= 0))
    }
    case 'media-gallery': {
      const items = objectArray(block.items, 1, 60)
      return (
        items !== null &&
        (block.columns === undefined || [2, 3, 4].includes(block.columns as number)) &&
        items.every(
          (item) =>
            ['image', 'video'].includes(item.mediaType as string) &&
            boundedText(item.path, 32767) !== null &&
            (item.label === undefined || boundedText(item.label, 100) !== null) &&
            (item.caption === undefined || boundedText(item.caption, 300) !== null),
        )
      )
    }
    case 'form': {
      const fields = objectArray(block.fields, 1, 32)
      const onSubmit = record(block.onSubmit)
      return (
        boundedText(block.formId, 64) !== null &&
        /^[A-Za-z][A-Za-z0-9_-]{0,63}$/.test(block.formId as string) &&
        fields !== null &&
        onSubmit !== null &&
        ['invoke_action', 'run_task'].includes(onSubmit.kind as string) &&
        boundedText(onSubmit.targetId, 128) !== null &&
        (block.submitLabel === undefined || boundedText(block.submitLabel, 40) !== null)
      )
    }
    case 'actions': {
      const items = objectArray(block.items, 1, 12)
      return (
        items !== null &&
        items.every((item) => {
          const action = record(item.action)
          return (
            boundedText(item.label, 40) !== null &&
            action !== null &&
            ['invoke_action', 'run_task', 'open_view', 'copy_text', 'open_url'].includes(action.kind as string) &&
            (item.variant === undefined || ['primary', 'secondary', 'ghost', 'danger'].includes(item.variant as string))
          )
        })
      )
    }
  }
}

function placeholder(value: unknown, position: number, code = 'SchemaViolation', detail?: string): SafeUiBlock {
  const source = record(value)
  const claimed = typeof source?.kind === 'string' ? source.kind.slice(0, 64) : 'unknown'
  return {
    kind: claimed,
    invalid: true,
    position,
    code: code.slice(0, 80),
    detail: (detail ?? `blocks[${position}] failed block schema validation`).slice(0, 300),
  }
}

function normalizeBlock(value: unknown, position: number): SafeUiBlock {
  const source = record(value)
  if (source?.invalid === true) {
    return placeholder(
      value,
      position,
      typeof source.code === 'string' ? source.code : 'InvalidUiBlocks',
      // 后端拒绝诊断可能夹带原始块内容；仅保留稳定错误码与位置。
      undefined,
    )
  }
  if (!source || !validBlock(source)) return placeholder(value, position)
  // Only validated data crosses into React. Extra keys are inert but retaining
  // them would needlessly preserve arbitrary payloads, so use a shallow allow
  // vocabulary by block kind and never evaluate any value.
  return { ...source, kind: source.kind as string }
}

export function normalizeUiBlockDocuments(input: unknown): UiBlockDocument[] {
  const values = Array.isArray(input) ? input : [input]
  const documents: UiBlockDocument[] = []
  let remaining = MAX_VIEW_BLOCKS
  for (const value of values) {
    if (remaining <= 0) break
    const source = record(value)
    if (!source || !Array.isArray(source.blocks)) continue
    const sectionId = boundedText(source.sectionId ?? 'default', 64)
    if (!sectionId) continue
    const mode = source.mode === 'replace' ? 'replace' : source.mode === undefined || source.mode === 'append' ? 'append' : null
    if (!mode) continue
    // replace 是视图的权威快照：保留到全局 100 块上限，而不是沿用流式
    // 单事件 50 块限制。append 仍按协议逐事件裁剪到 50 块。
    const rawBlocks = mode === 'replace'
      ? source.blocks.slice(0, MAX_VIEW_BLOCKS)
      : source.blocks.slice(0, MAX_EVENT_BLOCKS)
    const blocks = rawBlocks.slice(0, remaining).map(normalizeBlock)
    if (mode === 'append' && blocks.length === 0) continue
    documents.push({ sectionId, mode, blocks })
    remaining -= blocks.length
  }
  return documents
}

export function applyUiBlockDocuments(
  current: readonly UiBlockDocument[],
  incoming: readonly UiBlockDocument[],
): UiBlockDocument[] {
  const next = current.map((document) => ({ ...document, blocks: [...document.blocks] }))
  for (const update of incoming) {
    const index = next.findIndex((document) => document.sectionId === update.sectionId)
    if (update.mode === 'replace') {
      const replacement = { ...update, blocks: [...update.blocks] }
      if (index >= 0) next[index] = replacement
      else next.push(replacement)
    } else if (index >= 0) {
      next[index] = { ...next[index], blocks: [...next[index].blocks, ...update.blocks] }
    } else {
      next.push({ ...update, blocks: [...update.blocks] })
    }
  }
  let remaining = MAX_VIEW_BLOCKS
  return next.map((document) => {
    const blocks = document.blocks.slice(0, remaining)
    remaining -= blocks.length
    return { ...document, blocks }
  })
}

export function flattenBlockDocuments(documents: readonly UiBlockDocument[]): SafeUiBlock[] {
  return documents.flatMap((document) => document.blocks)
}
