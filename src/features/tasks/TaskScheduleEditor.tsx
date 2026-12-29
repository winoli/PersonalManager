/**
 * 任务计划编辑器（doc/04 §4.3「设置」、§4.6；doc/01 §6.2、§6.2.1）。
 *
 * - 支持每日 / 每周 / 固定间隔 / 高级 Cron（五字段）编辑与 IANA 时区；
 * - 声明的输入参数在计划内以预设编辑（复用 InputForm/inputModel）：非敏感字段可编辑，
 *   `secret: true` 字段一律只读禁用且绝不提交其值；必填未满足或含必填敏感项时在
 *   启用开关旁说明原因并禁止启用；
 * - 预览未来 5 次由真实 `previewTaskSchedule` 计算，表单修改后旧预览立即作废，
 *   迟到的响应不会覆盖当前表单；
 * - 保存 / 启停 / 删除全部经真实 IPC，保存携带 `scheduledInputs`，成功后调用
 *   `getTaskSchedule` 做权威回读（含预设），并通知任务详情重新读取；不会启动、停止或运行任务；
 * - 删除必须二次确认；保存、预览、启停、删除各自忽略重复提交。
 */
import { useMemo, useRef, useState, type FormEvent } from 'react'

import type {
  ScheduleSpec,
  TaskSchedule,
  TaskScheduleSnapshot,
} from '@/api/client'
import { formatDateTime, isoTitle, t } from '@/i18n'

import { describeFailure } from '@/shared/ui/errors'
import { InputForm } from '@/shared/ui/InputForm'
import {
  scheduledInputsDraft,
  validateScheduledInputs,
  type InputDraft,
  type InputSpec,
  type ScheduledInputBlocker,
} from '@/shared/ui/inputModel'
import { describeSchedule, weekdayLabel } from '@/shared/ui/labels'
import type { PagesPort } from '@/shared/ui/port'
import {
  WEEKDAYS,
  buildScheduleSpec,
  scheduleToForm,
  type ScheduleField,
  type ScheduleFieldErrors,
  type ScheduleFormState,
  type ScheduleKind,
  type Weekday,
} from './scheduleModel'
import {
  ActionButton,
  InlineNotice,
  KeyValueList,
  StatusBadge,
  type KeyValueItem,
} from '@/shared/ui/ui'

type NoticeTone = 'success' | 'info' | 'warning' | 'error'

interface Notice {
  tone: NoticeTone
  message: string
}

interface ScheduleBaseline {
  spec: ScheduleSpec
  enabled: boolean
  lastOccurrenceUtc: string | null
  nextOccurrenceUtc: string | null
  scheduledInputs: Record<string, unknown> | null
}

export interface TaskScheduleEditorProps {
  port: PagesPort
  registrationId: string
  /** 来自任务详情的当前计划（仅用于首次初始化；之后以权威回读为准）。 */
  initial: TaskSchedule
  /** 任务详情中的已存计划参数预设（仅用于首次初始化；之后以权威回读为准）。 */
  initialScheduledInputs?: unknown
  /** 任务 manifest 声明的输入规格；非空时展示计划参数预设编辑器。 */
  inputSpecs?: readonly InputSpec[]
  /** 计划发生变更后调用：让任务详情重新读取（头部下次计划等随之更新）。 */
  onChanged: () => void
}

function presetRecord(value: unknown): Record<string, unknown> | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null
  return value as Record<string, unknown>
}

function baselineFromTaskSchedule(
  schedule: TaskSchedule,
  scheduledInputs: unknown,
): ScheduleBaseline | null {
  if (!schedule.spec) return null
  return {
    spec: schedule.spec,
    enabled: schedule.enabled,
    lastOccurrenceUtc: schedule.lastOccurrenceUtc,
    nextOccurrenceUtc: schedule.nextOccurrenceUtc,
    scheduledInputs: presetRecord(scheduledInputs),
  }
}

function baselineItems(baseline: ScheduleBaseline): KeyValueItem[] {
  const items: KeyValueItem[] = []
  if (baseline.lastOccurrenceUtc) {
    items.push({
      label: t('task.scheduleLastLabel'),
      value: (
        <span className="pm-tabular" title={isoTitle(baseline.lastOccurrenceUtc)}>
          {formatDateTime(baseline.lastOccurrenceUtc)}
        </span>
      ),
    })
  }
  if (baseline.nextOccurrenceUtc) {
    items.push({
      label: t('task.scheduleNextLabel'),
      value: (
        <span className="pm-tabular" title={isoTitle(baseline.nextOccurrenceUtc)}>
          {formatDateTime(baseline.nextOccurrenceUtc)}
        </span>
      ),
    })
  }
  return items
}

const EMPTY_INPUT_SPECS: readonly InputSpec[] = []

export function TaskScheduleEditor({
  port,
  registrationId,
  initial,
  initialScheduledInputs = null,
  inputSpecs = EMPTY_INPUT_SPECS,
  onChanged,
}: TaskScheduleEditorProps) {
  const hasInputSpecs = inputSpecs.length > 0
  const [baseline, setBaseline] = useState<ScheduleBaseline | null>(() =>
    baselineFromTaskSchedule(initial, initialScheduledInputs),
  )
  const [form, setForm] = useState<ScheduleFormState>(() => scheduleToForm(initial.spec))
  const [enabledDraft, setEnabledDraft] = useState<boolean>(() =>
    initial.spec ? initial.enabled : true,
  )
  const [presetDraft, setPresetDraft] = useState<InputDraft>(() =>
    scheduledInputsDraft(inputSpecs, initialScheduledInputs),
  )
  const [fieldErrors, setFieldErrors] = useState<ScheduleFieldErrors>({})
  const [notice, setNotice] = useState<Notice | null>(null)

  const [saving, setSaving] = useState(false)
  const [toggling, setToggling] = useState(false)
  const [deleting, setDeleting] = useState(false)
  const [confirmingDelete, setConfirmingDelete] = useState(false)

  const [previewing, setPreviewing] = useState(false)
  const [preview, setPreview] = useState<string[] | null>(null)
  const [previewError, setPreviewError] = useState<string | null>(null)

  const savingRef = useRef(false)
  const togglingRef = useRef(false)
  const deletingRef = useRef(false)
  const previewInFlightRef = useRef(false)
  const previewRequestRef = useRef(0)
  const readRequestRef = useRef(0)

  const busyOperations = saving || toggling || deleting

  const presetValidation = useMemo(
    () => validateScheduledInputs(inputSpecs, presetDraft),
    [inputSpecs, presetDraft],
  )
  const blockerText = (blocker: ScheduledInputBlocker): string =>
    blocker.code === 'required_secret'
      ? t('task.schedule.inputs.blockerSecret', { label: blocker.label, key: blocker.key })
      : t('task.schedule.inputs.blockerMissing', { label: blocker.label, key: blocker.key })
  const blockerMessages = presetValidation.blockers.map(blockerText)

  const updatePreset = (key: string, value: unknown) => {
    const spec = inputSpecs.find((candidate) => candidate.key === key)
    // 敏感项只读，且任何情况下都不把其值写入草稿。
    if (!spec || spec.secret) return
    setPresetDraft((previous) => ({ ...previous, [key]: value }))
    setNotice(null)
  }

  const adoptBaseline = (snapshot: TaskScheduleSnapshot | null) => {
    setPreview(null)
    setPreviewError(null)
    setConfirmingDelete(false)
    if (!snapshot) {
      setBaseline(null)
      setForm(scheduleToForm(null))
      setEnabledDraft(true)
      setPresetDraft(scheduledInputsDraft(inputSpecs, null))
      return
    }
    setBaseline({
      spec: snapshot.spec,
      enabled: snapshot.enabled,
      lastOccurrenceUtc: snapshot.lastOccurrenceUtc,
      nextOccurrenceUtc: snapshot.nextOccurrenceUtc,
      scheduledInputs: presetRecord(snapshot.scheduledInputs),
    })
    setForm(scheduleToForm(snapshot.spec))
    setEnabledDraft(snapshot.enabled)
    setPresetDraft(scheduledInputsDraft(inputSpecs, snapshot.scheduledInputs))
  }

  const readbackSchedule = async (
    successMessage: string,
    fallback: TaskScheduleSnapshot | null | undefined,
    successTone: NoticeTone = 'success',
  ): Promise<void> => {
    const request = ++readRequestRef.current
    try {
      const latest = await port.getTaskSchedule(registrationId)
      if (request !== readRequestRef.current) return
      adoptBaseline(latest)
      setNotice({ tone: successTone, message: successMessage })
    } catch (cause) {
      if (request !== readRequestRef.current) return
      if (fallback !== undefined) adoptBaseline(fallback)
      setNotice({
        tone: 'warning',
        message: t('task.schedule.readbackFailed', {
          message: describeFailure(cause).message,
        }),
      })
    }
  }

  const updateForm = (patch: Partial<ScheduleFormState>) => {
    // 表单一旦变化，任何在途预览与旧结果立即作废。
    previewRequestRef.current += 1
    previewInFlightRef.current = false
    setForm((previous) => ({ ...previous, ...patch }))
    setFieldErrors({})
    setPreview(null)
    setPreviewError(null)
    setPreviewing(false)
    setNotice(null)
  }

  const buildFromForm = (): ScheduleSpec | null => {
    const result = buildScheduleSpec(form)
    if (!result.ok) {
      setFieldErrors(result.errors)
      return null
    }
    setFieldErrors({})
    return result.spec
  }

  const handlePreview = async () => {
    if (previewInFlightRef.current) return
    const spec = buildFromForm()
    if (!spec) return
    previewInFlightRef.current = true
    const request = ++previewRequestRef.current
    setPreviewing(true)
    setPreview(null)
    setPreviewError(null)
    setNotice(null)
    try {
      const result = await port.previewTaskSchedule(spec, 5)
      if (request !== previewRequestRef.current) return
      setPreview(result.occurrences)
    } catch (cause) {
      if (request !== previewRequestRef.current) return
      setPreview(null)
      setPreviewError(
        t('task.schedule.previewError', { message: describeFailure(cause).message }),
      )
    } finally {
      if (request === previewRequestRef.current) {
        previewInFlightRef.current = false
        setPreviewing(false)
      }
    }
  }

  const handleSave = async () => {
    if (savingRef.current) return
    const spec = buildFromForm()
    if (!spec) return
    let successMessage = t('task.schedule.saved')
    let successTone: NoticeTone = 'success'
    // 计划参数预设：非敏感字段必须通过校验；启用时必填项必须全部满足。
    if (hasInputSpecs) {
      if (Object.keys(presetValidation.errors).length > 0) {
        setNotice({ tone: 'error', message: t('task.schedule.inputs.invalid') })
        return
      }
      if (enabledDraft && presetValidation.blockers.length > 0) {
        setNotice({
          tone: 'error',
          message: t('task.schedule.inputs.enableBlockedNotice', {
            reasons: blockerMessages.join(' '),
          }),
        })
        return
      }
      if (presetValidation.blockers.length > 0 || presetValidation.payload === null) {
        // 必填项未满足时后端只接受不带预设的停用保存（保留已存预设），
        // 因此不发送对象；回读后以权威状态为准并明确提示预设未更新。
        successMessage = t('task.schedule.inputs.savedWithoutPreset')
        successTone = 'warning'
      }
    }
    const presetPayload =
      hasInputSpecs && presetValidation.blockers.length === 0 ? presetValidation.payload : null
    // 提交开始后在途预览全部作废。
    previewRequestRef.current += 1
    previewInFlightRef.current = false
    setPreviewing(false)
    setPreview(null)
    setPreviewError(null)
    setConfirmingDelete(false)
    setNotice(null)
    setFieldErrors({})
    savingRef.current = true
    setSaving(true)
    try {
      const saved = hasInputSpecs
        ? await port.saveTaskSchedule(registrationId, spec, enabledDraft, presetPayload)
        : await port.saveTaskSchedule(registrationId, spec, enabledDraft)
      await readbackSchedule(successMessage, saved, successTone)
      onChanged()
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('task.schedule.saveError', { message: describeFailure(cause).message }),
      })
    } finally {
      savingRef.current = false
      setSaving(false)
    }
  }

  const handleToggle = async () => {
    if (togglingRef.current || !baseline) return
    const nextEnabled = !baseline.enabled
    togglingRef.current = true
    setToggling(true)
    setNotice(null)
    try {
      const snapshot = await port.setTaskScheduleEnabled(registrationId, nextEnabled)
      await readbackSchedule(
        nextEnabled ? t('task.schedule.enabledDone') : t('task.schedule.disabledDone'),
        snapshot,
      )
      onChanged()
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t(
          nextEnabled ? 'task.schedule.enableError' : 'task.schedule.disableError',
          { message: describeFailure(cause).message },
        ),
      })
    } finally {
      togglingRef.current = false
      setToggling(false)
    }
  }

  const handleDelete = async () => {
    if (deletingRef.current || !baseline) return
    deletingRef.current = true
    setDeleting(true)
    setNotice(null)
    try {
      const result = await port.deleteTaskSchedule(registrationId)
      if (result.deleted) {
        await readbackSchedule(t('task.schedule.deleted'), null)
      } else {
        await readbackSchedule(t('task.schedule.deleteMissing'), undefined, 'info')
      }
      onChanged()
    } catch (cause) {
      setNotice({
        tone: 'error',
        message: t('task.schedule.deleteError', { message: describeFailure(cause).message }),
      })
    } finally {
      deletingRef.current = false
      setDeleting(false)
    }
  }

  const fieldError = (field: ScheduleField) =>
    fieldErrors[field] ? (
      <p className="pm-field__error" role="alert">
        {fieldErrors[field]}
      </p>
    ) : null

  const showTime = form.kind === 'daily' || form.kind === 'weekly'

  return (
    <div className="pm-stack pm-stack--tight">
      <p className="pm-page__stateText">{t('task.schedule.lead')}</p>

      {notice ? (
        <InlineNotice tone={notice.tone} role={notice.tone === 'error' ? 'alert' : 'status'}>
          {notice.message}
        </InlineNotice>
      ) : null}

      <div className="pm-card pm-card--nested pm-stack pm-stack--tight">
        <div className="pm-section__head">
          <h3 className="pm-card__title">{t('task.schedule.currentTitle')}</h3>
          <div className="pm-row pm-row--wrap">
            <StatusBadge
              label={
                baseline
                  ? baseline.enabled
                    ? t('task.scheduleEnabled')
                    : t('task.scheduleDisabled')
                  : t('task.scheduleNone')
              }
              tone={baseline ? (baseline.enabled ? 'success' : 'neutral') : 'neutral'}
            />
            {baseline ? (
              <span className="pm-page__text">{describeSchedule(baseline.spec)}</span>
            ) : null}
          </div>
        </div>
        {baseline ? <KeyValueList items={baselineItems(baseline)} /> : null}
        {baseline ? (
          <div className="pm-page__actions">
            <ActionButton
              onClick={() => void handleToggle()}
              pending={toggling}
              disabled={saving || deleting}
              pendingLabel={
                baseline.enabled ? t('task.schedule.disabling') : t('task.schedule.enabling')
              }
            >
              {baseline.enabled ? t('task.schedule.disable') : t('task.schedule.enable')}
            </ActionButton>
            <ActionButton
              variant="danger"
              onClick={() => setConfirmingDelete(true)}
              disabled={busyOperations}
            >
              {t('task.schedule.delete')}
            </ActionButton>
          </div>
        ) : null}

        {confirmingDelete && baseline ? (
          <div
            className="pm-notice"
            data-tone="warning"
            role="group"
            aria-label={t('task.schedule.confirmTitle')}
          >
            <strong>{t('task.schedule.confirmTitle')}</strong>
            <p>{t('task.schedule.confirmBody')}</p>
            <div className="pm-page__actions">
              <ActionButton
                variant="danger"
                onClick={() => void handleDelete()}
                pending={deleting}
                disabled={saving || toggling}
                pendingLabel={t('task.schedule.deleting')}
              >
                {t('task.schedule.confirmDelete')}
              </ActionButton>
              <button
                type="button"
                className="pm-button pm-button--secondary"
                onClick={() => setConfirmingDelete(false)}
                disabled={deleting}
              >
                {t('common.cancel')}
              </button>
            </div>
          </div>
        ) : null}
      </div>

      <form
        className="pm-form"
        onSubmit={(event: FormEvent) => {
          event.preventDefault()
          void handleSave()
        }}
        noValidate
      >
        <h4 className="pm-card__title">{t('task.schedule.formTitle')}</h4>

        <div className="pm-field">
          <label className="pm-field__label" htmlFor="pm-schedule-kind">
            {t('task.schedule.kindLabel')}
          </label>
          <select
            id="pm-schedule-kind"
            className="pm-select"
            value={form.kind}
            onChange={(event) =>
              updateForm({ kind: event.target.value as ScheduleKind })
            }
          >
            <option value="daily">{t('task.schedule.kindDaily')}</option>
            <option value="weekly">{t('task.schedule.kindWeekly')}</option>
            <option value="interval">{t('task.schedule.kindInterval')}</option>
            <option value="cron">{t('task.schedule.kindCron')}</option>
          </select>
        </div>

        {showTime ? (
          <div className="pm-field">
            <label className="pm-field__label" htmlFor="pm-schedule-time">
              {t('task.schedule.localTimeLabel')}
            </label>
            <input
              id="pm-schedule-time"
              className="pm-input"
              type="time"
              step={1}
              value={form.localTime}
              onChange={(event) => updateForm({ localTime: event.target.value })}
              aria-describedby="pm-schedule-time-hint"
              aria-invalid={fieldErrors.localTime ? true : undefined}
            />
            <p id="pm-schedule-time-hint" className="pm-field__hint">
              {t('task.schedule.localTimeHint')}
            </p>
            {fieldError('localTime')}
          </div>
        ) : null}

        {form.kind === 'weekly' ? (
          <div className="pm-field">
            <label className="pm-field__label" htmlFor="pm-schedule-weekday">
              {t('task.schedule.weekdayLabel')}
            </label>
            <select
              id="pm-schedule-weekday"
              className="pm-select"
              value={form.weekday}
              onChange={(event) => updateForm({ weekday: event.target.value as Weekday })}
              aria-invalid={fieldErrors.weekday ? true : undefined}
            >
              {WEEKDAYS.map((day) => (
                <option key={day} value={day}>
                  {weekdayLabel(day)}
                </option>
              ))}
            </select>
            {fieldError('weekday')}
          </div>
        ) : null}

        {form.kind === 'interval' ? (
          <>
            <div className="pm-field">
              <label className="pm-field__label" htmlFor="pm-schedule-period">
                {t('task.schedule.intervalPeriodLabel')}
              </label>
              <input
                id="pm-schedule-period"
                className="pm-input"
                type="number"
                min={60}
                step={1}
                value={form.intervalPeriodSeconds}
                onChange={(event) =>
                  updateForm({ intervalPeriodSeconds: event.target.value })
                }
                aria-describedby="pm-schedule-period-hint"
                aria-invalid={fieldErrors.intervalPeriod ? true : undefined}
              />
              <p id="pm-schedule-period-hint" className="pm-field__hint">
                {t('task.schedule.intervalPeriodHint')}
              </p>
              {fieldError('intervalPeriod')}
            </div>
            <div className="pm-field">
              <label className="pm-field__label" htmlFor="pm-schedule-anchor">
                {t('task.schedule.intervalAnchorLabel')}
              </label>
              <input
                id="pm-schedule-anchor"
                className="pm-input"
                type="datetime-local"
                step={1}
                value={form.intervalAnchorLocal}
                onChange={(event) =>
                  updateForm({ intervalAnchorLocal: event.target.value })
                }
                aria-describedby="pm-schedule-anchor-hint"
                aria-invalid={fieldErrors.intervalAnchor ? true : undefined}
              />
              <p id="pm-schedule-anchor-hint" className="pm-field__hint">
                {t('task.schedule.intervalAnchorHint')}
              </p>
              {fieldError('intervalAnchor')}
            </div>
          </>
        ) : null}

        {form.kind === 'cron' ? (
          <div className="pm-field">
            <label className="pm-field__label" htmlFor="pm-schedule-cron">
              {t('task.schedule.cronLabel')}
            </label>
            <input
              id="pm-schedule-cron"
              className="pm-input"
              type="text"
              value={form.cronExpression}
              onChange={(event) => updateForm({ cronExpression: event.target.value })}
              placeholder={t('task.schedule.cronPlaceholder')}
              autoComplete="off"
              spellCheck={false}
              aria-describedby="pm-schedule-cron-hint"
              aria-invalid={fieldErrors.cron ? true : undefined}
            />
            <p id="pm-schedule-cron-hint" className="pm-field__hint">
              {t('task.schedule.cronHint')}
            </p>
            {fieldError('cron')}
          </div>
        ) : null}

        {form.kind !== 'interval' ? (
          <div className="pm-field">
            <label className="pm-field__label" htmlFor="pm-schedule-timezone">
              {t('task.schedule.timeZoneLabel')}
            </label>
            <input
              id="pm-schedule-timezone"
              className="pm-input"
              type="text"
              value={form.timeZone}
              onChange={(event) => updateForm({ timeZone: event.target.value })}
              placeholder={t('task.schedule.timeZonePlaceholder')}
              autoComplete="off"
              spellCheck={false}
              aria-describedby="pm-schedule-timezone-hint"
              aria-invalid={fieldErrors.timeZone ? true : undefined}
            />
            <p id="pm-schedule-timezone-hint" className="pm-field__hint">
              {t('task.schedule.timeZoneHint')}
            </p>
            {fieldError('timeZone')}
          </div>
        ) : null}

        {hasInputSpecs ? (
          <div className="pm-schedule-inputs">
            <InputForm
              idPrefix="pm-schedule-input"
              specs={inputSpecs}
              draft={presetDraft}
              errors={presetValidation.errors}
              disabled={busyOperations}
              canRefill={false}
              lockSecrets
              label={t('task.schedule.inputs.title')}
              lead={t('task.schedule.inputs.lead')}
              onChange={updatePreset}
              onRefill={() => undefined}
            />
          </div>
        ) : null}

        <div className="pm-field">
          <label className="pm-check">
            <input
              type="checkbox"
              className="pm-radio"
              checked={enabledDraft}
              onChange={(event) => setEnabledDraft(event.target.checked)}
              aria-describedby={
                blockerMessages.length > 0 ? 'pm-schedule-enable-warning' : undefined
              }
            />
            <span>{t('task.schedule.enabledLabel')}</span>
          </label>
          {blockerMessages.length > 0 ? (
            <div className="pm-field__warning" id="pm-schedule-enable-warning" role="status">
              <p className="pm-field__warningTitle">
                {t('task.schedule.inputs.enableBlocked')}
              </p>
              <ul>
                {blockerMessages.map((message) => (
                  <li key={message}>{message}</li>
                ))}
              </ul>
            </div>
          ) : null}
        </div>

        <div className="pm-page__actions">
          <ActionButton
            onClick={() => void handlePreview()}
            pending={previewing}
            disabled={busyOperations}
            pendingLabel={t('task.schedule.previewing')}
          >
            {t('task.schedule.preview')}
          </ActionButton>
          <ActionButton
            variant="primary"
            onClick={() => void handleSave()}
            pending={saving}
            disabled={toggling || deleting}
            pendingLabel={t('task.schedule.saving')}
          >
            {t('task.schedule.save')}
          </ActionButton>
        </div>
      </form>

      {preview ? (
        <section
          className="pm-card pm-card--nested"
          aria-label={t('task.schedule.previewTitle')}
        >
          <div className="pm-stack pm-stack--tight">
            <h4 className="pm-card__title">{t('task.schedule.previewTitle')}</h4>
            <ol className="pm-list">
              {preview.map((occurrence, index) => (
                <li
                  key={`${occurrence}-${index}`}
                  className="pm-list__row pm-tabular"
                  title={isoTitle(occurrence)}
                >
                  {formatDateTime(occurrence)}
                </li>
              ))}
            </ol>
          </div>
        </section>
      ) : null}

      {previewError ? <InlineNotice tone="error">{previewError}</InlineNotice> : null}
    </div>
  )
}
