/**
 * 任务运行参数表单（doc/01 §6.2.2、doc/04 §4.3）。
 *
 * 只渲染 manifest 声明的受控控件；敏感项使用掩码输入且不提供回显默认值。
 * 校验结果由 `inputModel` 给出，错误信息只描述约束，不回显用户输入。
 */
import { useState, type CSSProperties, type ReactNode } from 'react'

import { t } from '@/i18n'

import type { InputDraft, InputError, InputSpec } from './inputModel'
import { ActionButton } from './ui'

export interface InputFormProps {
  specs: readonly InputSpec[]
  draft: InputDraft
  errors: Record<string, InputError>
  disabled: boolean
  canRefill: boolean
  onChange: (key: string, value: unknown) => void
  onRefill: () => void
  /** 控件 id 前缀；同一页面同时渲染运行表单与计划参数预设时避免重复 id。 */
  idPrefix?: string
  /** 分组无障碍名称；默认“运行参数”。 */
  label?: string
  /** 顶部说明；传 null 隐藏。 */
  lead?: string | null
  /** 计划预设模式：全部 secret 字段只读禁用，隐藏明文切换，且渲染值固定为空。 */
  lockSecrets?: boolean
}

function errorMessage(error: InputError): string {
  switch (error.code) {
    case 'required':
      return t('task.inputs.error.required')
    case 'type':
      return t('task.inputs.error.type')
    case 'length':
      return t('task.inputs.error.length', { min: error.min ?? 0, max: error.max ?? 0 })
    case 'pattern':
      return t('task.inputs.error.pattern')
    case 'number':
      return t('task.inputs.error.number')
    case 'integer':
      return t('task.inputs.error.integer')
    case 'range':
      if (error.min !== undefined && error.max !== undefined) {
        return t('task.inputs.error.range', { min: error.min, max: error.max })
      }
      return error.min !== undefined
        ? t('task.inputs.error.min', { min: error.min })
        : t('task.inputs.error.max', { max: error.max ?? 0 })
    case 'option':
      return t('task.inputs.error.option')
    case 'path':
      return t('task.inputs.error.path')
    case 'extension':
      return t('task.inputs.error.extension', { extensions: error.extensions ?? '' })
  }
}

const MASKED_TEXTAREA: CSSProperties = { WebkitTextSecurity: 'disc' } as CSSProperties

export function InputForm({
  specs,
  draft,
  errors,
  disabled,
  canRefill,
  onChange,
  onRefill,
  idPrefix = 'pm-task-input',
  label = t('task.inputs.title'),
  lead = t('task.inputs.lead'),
  lockSecrets = false,
}: InputFormProps) {
  const [revealed, setRevealed] = useState<Record<string, boolean>>({})

  const control = (spec: InputSpec, id: string, describedBy: string): ReactNode => {
    const locked = lockSecrets && spec.secret
    const fieldDisabled = disabled || locked
    // 锁定为预设的敏感字段永不渲染调用方草稿中的任何值。
    const raw = locked ? '' : draft[spec.key]
    const common = {
      id,
      disabled: fieldDisabled,
      'aria-invalid': errors[spec.key] ? true : undefined,
      'aria-describedby': describedBy,
    } as const
    const hidden = spec.secret && (locked || revealed[spec.key] !== true)

    switch (spec.type) {
      case 'string':
        return (
          <input
            {...common}
            className="pm-input"
            type={hidden ? 'password' : 'text'}
            autoComplete="off"
            spellCheck={false}
            value={typeof raw === 'string' ? raw : ''}
            placeholder={spec.placeholder ?? undefined}
            onChange={(event) => onChange(spec.key, event.target.value)}
          />
        )
      case 'text':
        return (
          <textarea
            {...common}
            className="pm-input"
            autoComplete="off"
            spellCheck={false}
            rows={4}
            style={hidden ? MASKED_TEXTAREA : undefined}
            value={typeof raw === 'string' ? raw : ''}
            placeholder={spec.placeholder ?? undefined}
            onChange={(event) => onChange(spec.key, event.target.value)}
          />
        )
      case 'number':
        return (
          <input
            {...common}
            className="pm-input"
            type="number"
            inputMode="decimal"
            step={spec.step ?? (spec.integer ? 1 : 'any')}
            min={spec.min ?? undefined}
            max={spec.max ?? undefined}
            value={raw === undefined || raw === null ? '' : String(raw)}
            placeholder={spec.placeholder ?? undefined}
            onChange={(event) => onChange(spec.key, event.target.value)}
          />
        )
      case 'boolean':
        return (
          <label className="pm-check">
            <input
              {...common}
              type="checkbox"
              checked={raw === true}
              onChange={(event) => onChange(spec.key, event.target.checked)}
            />
            <span>{spec.label}</span>
          </label>
        )
      case 'select':
        return (
          <select
            {...common}
            className="pm-select"
            value={typeof raw === 'string' ? raw : ''}
            onChange={(event) => onChange(spec.key, event.target.value)}
          >
            <option value="">{t('task.inputs.selectPlaceholder')}</option>
            {spec.options.map((option) => (
              <option key={option.value} value={option.value}>
                {option.label}
              </option>
            ))}
          </select>
        )
      case 'file':
      case 'directory':
        return (
          <input
            {...common}
            className="pm-input"
            type="text"
            autoComplete="off"
            spellCheck={false}
            value={typeof raw === 'string' ? raw : ''}
            placeholder={t('task.inputs.pathPlaceholder')}
            onChange={(event) => onChange(spec.key, event.target.value)}
          />
        )
    }
  }

  return (
    <div className="pm-form" role="group" aria-label={label}>
      {lead !== null ? <p className="pm-page__stateText">{lead}</p> : null}
      {canRefill ? (
        <div className="pm-page__actions">
          <ActionButton onClick={onRefill} disabled={disabled}>
            {t('task.inputs.refill')}
          </ActionButton>
        </div>
      ) : null}
      {specs.map((spec) => {
        const id = `${idPrefix}-${spec.key}`
        const hintId = `${id}-hint`
        const lockedHintId = `${id}-locked`
        const errorId = `${id}-error`
        const locked = lockSecrets && spec.secret
        const error = errors[spec.key]
        const describedBy = [
          spec.description ? hintId : null,
          locked ? lockedHintId : null,
          error ? errorId : null,
        ]
          .filter((value): value is string => value !== null)
          .join(' ')
        return (
          <div
            className="pm-field"
            key={spec.key}
            data-locked={locked ? 'true' : undefined}
          >
            {spec.type === 'boolean' ? null : (
              <label className="pm-field__label" htmlFor={id}>
                {spec.label}
                {spec.required ? (
                  <span className="pm-badge" data-tone="warning">
                    {t('task.inputs.required')}
                  </span>
                ) : null}
                {spec.secret ? (
                  <span className="pm-badge" data-tone="info">
                    {t('task.inputs.secret')}
                  </span>
                ) : null}
                {spec.unit ? (
                  <span className="pm-field__hint">
                    {t('task.inputs.unit', { unit: spec.unit })}
                  </span>
                ) : null}
              </label>
            )}
            {control(spec, id, describedBy)}
            {spec.secret && !locked ? (
              <div className="pm-page__actions">
                <ActionButton
                  onClick={() =>
                    setRevealed((current) => ({ ...current, [spec.key]: current[spec.key] !== true }))
                  }
                  disabled={disabled}
                >
                  {revealed[spec.key] === true
                    ? t('task.inputs.hide')
                    : t('task.inputs.show')}
                </ActionButton>
              </div>
            ) : null}
            {spec.description ? (
              <p className="pm-field__hint" id={hintId}>
                {spec.description}
              </p>
            ) : null}
            {spec.type === 'file' || spec.type === 'directory' ? (
              <p className="pm-field__hint">{t('task.inputs.pathHint')}</p>
            ) : null}
            {spec.secret && !locked ? (
              <p className="pm-field__hint">{t('task.inputs.secretHint')}</p>
            ) : null}
            {locked ? (
              <p className="pm-field__hint" id={lockedHintId}>
                {t('task.schedule.inputs.secretLocked')}
              </p>
            ) : null}
            {error ? (
              <p className="pm-field__error" id={errorId} role="alert">
                {errorMessage(error)}
              </p>
            ) : null}
          </div>
        )
      })}
    </div>
  )
}
