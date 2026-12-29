/**
 * 4.3 页面共享的展示组件：状态徽标、状态面板、提示条、键值列表、复制按钮、
 * 带禁用原因的按钮与进度条。所有文案均来自 `t()`，颜色只使用主题令牌类。
 */
import { useEffect, useId, useState, type ReactNode } from 'react'
import { Check, Copy } from 'lucide-react'

import { errorMessage } from '@/components/shell/format'
import { t } from '@/i18n'

import type { BadgeTone } from './labels'

export function StatusBadge({ label, tone }: { label: string; tone: BadgeTone }) {
  return (
    <span className="pm-badge" data-tone={tone}>
      {label}
    </span>
  )
}

export interface ActionButtonProps {
  onClick: () => void
  children: ReactNode
  variant?: 'primary' | 'secondary' | 'danger'
  size?: 'sm' | 'md'
  /** 根据 allowedActions 或本地前置条件禁用；按钮保持可见。 */
  disabled?: boolean
  /** 禁用原因：作为悬停提示与辅助说明展示。 */
  reason?: string
  /** 命令进行中：只锁定相关操作。 */
  pending?: boolean
  pendingLabel?: string
  icon?: ReactNode
}

export function ActionButton({
  onClick,
  children,
  variant = 'secondary',
  size = 'md',
  disabled = false,
  reason = '',
  pending = false,
  pendingLabel,
  icon,
}: ActionButtonProps) {
  const hintId = useId()
  const isDisabled = disabled || pending
  const className = [
    'pm-button',
    `pm-button--${variant}`,
    size === 'sm' ? 'pm-button--sm' : '',
  ]
    .filter(Boolean)
    .join(' ')
  return (
    <span className="pm-action">
      <button
        type="button"
        className={className}
        onClick={onClick}
        disabled={isDisabled}
        title={disabled && reason ? reason : undefined}
        aria-describedby={disabled && reason ? hintId : undefined}
      >
        {!pending && icon ? icon : null}
        <span>{pending ? (pendingLabel ?? children) : children}</span>
      </button>
      {disabled && reason ? (
        <span id={hintId} className="pm-sr-only">
          {reason}
        </span>
      ) : null}
    </span>
  )
}

export interface CopyButtonProps {
  value: string
  /** 按钮的无障碍名称与悬停提示，例如“复制请求 ID”。 */
  label: string
  /**
   * 可见文字；缺省只显示「复制」图标文字。含义不明的按钮（如多个端点）
   * 应传入与 label 一致的可见标签，让屏幕阅读器与视觉用户看到同样的信息。
   */
  visibleLabel?: string
  size?: 'sm' | 'md'
}

export function CopyButton({ value, label, visibleLabel, size = 'sm' }: CopyButtonProps) {
  const [state, setState] = useState<'idle' | 'copied' | 'failed'>('idle')
  const [failure, setFailure] = useState('')

  useEffect(() => {
    setState('idle')
    setFailure('')
  }, [value])

  const handleCopy = async () => {
    try {
      const clipboard = typeof navigator === 'undefined' ? undefined : navigator.clipboard
      if (!clipboard || typeof clipboard.writeText !== 'function') {
        setFailure(t('common.copyUnsupported'))
        setState('failed')
        return
      }
      await clipboard.writeText(value)
      setFailure('')
      setState('copied')
    } catch (cause) {
      setFailure(t('common.copyFailed', { message: errorMessage(cause) }))
      setState('failed')
    }
  }

  const className = `pm-button pm-button--secondary${size === 'sm' ? ' pm-button--sm' : ''}`
  return (
    <span className="pm-copy">
      <button
        type="button"
        className={className}
        onClick={() => void handleCopy()}
        aria-label={label}
        title={label}
      >
        {state === 'copied' ? (
          <Check size={14} strokeWidth={1.75} aria-hidden="true" />
        ) : (
          <Copy size={14} strokeWidth={1.75} aria-hidden="true" />
        )}
        <span>{state === 'copied' ? t('common.copied') : (visibleLabel ?? t('common.copy'))}</span>
      </button>
      <span className="pm-copy__status" role="status" aria-live="polite">
        {state === 'failed' ? failure : ''}
      </span>
    </span>
  )
}

export function InlineNotice({
  tone = 'info',
  role,
  children,
}: {
  tone?: 'info' | 'warning' | 'error' | 'success'
  role?: 'alert' | 'status'
  children: ReactNode
}) {
  return (
    <div
      className="pm-notice"
      data-tone={tone}
      role={role ?? (tone === 'error' ? 'alert' : 'status')}
    >
      {children}
    </div>
  )
}

/** 已保留旧数据时的刷新失败提示。 */
export function RefreshNotice({ message }: { message: string | null }) {
  if (!message) return null
  return (
    <InlineNotice tone="warning">
      {t('common.refreshFailedRetained', { message })}
    </InlineNotice>
  )
}

export function PageErrorState({
  title,
  body,
  onRetry,
}: {
  title: string
  body: string
  onRetry?: () => void
}) {
  return (
    <div className="pm-page__state" data-state="error">
      <h2 className="pm-page__title">{title}</h2>
      <p className="pm-page__text">{body}</p>
      {onRetry ? (
        <div className="pm-page__actions">
          <button type="button" className="pm-button pm-button--primary" onClick={onRetry}>
            {t('common.retry')}
          </button>
        </div>
      ) : null}
    </div>
  )
}

export function LoadingState({ label }: { label: string }) {
  return <p className="pm-page__stateText" role="status">{label}</p>
}

export function Section({
  title,
  actions,
  children,
}: {
  title: string
  actions?: ReactNode
  children: ReactNode
}) {
  return (
    <section className="pm-section" aria-label={title}>
      <div className="pm-section__head">
        <h2 className="pm-page__sectionTitle">{title}</h2>
        {actions ? <div className="pm-section__actions">{actions}</div> : null}
      </div>
      {children}
    </section>
  )
}

export interface KeyValueItem {
  label: string
  value: ReactNode
}

export function KeyValueList({ items }: { items: KeyValueItem[] }) {
  if (items.length === 0) return null
  return (
    <dl className="pm-kv">
      {items.map((item, index) => (
        <div className="pm-kv__row" key={`${item.label}-${index}`}>
          <dt className="pm-kv__term">{item.label}</dt>
          <dd className="pm-kv__detail">{item.value}</dd>
        </div>
      ))}
    </dl>
  )
}

/** 等宽展示的 ID / 路径 / 指纹；长内容可换行。 */
export function Mono({ children }: { children: ReactNode }) {
  return <span className="pm-code">{children}</span>
}

export function ProgressMeter({
  current,
  total,
  label,
}: {
  current: number
  total: number | null
  label: string
}) {
  const percent =
    total !== null && total > 0
      ? Math.min(100, Math.max(0, Math.round((current / total) * 100)))
      : null
  const text =
    total !== null
      ? t('task.progressValue', { current, total })
      : String(current)
  return (
    <div
      className="pm-progress"
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={total ?? undefined}
      aria-valuenow={current}
      aria-valuetext={text}
    >
      <div className="pm-progress__track">
        <div
          className="pm-progress__fill"
          data-indeterminate={percent === null ? 'true' : 'false'}
          style={percent === null ? undefined : { width: `${percent}%` }}
        />
      </div>
      <span className="pm-progress__text pm-tabular">{text}</span>
    </div>
  )
}
