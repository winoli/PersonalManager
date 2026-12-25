/**
 * 设置页 · 配置导入四步向导（doc/04 §4.8，doc/01 §6.9）。
 *
 * 1. 解析：选择本机 JSON 文件或直接粘贴，调用 `previewConfigImport` 生成预览；
 * 2. 预览：格式版本、导出时间、全局设置差异（独立「应用全局设置」开关）、
 *    插件主题回退、不支持的模块（阻止应用）与登记项摘要；
 * 3. 冲突处理：按 `allowedDecisions` 逐项选择跳过/新增/仅更新策略/重新定位，
 *    默认全部跳过；信任确认与随客户端启动确认默认关闭且必须显式勾选；
 * 4. 确认：汇总所选变更后调用 `applyConfigImport`；`preview_stale` 时引导重新预览，
 *    成功后展示回执并通知外壳刷新导航与外观。
 *
 * 不显示任何凭据原文；所有状态均来自真实 IPC 返回值。
 */
import { useRef, useState, type ChangeEvent, type FormEvent } from 'react'

import type {
  ConfigImportAction,
  ConfigImportPreview,
  ConfigImportPreviewItem,
  ConfigImportResult,
} from '@/api/client'
import { describeFailure } from '@/components/pages/errors'
import { kindLabel } from '@/components/pages/labels'
import type { PagesPort } from '@/components/pages/port'
import {
  ActionButton,
  InlineNotice,
  KeyValueList,
  Mono,
  StatusBadge,
  type KeyValueItem,
} from '@/components/pages/ui'
import { formatDateTime, isoTitle, t, type MessageKey } from '@/i18n'

import {
  configActionLabel,
  describeServicePolicy,
  describeTaskPolicy,
  formatConfigVersion,
  formatSettingField,
  formatSettingValue,
} from './configFormat'
import {
  actionNeedsTrust,
  applyBlockedReason,
  buildApplyRequest,
  createDecisions,
  decisionFor,
  isUnsupportedBlocked,
  validationBlockedReason,
  type DecisionMap,
  type ItemDecision,
} from './importModel'

type Step = 'parse' | 'preview' | 'resolve' | 'confirm'

const STEP_ORDER: readonly Step[] = ['parse', 'preview', 'resolve', 'confirm']

const STEP_LABEL_KEYS: Record<Step, MessageKey> = {
  parse: 'config.step.parse',
  preview: 'config.step.preview',
  resolve: 'config.step.resolve',
  confirm: 'config.step.confirm',
}

interface ApplyFailure {
  message: string
  detail: string | null
}

export interface ConfigImportWizardProps {
  port: PagesPort
  /** 导入成功应用后调用：刷新导航快照与外观设置。 */
  onApplied?: () => void
}

export function ConfigImportWizard({ port, onApplied }: ConfigImportWizardProps) {
  const [step, setStep] = useState<Step>('parse')
  const [content, setContent] = useState('')
  const [fileName, setFileName] = useState<string | null>(null)
  const [fileError, setFileError] = useState<string | null>(null)
  const [parsing, setParsing] = useState(false)
  const [parseError, setParseError] = useState<string | null>(null)
  const [preview, setPreview] = useState<ConfigImportPreview | null>(null)
  const [decisions, setDecisions] = useState<DecisionMap>({})
  const [applySettings, setApplySettings] = useState(false)
  const [repreviewNotice, setRepreviewNotice] = useState(false)
  const [repreviewing, setRepreviewing] = useState(false)
  const [applying, setApplying] = useState(false)
  const [applyFailure, setApplyFailure] = useState<ApplyFailure | null>(null)
  const [result, setResult] = useState<ConfigImportResult | null>(null)
  const requestRef = useRef(0)

  const handleFileChange = async (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0]
    if (!file) return
    setFileName(file.name)
    setFileError(null)
    setParseError(null)
    setPreview(null)
    try {
      const text = await file.text()
      setContent(text)
    } catch (cause) {
      setFileError(
        t('config.import.fileReadError', { message: describeFailure(cause).message }),
      )
    }
  }

  const handleParse = async () => {
    if (parsing || content.trim().length === 0) return
    const request = ++requestRef.current
    setParsing(true)
    setParseError(null)
    setRepreviewNotice(false)
    try {
      const next = await port.previewConfigImport(content)
      if (request !== requestRef.current) return
      setPreview(next)
      setDecisions(createDecisions(next))
      setApplySettings(next.settingsDiff.length > 0)
      setApplyFailure(null)
      setStep('preview')
    } catch (cause) {
      if (request !== requestRef.current) return
      setParseError(
        t('config.import.parseError', { message: describeFailure(cause).message }),
      )
    } finally {
      if (request === requestRef.current) setParsing(false)
    }
  }

  const handleRepreview = async () => {
    if (repreviewing) return
    const request = ++requestRef.current
    setRepreviewing(true)
    setApplyFailure(null)
    try {
      const next = await port.previewConfigImport(content)
      if (request !== requestRef.current) return
      setPreview(next)
      setDecisions(createDecisions(next))
      setApplySettings(next.settingsDiff.length > 0)
      setStep('preview')
      setRepreviewNotice(true)
    } catch (cause) {
      if (request !== requestRef.current) return
      const failure = describeFailure(cause)
      setApplyFailure({ message: failure.message, detail: failure.detail })
    } finally {
      if (request === requestRef.current) setRepreviewing(false)
    }
  }

  const handleApply = async () => {
    if (!preview || applying) return
    if (applyBlockedReason(preview, decisions, applySettings) !== null) return
    setApplying(true)
    setApplyFailure(null)
    try {
      const response = await port.applyConfigImport(
        buildApplyRequest(content, preview, decisions, applySettings),
      )
      setResult(response)
      onApplied?.()
    } catch (cause) {
      const failure = describeFailure(cause)
      setApplyFailure({ message: failure.message, detail: failure.detail })
    } finally {
      setApplying(false)
    }
  }

  const handleReset = () => {
    requestRef.current += 1
    setStep('parse')
    setContent('')
    setFileName(null)
    setFileError(null)
    setParseError(null)
    setPreview(null)
    setDecisions({})
    setApplySettings(false)
    setRepreviewNotice(false)
    setRepreviewing(false)
    setApplyFailure(null)
    setResult(null)
  }

  const setDecisionAction = (item: ConfigImportPreviewItem, action: ConfigImportAction) => {
    setDecisions((previous) => {
      const current = decisionFor(previous, item)
      const changed = current.action !== action
      return {
        ...previous,
        [item.index]: {
          ...current,
          action,
          trustConfirmed: changed ? false : current.trustConfirmed,
          autoStartConfirmed: changed ? false : current.autoStartConfirmed,
        },
      }
    })
    setApplyFailure(null)
  }

  const patchDecision = (item: ConfigImportPreviewItem, patch: Partial<ItemDecision>) => {
    setDecisions((previous) => ({
      ...previous,
      [item.index]: { ...decisionFor(previous, item), ...patch },
    }))
    setApplyFailure(null)
  }

  const skipMissing = () => {
    if (!preview) return
    setDecisions((previous) => {
      const next: DecisionMap = { ...previous }
      for (const item of preview.registrations) {
        if (item.directoryAvailable) continue
        next[item.index] = {
          ...decisionFor(previous, item),
          action: 'skip',
          trustConfirmed: false,
          autoStartConfirmed: false,
        }
      }
      return next
    })
    setApplyFailure(null)
  }

  const skipAll = () => {
    if (!preview) return
    setDecisions(createDecisions(preview))
    setApplyFailure(null)
  }

  const blockedUnsupported = preview !== null && isUnsupportedBlocked(preview)
  const resolveBlocked =
    preview !== null ? validationBlockedReason(preview, decisions) : null
  const confirmBlocked =
    preview !== null ? applyBlockedReason(preview, decisions, applySettings) : null

  const currentIndex = result ? STEP_ORDER.length : STEP_ORDER.indexOf(step)
  const hasMissing = preview?.registrations.some((item) => !item.directoryAvailable) ?? false

  return (
    <div className="pm-card pm-stack pm-config-wizard">
      <div className="pm-section__head">
        <h3 className="pm-card__title">{t('config.import.title')}</h3>
      </div>
      <p className="pm-page__text">{t('config.import.lead')}</p>

      <ol className="pm-steps" aria-label={t('config.stepsLabel')}>
        {STEP_ORDER.map((key, index) => {
          const state = index < currentIndex ? 'done' : index === currentIndex ? 'current' : 'upcoming'
          return (
            <li
              key={key}
              className="pm-step"
              data-state={state}
              aria-current={state === 'current' ? 'step' : undefined}
            >
              <span className="pm-step__index" aria-hidden="true">
                {index + 1}
              </span>
              <span className="pm-step__label">{t(STEP_LABEL_KEYS[key])}</span>
            </li>
          )
        })}
      </ol>

      {result ? (
        <div className="pm-stack">
          <div className="pm-notice" data-tone="success" role="status">
            <h3 className="pm-card__title">{t('config.result.title')}</h3>
            <p>{t('config.result.lead')}</p>
          </div>
          <div className="pm-card pm-card--nested pm-stack pm-stack--tight">
            <p className="pm-page__text">
              {result.appliedSettings
                ? t('config.result.settingsApplied')
                : t('config.result.settingsKept')}
            </p>
            {result.registrations.length === 0 ? (
              <p className="pm-page__stateText">{t('config.result.itemsEmpty')}</p>
            ) : (
              <ul className="pm-list">
                {result.registrations.map((item) => {
                  const source = preview?.registrations.find(
                    (candidate) => candidate.index === item.index,
                  )
                  const name = source?.displayName || item.manifestId
                  return (
                    <li key={item.index} className="pm-list__row pm-stack pm-stack--tight">
                      <span className="pm-card__subtitle">
                        {t('config.confirm.itemLine', {
                          name,
                          action: configActionLabel(item.action),
                        })}
                      </span>
                      {item.registrationId ? (
                        <span className="pm-meta">
                          <Mono>{item.registrationId}</Mono>
                        </span>
                      ) : null}
                      {item.directory ? (
                        <span className="pm-meta">
                          <Mono>{item.directory}</Mono>
                        </span>
                      ) : null}
                      {item.action !== 'skip' ? (
                        <span className="pm-meta">
                          {t('config.result.trusted', {
                            state: item.trusted
                              ? t('config.result.trustedYes')
                              : t('config.result.trustedNo'),
                          })}
                        </span>
                      ) : null}
                      {item.action !== 'skip' && source?.autoStartRequested ? (
                        <span className="pm-meta">
                          {t('config.result.autoStart', {
                            state: item.autoStart
                              ? t('config.result.autoStartOn')
                              : t('config.result.autoStartOff'),
                          })}
                        </span>
                      ) : null}
                    </li>
                  )
                })}
              </ul>
            )}
          </div>
          {result.suppressedAutoStart.length > 0 ? (
            <div className="pm-notice" data-tone="warning" role="status">
              <strong>{t('config.result.suppressedTitle')}</strong>
              <span>
                {result.suppressedAutoStart
                  .map(
                    (manifestId) =>
                      preview?.registrations.find(
                        (candidate) => candidate.manifestId === manifestId,
                      )?.displayName || manifestId,
                  )
                  .join('、')}
              </span>
            </div>
          ) : null}
          <div className="pm-page__actions">
            <ActionButton variant="primary" onClick={handleReset}>
              {t('config.result.another')}
            </ActionButton>
          </div>
        </div>
      ) : null}

      {!result && step === 'parse' ? (
        <form
          className="pm-form"
          onSubmit={(event: FormEvent) => {
            event.preventDefault()
            void handleParse()
          }}
          noValidate
        >
          <div className="pm-field">
            <label className="pm-field__label" htmlFor="pm-config-file">
              {t('config.import.fileLabel')}
            </label>
            <input
              id="pm-config-file"
              className="pm-input pm-config-file"
              type="file"
              accept=".json,application/json"
              onChange={(event) => void handleFileChange(event)}
              aria-describedby="pm-config-file-hint"
              disabled={parsing}
            />
            <p id="pm-config-file-hint" className="pm-field__hint">
              {t('config.import.fileHint')}
            </p>
            {fileName && !fileError ? (
              <p className="pm-field__hint">
                {t('config.import.fileChosen', { name: fileName })}
              </p>
            ) : null}
            {fileError ? (
              <p className="pm-field__error" role="alert">
                {fileError}
              </p>
            ) : null}
          </div>
          <div className="pm-field">
            <label className="pm-field__label" htmlFor="pm-config-json">
              {t('config.import.jsonLabel')}
            </label>
            <textarea
              id="pm-config-json"
              className="pm-input pm-code--block pm-config-json"
              rows={10}
              value={content}
              onChange={(event) => {
                setContent(event.target.value)
                setParseError(null)
                setPreview(null)
              }}
              placeholder={t('config.import.jsonPlaceholder')}
              spellCheck={false}
              disabled={parsing}
            />
          </div>
          {parseError ? <InlineNotice tone="error">{parseError}</InlineNotice> : null}
          <div className="pm-page__actions">
            <ActionButton
              variant="primary"
              onClick={() => void handleParse()}
              disabled={content.trim().length === 0}
              reason={t('config.import.contentRequired')}
              pending={parsing}
              pendingLabel={t('config.import.parsing')}
            >
              {t('config.import.parse')}
            </ActionButton>
          </div>
        </form>
      ) : null}

      {!result && step === 'preview' && preview ? (
        <div className="pm-stack">
          {repreviewNotice ? (
            <InlineNotice tone="info">{t('config.confirm.repreviewDone')}</InlineNotice>
          ) : null}

          <div className="pm-card pm-card--nested pm-stack pm-stack--tight">
            <h3 className="pm-card__title">{t('config.preview.title')}</h3>
            <KeyValueList items={previewMetaItems(preview)} />
          </div>

          {preview.unsupportedModules.length > 0 ? (
            <div
              className="pm-notice"
              data-tone="error"
              role="alert"
              aria-label={t('config.preview.unsupportedTitle')}
            >
              <div className="pm-section__head">
                <strong>{t('config.preview.unsupportedTitle')}</strong>
                <StatusBadge
                  label={t('config.preview.unsupportedCount', {
                    count: preview.unsupportedModules.length,
                  })}
                  tone="error"
                />
              </div>
              <p>{t('config.preview.unsupportedBlock')}</p>
              <ul className="pm-list">
                {preview.unsupportedModules.map((module, index) => (
                  <li
                    key={`${module.path}-${index}`}
                    className="pm-list__row pm-stack pm-stack--tight"
                  >
                    <Mono>{module.path}</Mono>
                    <span className="pm-page__stateText">{module.reason}</span>
                  </li>
                ))}
              </ul>
            </div>
          ) : null}

          <section className="pm-card pm-card--nested" aria-label={t('config.preview.settingsTitle')}>
            <div className="pm-stack pm-stack--tight">
              <div className="pm-section__head">
                <h3 className="pm-card__title">{t('config.preview.settingsTitle')}</h3>
                <StatusBadge
                  label={t('config.preview.settingsCount', {
                    count: preview.settingsDiff.length,
                  })}
                  tone={preview.settingsDiff.length > 0 ? 'info' : 'neutral'}
                />
              </div>
              {preview.settingsDiff.length === 0 ? (
                <p className="pm-page__stateText">{t('config.preview.settingsNone')}</p>
              ) : (
                <>
                  <label className="pm-check">
                    <input
                      type="checkbox"
                      className="pm-radio"
                      checked={applySettings}
                      onChange={(event) => {
                        setApplySettings(event.target.checked)
                        setApplyFailure(null)
                      }}
                    />
                    <span>{t('config.preview.applySettings')}</span>
                  </label>
                  <p className="pm-field__hint">{t('config.preview.applySettingsHint')}</p>
                  <ul className="pm-list">
                    {preview.settingsDiff.map((change, index) => (
                      <li
                        key={`${change.field}-${index}`}
                        className="pm-list__row pm-row pm-row--wrap"
                      >
                        <span className="pm-card__subtitle">
                          {formatSettingField(change.field)}
                        </span>
                        <span className="pm-meta">
                          {formatSettingValue(change.field, change.current)}
                        </span>
                        <span className="pm-meta" aria-hidden="true">
                          →
                        </span>
                        <span className="pm-page__text">
                          {formatSettingValue(change.field, change.incoming)}
                        </span>
                      </li>
                    ))}
                  </ul>
                </>
              )}
            </div>
          </section>

          {preview.themeFallbacks.length > 0 ? (
            <div
              className="pm-notice"
              data-tone="warning"
              role="status"
              aria-label={t('config.preview.themeFallbackTitle')}
            >
              <strong>{t('config.preview.themeFallbackTitle')}</strong>
              <p>{t('config.preview.themeFallbackIntro')}</p>
              <ul className="pm-list">
                {preview.themeFallbacks.map((fallback, index) => (
                  <li
                    key={`${fallback.field}-${index}`}
                    className="pm-list__row"
                  >
                    {t('config.preview.themeFallbackItem', {
                      field: formatSettingField(fallback.field),
                      requested: formatSettingValue(fallback.field, fallback.requested),
                      applied: formatSettingValue(fallback.field, fallback.applied),
                    })}
                  </li>
                ))}
              </ul>
            </div>
          ) : null}

          <section
            className="pm-card pm-card--nested"
            aria-label={t('config.preview.registrationsTitle', {
              count: preview.registrations.length,
            })}
          >
            <div className="pm-stack pm-stack--tight">
              <h3 className="pm-card__title">
                {t('config.preview.registrationsTitle', {
                  count: preview.registrations.length,
                })}
              </h3>
              {preview.registrations.length === 0 ? (
                <p className="pm-page__stateText">{t('config.preview.registrationsEmpty')}</p>
              ) : (
                <ul className="pm-list">
                  {preview.registrations.map((item) => (
                    <li
                      key={item.index}
                      className="pm-list__row pm-stack pm-stack--tight"
                    >
                      <div className="pm-row pm-row--wrap">
                        <span className="pm-card__subtitle">
                          {item.displayName || item.manifestId}
                        </span>
                        <StatusBadge label={kindLabel(item.kind)} tone="neutral" />
                        <StatusBadge
                          label={
                            item.directoryAvailable
                              ? t('config.item.dirAvailable')
                              : t('config.item.dirMissing')
                          }
                          tone={item.directoryAvailable ? 'success' : 'warning'}
                        />
                        {item.manifestIdConflict ? (
                          <StatusBadge
                            label={t('config.item.idConflictTitle')}
                            tone="warning"
                          />
                        ) : null}
                        {item.pathConflict ? (
                          <StatusBadge label={t('config.item.pathConflictTitle')} tone="error" />
                        ) : null}
                      </div>
                      <Mono>{item.manifestId}</Mono>
                      <Mono>{item.directory}</Mono>
                      <span className="pm-meta">
                        {t('config.preview.allowedDecisions', {
                          list: item.allowedDecisions.map(configActionLabel).join(' / '),
                        })}
                      </span>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          </section>

          <div className="pm-page__actions">
            <button
              type="button"
              className="pm-button pm-button--secondary"
              onClick={() => setStep('parse')}
            >
              {t('config.import.back')}
            </button>
            <ActionButton
              variant="primary"
              onClick={() => setStep('resolve')}
              disabled={blockedUnsupported}
              reason={blockedUnsupported ? t('config.import.blockedUnsupported') : ''}
            >
              {t('config.import.nextResolve')}
            </ActionButton>
          </div>
        </div>
      ) : null}

      {!result && step === 'resolve' && preview ? (
        <div className="pm-stack">
          <div className="pm-section__head">
            <p className="pm-page__stateText">{t('config.resolve.lead')}</p>
            <div className="pm-row pm-row--wrap">
              {hasMissing ? (
                <button type="button" className="pm-link-button" onClick={skipMissing}>
                  {t('config.bulkSkipMissing')}
                </button>
              ) : null}
              {preview.registrations.length > 0 ? (
                <button type="button" className="pm-link-button" onClick={skipAll}>
                  {t('config.bulkSkipAll')}
                </button>
              ) : null}
            </div>
          </div>

          {preview.registrations.length === 0 ? (
            <p className="pm-page__stateText">{t('config.preview.registrationsEmpty')}</p>
          ) : (
            preview.registrations.map((item) => (
              <ResolveItemCard
                key={item.index}
                item={item}
                decision={decisionFor(decisions, item)}
                onChangeAction={(action) => setDecisionAction(item, action)}
                onPatch={(patch) => patchDecision(item, patch)}
              />
            ))
          )}

          <div className="pm-page__actions">
            <button
              type="button"
              className="pm-button pm-button--secondary"
              onClick={() => setStep('preview')}
            >
              {t('config.import.back')}
            </button>
            <ActionButton
              variant="primary"
              onClick={() => setStep('confirm')}
              disabled={resolveBlocked !== null}
              reason={resolveBlocked ?? ''}
            >
              {t('config.import.nextConfirm')}
            </ActionButton>
          </div>
        </div>
      ) : null}

      {!result && step === 'confirm' && preview ? (
        <div className="pm-stack">
          <div className="pm-card pm-card--nested pm-stack pm-stack--tight">
            <h3 className="pm-card__title">{t('config.confirm.title')}</h3>
            <p className="pm-page__text">{t('config.confirm.lead')}</p>
            <ul className="pm-list">
              <li className="pm-list__row">
                {preview.settingsDiff.length === 0
                  ? t('config.confirm.settingsNoDiff')
                  : applySettings
                    ? t('config.confirm.settingsApply', { count: preview.settingsDiff.length })
                    : t('config.confirm.settingsKeep')}
              </li>
              {preview.registrations.map((item) => {
                const decision = decisionFor(decisions, item)
                const name = item.displayName || item.manifestId
                return (
                  <li
                    key={item.index}
                    className="pm-list__row pm-stack pm-stack--tight"
                  >
                    <span className="pm-card__subtitle">
                      {t('config.confirm.itemLine', {
                        name,
                        action: configActionLabel(decision.action),
                      })}
                    </span>
                    {decision.action === 'relocate' && decision.directory.trim() ? (
                      <span className="pm-meta">
                        {t('config.confirm.relocateTarget', {
                          directory: decision.directory.trim(),
                        })}
                      </span>
                    ) : null}
                    {decision.action !== 'skip' && actionNeedsTrust(decision.action) ? (
                      <span className="pm-meta">
                        {decision.trustConfirmed
                          ? t('config.confirm.trustYes')
                          : t('config.confirm.trustNo')}
                      </span>
                    ) : null}
                    {decision.action !== 'skip' && item.autoStartRequested ? (
                      <span className="pm-meta">
                        {decision.autoStartConfirmed
                          ? t('config.confirm.autoStartConfirmed')
                          : t('config.confirm.autoStartSuppressed')}
                      </span>
                    ) : null}
                  </li>
                )
              })}
            </ul>
            {preview.registrations.length === 0 ? (
              <p className="pm-page__stateText">{t('config.confirm.registrationEmpty')}</p>
            ) : null}
          </div>

          {applyFailure ? (
            applyFailure.detail === 'preview_stale' ||
            applyFailure.detail === 'unsupported_modules' ? (
              <div
                className="pm-notice"
                data-tone="warning"
                role="alert"
                aria-label={t('config.confirm.staleTitle')}
              >
                <strong>{t('config.confirm.staleTitle')}</strong>
                <p>{t('config.confirm.staleBody')}</p>
                {applyFailure.detail === 'unsupported_modules' ? (
                  <p>{t('config.confirm.applyError', { message: applyFailure.message })}</p>
                ) : null}
                <div className="pm-page__actions">
                  <ActionButton
                    variant="primary"
                    onClick={() => void handleRepreview()}
                    pending={repreviewing}
                    pendingLabel={t('config.confirm.repreviewing')}
                  >
                    {t('config.confirm.repreview')}
                  </ActionButton>
                </div>
              </div>
            ) : (
              <InlineNotice tone="error">
                {t('config.confirm.applyError', { message: applyFailure.message })}
              </InlineNotice>
            )
          ) : null}

          <div className="pm-page__actions">
            <button
              type="button"
              className="pm-button pm-button--secondary"
              onClick={() => {
                setApplyFailure(null)
                setStep('resolve')
              }}
              disabled={applying}
            >
              {t('config.confirm.backResolve')}
            </button>
            <ActionButton
              variant="primary"
              onClick={() => void handleApply()}
              disabled={confirmBlocked !== null}
              reason={confirmBlocked ?? ''}
              pending={applying}
              pendingLabel={t('config.confirm.applying')}
            >
              {t('config.confirm.apply')}
            </ActionButton>
          </div>
        </div>
      ) : null}
    </div>
  )
}

function previewMetaItems(preview: ConfigImportPreview): KeyValueItem[] {
  const items: KeyValueItem[] = [
    {
      label: t('config.preview.formatLabel'),
      value: formatConfigVersion(preview.formatVersion),
    },
  ]
  if (preview.exportedAt) {
    items.push({
      label: t('config.preview.exportedAt'),
      value: (
        <span className="pm-tabular" title={isoTitle(preview.exportedAt)}>
          {formatDateTime(preview.exportedAt)}
        </span>
      ),
    })
  }
  return items
}

interface ResolveItemCardProps {
  item: ConfigImportPreviewItem
  decision: ItemDecision
  onChangeAction: (action: ConfigImportAction) => void
  onPatch: (patch: Partial<ItemDecision>) => void
}

function ResolveItemCard({ item, decision, onChangeAction, onPatch }: ResolveItemCardProps) {
  const titleId = `pm-config-item-${item.index}`
  const name = item.displayName || item.manifestId
  const needsTrust = actionNeedsTrust(decision.action)
  const relocateInputId = `pm-config-relocate-${item.index}`

  const facts: KeyValueItem[] = [
    { label: t('config.item.manifestId'), value: <Mono>{item.manifestId}</Mono> },
    { label: t('config.item.directory'), value: <Mono>{item.directory}</Mono> },
  ]
  if (item.displayName) {
    facts.push({ label: t('config.item.displayName'), value: item.displayName })
  }
  if (item.directoryAvailable && item.detectedManifestId) {
    const detected = [
      item.detectedKind ? kindLabel(item.detectedKind) : null,
      item.detectedVersion ? t('config.item.detectedVersion', { version: item.detectedVersion }) : null,
    ]
      .filter(Boolean)
      .join(' · ')
    facts.push({
      label: t('config.item.detectedLabel'),
      value: (
        <span>
          <Mono>{item.detectedManifestId}</Mono>
          {detected ? ` · ${detected}` : ''}
        </span>
      ),
    })
  }
  if (item.hasSchedule) {
    facts.push({
      label: t('config.item.schedule'),
      value: item.enabledSchedule
        ? t('config.item.scheduleEnabled')
        : t('config.item.scheduleDisabled'),
    })
  }
  if (item.taskPolicy) {
    facts.push({
      label: t('config.item.taskPolicyLabel'),
      value: describeTaskPolicy(item.taskPolicy),
    })
  }
  if (item.servicePolicy) {
    facts.push({
      label: t('config.item.servicePolicyLabel'),
      value: describeServicePolicy(item.servicePolicy),
    })
  }

  return (
    <fieldset className="pm-card pm-config-item" aria-labelledby={titleId}>
      <div className="pm-stack pm-stack--tight">
        <div className="pm-section__head">
          <h4 id={titleId} className="pm-card__title">
            {name}
          </h4>
          <div className="pm-row pm-row--wrap">
            <StatusBadge label={kindLabel(item.kind)} tone="neutral" />
            <StatusBadge
              label={
                item.directoryAvailable
                  ? t('config.item.dirAvailable')
                  : t('config.item.dirMissing')
              }
              tone={item.directoryAvailable ? 'success' : 'warning'}
            />
            {item.manifestIdConflict ? (
              <StatusBadge label={t('config.item.idConflictTitle')} tone="warning" />
            ) : null}
            {item.pathConflict ? (
              <StatusBadge label={t('config.item.pathConflictTitle')} tone="error" />
            ) : null}
            {item.requiresTrustConfirmation && needsTrust ? (
              <StatusBadge label={t('config.item.trustRequiredBadge')} tone="warning" />
            ) : null}
          </div>
        </div>

        <KeyValueList items={facts} />

        {!item.directoryAvailable ? (
          <InlineNotice tone="warning">
            {t('config.item.dirMissingDetail', {
              message: item.directoryError ?? t('config.preview.valueNone'),
            })}
          </InlineNotice>
        ) : null}

        {!item.manifestMatches ? (
          <InlineNotice tone="warning">{t('config.item.manifestMismatch')}</InlineNotice>
        ) : null}

        {item.pathConflict ? (
          <InlineNotice tone="error">
            <strong>{t('config.item.pathConflictTitle')}</strong>
            <span>
              {t('config.item.pathConflictBody', {
                registrationId: item.pathConflict.registrationId,
                manifestId: item.pathConflict.manifestId,
              })}
            </span>
          </InlineNotice>
        ) : null}

        {item.manifestIdConflict ? (
          <InlineNotice tone="warning">
            <strong>{t('config.item.idConflictTitle')}</strong>
            <span>
              {t('config.item.idConflictBody', {
                registrationId: item.manifestIdConflict.registrationId,
                path: item.manifestIdConflict.path,
              })}
            </span>
            <span className="pm-page__stateText">
              {item.existingDirectoryAvailable
                ? t('config.item.existingDirAvailable')
                : t('config.item.existingDirMissing')}
            </span>
          </InlineNotice>
        ) : null}

        {item.autoStartRequested ? (
          <InlineNotice tone="warning">{t('config.item.autoStartRequested')}</InlineNotice>
        ) : null}

        <fieldset className="pm-config-decisions">
          <legend className="pm-field__label">{t('config.item.decisionLegend')}</legend>
          <div className="pm-config-decisions__options">
            {item.allowedDecisions.map((action) => (
              <label key={action} className="pm-check pm-check--inline">
                <input
                  type="radio"
                  className="pm-radio"
                  name={`pm-config-decision-${item.index}`}
                  value={action}
                  checked={decision.action === action}
                  onChange={() => onChangeAction(action)}
                />
                <span>{configActionLabel(action)}</span>
              </label>
            ))}
          </div>
        </fieldset>

        {decision.action === 'relocate' ? (
          <div className="pm-field">
            <label className="pm-field__label" htmlFor={relocateInputId}>
              {t('config.item.relocateLabel')}
            </label>
            <input
              id={relocateInputId}
              className="pm-input"
              value={decision.directory}
              onChange={(event) => onPatch({ directory: event.target.value })}
              placeholder={t('config.item.relocatePlaceholder')}
              autoComplete="off"
              spellCheck={false}
            />
          </div>
        ) : null}

        {needsTrust ? (
          <div className="pm-stack pm-stack--tight">
            <label className="pm-check">
              <input
                type="checkbox"
                className="pm-radio"
                checked={decision.trustConfirmed}
                onChange={(event) => onPatch({ trustConfirmed: event.target.checked })}
              />
              <span>{t('config.item.trustLabel')}</span>
            </label>
            {!decision.trustConfirmed ? (
              <p className="pm-field__hint">{t('config.item.trustHint')}</p>
            ) : null}
          </div>
        ) : null}

        {item.autoStartRequested && decision.action !== 'skip' ? (
          <label className="pm-check">
            <input
              type="checkbox"
              className="pm-radio"
              checked={decision.autoStartConfirmed}
              onChange={(event) => onPatch({ autoStartConfirmed: event.target.checked })}
            />
            <span>{t('config.item.autoStartLabel')}</span>
          </label>
        ) : null}
      </div>
    </fieldset>
  )
}
