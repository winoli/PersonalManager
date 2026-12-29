/**
 * 任务策略编辑器（doc/04 §4.3「设置」、§4.6；doc/01 §6.2）。
 *
 * - 编辑重叠策略（允许并行时显示最大并行实例上限 1–16）、可选超时、最大重试次数、
 *   固定重试间隔与停止宽限期；
 * - 本地校验与后端 `TaskPolicy::validate` 边界一致；提交失败回显后端错误并保留输入；
 * - 保存经真实 `updateTaskPolicy`，采用后端回执，并在任务详情重新读取后以详情中的
 *   权威策略覆盖表单（若用户已继续编辑则不覆盖）；重复点击只提交一次；
 * - 保存不会运行、停止或重新运行任务。
 */
import { useEffect, useRef, useState, type FormEvent } from 'react'

import type { OverlapPolicy, TaskPolicyDto } from '@/api/client'
import { t } from '@/i18n'

import { describeFailure } from '@/shared/ui/errors'
import {
  buildTaskPolicy,
  sameTaskPolicyForm,
  taskPolicyToForm,
  type TaskPolicyField,
  type TaskPolicyFieldErrors,
  type TaskPolicyFormState,
} from '@/shared/ui/policyModel'
import type { PagesPort } from '@/shared/ui/port'
import { ActionButton, InlineNotice } from '@/shared/ui/ui'

interface Notice {
  tone: 'success' | 'error'
  message: string
}

export interface TaskPolicyEditorProps {
  port: PagesPort
  registrationId: string
  /** 来自任务详情的权威策略。 */
  policy: TaskPolicyDto
  /** 保存成功后调用：让任务详情重新读取。 */
  onChanged: () => void
}

export function TaskPolicyEditor({
  port,
  registrationId,
  policy,
  onChanged,
}: TaskPolicyEditorProps) {
  const [form, setForm] = useState<TaskPolicyFormState>(() => taskPolicyToForm(policy))
  const [errors, setErrors] = useState<TaskPolicyFieldErrors>({})
  const [saving, setSaving] = useState(false)
  const [notice, setNotice] = useState<Notice | null>(null)

  const savingRef = useRef(false)
  const adoptNextRef = useRef(false)
  const lastSavedRef = useRef<TaskPolicyFormState | null>(null)

  // 保存后任务详情重新读取完成：以详情中的权威策略覆盖表单（未继续编辑时）。
  useEffect(() => {
    if (!adoptNextRef.current) return
    adoptNextRef.current = false
    const nextForm = taskPolicyToForm(policy)
    setForm((current) => {
      const saved = lastSavedRef.current
      return saved && sameTaskPolicyForm(current, saved) ? nextForm : current
    })
  }, [policy])

  const updateForm = (patch: Partial<TaskPolicyFormState>) => {
    setForm((previous) => ({ ...previous, ...patch }))
    setErrors({})
    setNotice(null)
  }

  const handleSave = async () => {
    if (savingRef.current) return
    const result = buildTaskPolicy(form)
    if (!result.ok) {
      setErrors(result.errors)
      setNotice(null)
      return
    }
    setErrors({})
    setNotice(null)
    savingRef.current = true
    setSaving(true)
    try {
      const snapshot = await port.updateTaskPolicy(registrationId, result.policy)
      const savedForm = taskPolicyToForm(snapshot.policy)
      lastSavedRef.current = savedForm
      adoptNextRef.current = true
      setForm(savedForm)
      setNotice({ tone: 'success', message: t('task.policy.saved') })
      onChanged()
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('task.policy.saveError', { message: describeFailure(cause).message }),
      })
    } finally {
      savingRef.current = false
      setSaving(false)
    }
  }

  const fieldError = (field: TaskPolicyField) =>
    errors[field] ? (
      <p className="pm-field__error" role="alert">
        {errors[field]}
      </p>
    ) : null

  return (
    <form
      className="pm-form"
      onSubmit={(event: FormEvent) => {
        event.preventDefault()
        void handleSave()
      }}
      noValidate
    >
      <p className="pm-page__stateText">{t('task.policy.lead')}</p>

      {notice ? (
        <InlineNotice tone={notice.tone}>{notice.message}</InlineNotice>
      ) : null}

      <div className="pm-field">
        <label className="pm-field__label" htmlFor="pm-task-policy-overlap">
          {t('task.policy.overlapLabel')}
        </label>
        <select
          id="pm-task-policy-overlap"
          className="pm-select"
          value={form.overlapPolicy}
          onChange={(event) =>
            updateForm({ overlapPolicy: event.target.value as OverlapPolicy })
          }
          aria-describedby="pm-task-policy-overlap-hint"
        >
          <option value="skip">{t('task.policy.overlapSkip')}</option>
          <option value="queue_one">{t('task.policy.overlapQueueOne')}</option>
          <option value="parallel">{t('task.policy.overlapParallel')}</option>
        </select>
        <p id="pm-task-policy-overlap-hint" className="pm-field__hint">
          {t('task.policy.overlapHint')}
        </p>
      </div>

      {form.overlapPolicy === 'parallel' ? (
        <div className="pm-field">
          <label className="pm-field__label" htmlFor="pm-task-policy-max-parallel">
            {t('task.policy.maxParallelLabel')}
          </label>
          <input
            id="pm-task-policy-max-parallel"
            className="pm-input"
            type="number"
            min={1}
            max={16}
            step={1}
            value={form.maxParallelExecutions}
            onChange={(event) =>
              updateForm({ maxParallelExecutions: event.target.value })
            }
            aria-describedby="pm-task-policy-max-parallel-hint"
            aria-invalid={errors.maxParallel ? true : undefined}
          />
          <p id="pm-task-policy-max-parallel-hint" className="pm-field__hint">
            {t('task.policy.maxParallelHint')}
          </p>
          {fieldError('maxParallel')}
        </div>
      ) : null}

      <div className="pm-field">
        <label className="pm-field__label" htmlFor="pm-task-policy-timeout">
          {t('task.policy.timeoutLabel')}
        </label>
        <input
          id="pm-task-policy-timeout"
          className="pm-input"
          type="number"
          min={1}
          max={604800}
          step={1}
          value={form.timeoutSeconds}
          onChange={(event) => updateForm({ timeoutSeconds: event.target.value })}
          placeholder={t('task.policy.timeoutPlaceholder')}
          aria-describedby="pm-task-policy-timeout-hint"
          aria-invalid={errors.timeoutSeconds ? true : undefined}
        />
        <p id="pm-task-policy-timeout-hint" className="pm-field__hint">
          {t('task.policy.timeoutHint')}
        </p>
        {fieldError('timeoutSeconds')}
      </div>

      <div className="pm-field">
        <label className="pm-field__label" htmlFor="pm-task-policy-max-retries">
          {t('task.policy.maxRetriesLabel')}
        </label>
        <input
          id="pm-task-policy-max-retries"
          className="pm-input"
          type="number"
          min={0}
          max={10}
          step={1}
          value={form.maxRetries}
          onChange={(event) => updateForm({ maxRetries: event.target.value })}
          aria-describedby="pm-task-policy-max-retries-hint"
          aria-invalid={errors.maxRetries ? true : undefined}
        />
        <p id="pm-task-policy-max-retries-hint" className="pm-field__hint">
          {t('task.policy.maxRetriesHint')}
        </p>
        {fieldError('maxRetries')}
      </div>

      <div className="pm-field">
        <label className="pm-field__label" htmlFor="pm-task-policy-retry-interval">
          {t('task.policy.retryIntervalLabel')}
        </label>
        <input
          id="pm-task-policy-retry-interval"
          className="pm-input"
          type="number"
          min={1}
          max={86400}
          step={1}
          value={form.retryIntervalSeconds}
          onChange={(event) => updateForm({ retryIntervalSeconds: event.target.value })}
          aria-describedby="pm-task-policy-retry-interval-hint"
          aria-invalid={errors.retryIntervalSeconds ? true : undefined}
        />
        <p id="pm-task-policy-retry-interval-hint" className="pm-field__hint">
          {t('task.policy.retryIntervalHint')}
        </p>
        {fieldError('retryIntervalSeconds')}
      </div>

      <div className="pm-field">
        <label className="pm-field__label" htmlFor="pm-task-policy-stop-grace">
          {t('task.policy.stopGraceLabel')}
        </label>
        <input
          id="pm-task-policy-stop-grace"
          className="pm-input"
          type="number"
          min={1}
          max={300}
          step={1}
          value={form.stopGraceSeconds}
          onChange={(event) => updateForm({ stopGraceSeconds: event.target.value })}
          aria-describedby="pm-task-policy-stop-grace-hint"
          aria-invalid={errors.stopGraceSeconds ? true : undefined}
        />
        <p id="pm-task-policy-stop-grace-hint" className="pm-field__hint">
          {t('task.policy.stopGraceHint')}
        </p>
        {fieldError('stopGraceSeconds')}
      </div>

      <div className="pm-page__actions">
        <ActionButton
          variant="primary"
          onClick={() => void handleSave()}
          pending={saving}
          pendingLabel={t('task.policy.saving')}
        >
          {t('task.policy.save')}
        </ActionButton>
      </div>
    </form>
  )
}
