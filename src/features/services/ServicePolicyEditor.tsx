/**
 * 服务策略编辑器（doc/04 §4.4「设置」、§4.6；doc/01 §6.3）。
 *
 * - 编辑“打开客户端后自动启动”、就绪超时、独立的“启用自动重启”开关、最大重启次数、
 *   重启退避序列、稳定重置窗口与停止宽限期；
 * - 明确说明生效时机：保存不会立即启动、停止或重启服务，策略在下次打开客户端或
 *   下次启动/重启服务时生效；
 * - 本地校验与后端 `ServicePolicy::validate` 边界一致；提交失败回显后端错误并保留输入；
 * - 保存经真实 `updateServicePolicy`，采用后端回执并在服务详情重新读取后以权威策略
 *   覆盖表单（若用户已继续编辑则不覆盖）；重复点击只提交一次。
 */
import { useEffect, useRef, useState, type FormEvent } from 'react'

import type { ServicePolicyDto } from '@/api/client'
import { t } from '@/i18n'

import { describeFailure } from '@/shared/ui/errors'
import {
  buildServicePolicy,
  sameServicePolicyForm,
  servicePolicyToForm,
  type ServicePolicyField,
  type ServicePolicyFieldErrors,
  type ServicePolicyFormState,
} from '@/shared/ui/policyModel'
import type { PagesPort } from '@/shared/ui/port'
import { ActionButton, InlineNotice } from '@/shared/ui/ui'

interface Notice {
  tone: 'success' | 'error'
  message: string
}

export interface ServicePolicyEditorProps {
  port: PagesPort
  registrationId: string
  /** 来自服务详情的权威策略。 */
  policy: ServicePolicyDto
  /** 保存成功后调用：让服务详情重新读取。 */
  onChanged: () => void
}

export function ServicePolicyEditor({
  port,
  registrationId,
  policy,
  onChanged,
}: ServicePolicyEditorProps) {
  const [form, setForm] = useState<ServicePolicyFormState>(() => servicePolicyToForm(policy))
  const [errors, setErrors] = useState<ServicePolicyFieldErrors>({})
  const [saving, setSaving] = useState(false)
  const [notice, setNotice] = useState<Notice | null>(null)

  const savingRef = useRef(false)
  const adoptNextRef = useRef(false)
  const lastSavedRef = useRef<ServicePolicyFormState | null>(null)

  // 保存后服务详情重新读取完成：以详情中的权威策略覆盖表单（未继续编辑时）。
  useEffect(() => {
    if (!adoptNextRef.current) return
    adoptNextRef.current = false
    const nextForm = servicePolicyToForm(policy)
    setForm((current) => {
      const saved = lastSavedRef.current
      return saved && sameServicePolicyForm(current, saved) ? nextForm : current
    })
  }, [policy])

  const updateForm = (patch: Partial<ServicePolicyFormState>) => {
    setForm((previous) => ({ ...previous, ...patch }))
    setErrors({})
    setNotice(null)
  }

  const handleSave = async () => {
    if (savingRef.current) return
    const result = buildServicePolicy(form)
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
      const snapshot = await port.updateServicePolicy(registrationId, result.policy)
      const savedForm = servicePolicyToForm(snapshot.policy)
      lastSavedRef.current = savedForm
      adoptNextRef.current = true
      setForm(savedForm)
      setNotice({ tone: 'success', message: t('service.policy.saved') })
      onChanged()
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('service.policy.saveError', { message: describeFailure(cause).message }),
      })
    } finally {
      savingRef.current = false
      setSaving(false)
    }
  }

  const fieldError = (field: ServicePolicyField) =>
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
      <p className="pm-page__stateText">{t('service.policy.lead')}</p>

      {notice ? (
        <InlineNotice tone={notice.tone}>{notice.message}</InlineNotice>
      ) : null}

      <div className="pm-stack pm-stack--tight">
        <label className="pm-check">
          <input
            type="checkbox"
            className="pm-radio"
            checked={form.autoStart}
            onChange={(event) => updateForm({ autoStart: event.target.checked })}
          />
          <span>{t('service.policy.autoStartLabel')}</span>
        </label>
        <p className="pm-field__hint">{t('service.policy.autoStartHint')}</p>
      </div>

      <div className="pm-field">
        <label className="pm-field__label" htmlFor="pm-service-policy-ready-timeout">
          {t('service.policy.readyTimeoutLabel')}
        </label>
        <input
          id="pm-service-policy-ready-timeout"
          className="pm-input"
          type="number"
          min={1}
          max={3600}
          step={1}
          value={form.readyTimeoutSeconds}
          onChange={(event) => updateForm({ readyTimeoutSeconds: event.target.value })}
          aria-describedby="pm-service-policy-ready-timeout-hint"
          aria-invalid={errors.readyTimeoutSeconds ? true : undefined}
        />
        <p id="pm-service-policy-ready-timeout-hint" className="pm-field__hint">
          {t('service.policy.readyTimeoutHint')}
        </p>
        {fieldError('readyTimeoutSeconds')}
      </div>

      <div className="pm-stack pm-stack--tight">
        <label className="pm-check">
          <input
            type="checkbox"
            className="pm-radio"
            checked={form.autoRestartEnabled}
            onChange={(event) => updateForm({ autoRestartEnabled: event.target.checked })}
          />
          <span>{t('service.policy.autoRestartLabel')}</span>
        </label>
        <p className="pm-field__hint">{t('service.policy.autoRestartHint')}</p>
        {!form.autoRestartEnabled ? (
          <InlineNotice tone="info">{t('service.policy.autoRestartOffHint')}</InlineNotice>
        ) : null}
      </div>

      <div className="pm-field">
        <label className="pm-field__label" htmlFor="pm-service-policy-max-restarts">
          {t('service.policy.maxRestartsLabel')}
        </label>
        <input
          id="pm-service-policy-max-restarts"
          className="pm-input"
          type="number"
          min={0}
          max={10}
          step={1}
          value={form.maxRestarts}
          onChange={(event) => updateForm({ maxRestarts: event.target.value })}
          aria-describedby="pm-service-policy-max-restarts-hint"
          aria-invalid={errors.maxRestarts ? true : undefined}
        />
        <p id="pm-service-policy-max-restarts-hint" className="pm-field__hint">
          {t('service.policy.maxRestartsHint')}
        </p>
        {fieldError('maxRestarts')}
      </div>

      <div className="pm-field">
        <label className="pm-field__label" htmlFor="pm-service-policy-backoff">
          {t('service.policy.backoffLabel')}
        </label>
        <input
          id="pm-service-policy-backoff"
          className="pm-input"
          type="text"
          value={form.restartBackoffSeconds}
          onChange={(event) => updateForm({ restartBackoffSeconds: event.target.value })}
          placeholder={t('service.policy.backoffPlaceholder')}
          autoComplete="off"
          spellCheck={false}
          aria-describedby="pm-service-policy-backoff-hint"
          aria-invalid={errors.restartBackoffSeconds ? true : undefined}
        />
        <p id="pm-service-policy-backoff-hint" className="pm-field__hint">
          {t('service.policy.backoffHint')}
        </p>
        {fieldError('restartBackoffSeconds')}
      </div>

      <div className="pm-field">
        <label className="pm-field__label" htmlFor="pm-service-policy-stable-reset">
          {t('service.policy.stableResetLabel')}
        </label>
        <input
          id="pm-service-policy-stable-reset"
          className="pm-input"
          type="number"
          min={60}
          max={86400}
          step={1}
          value={form.stableResetSeconds}
          onChange={(event) => updateForm({ stableResetSeconds: event.target.value })}
          aria-describedby="pm-service-policy-stable-reset-hint"
          aria-invalid={errors.stableResetSeconds ? true : undefined}
        />
        <p id="pm-service-policy-stable-reset-hint" className="pm-field__hint">
          {t('service.policy.stableResetHint')}
        </p>
        {fieldError('stableResetSeconds')}
      </div>

      <div className="pm-field">
        <label className="pm-field__label" htmlFor="pm-service-policy-stop-grace">
          {t('service.policy.stopGraceLabel')}
        </label>
        <input
          id="pm-service-policy-stop-grace"
          className="pm-input"
          type="number"
          min={1}
          max={300}
          step={1}
          value={form.stopGraceSeconds}
          onChange={(event) => updateForm({ stopGraceSeconds: event.target.value })}
          aria-describedby="pm-service-policy-stop-grace-hint"
          aria-invalid={errors.stopGraceSeconds ? true : undefined}
        />
        <p id="pm-service-policy-stop-grace-hint" className="pm-field__hint">
          {t('service.policy.stopGraceHint')}
        </p>
        {fieldError('stopGraceSeconds')}
      </div>

      <div className="pm-page__actions">
        <ActionButton
          variant="primary"
          onClick={() => void handleSave()}
          pending={saving}
          pendingLabel={t('service.policy.saving')}
        >
          {t('service.policy.save')}
        </ActionButton>
      </div>
    </form>
  )
}
