/**
 * 脚本 / 插件登记向导（doc/04 §4.6，当前纵切范围）：
 * 1. 填写扩展包目录并预检（真实 `precheckRegistration`）。
 * 2. 展示预检结果；路径冲突与 Manifest ID 冲突阻断提交。
 * 3. `requiresTrustConfirmation` 时展示信任确认，默认不勾选，必须勾选后才能提交。
 * 4. 提交 `registerPackage`，成功后展示回执、刷新侧栏导航并可跳转到详情页。
 *
 * 策略配置（任务/服务/插件策略）与参数化计划尚未接入，界面明确说明按后端默认策略登记。
 */
import { useState, type FormEvent } from 'react'

import type {
  PrecheckResult,
  RegisterPackageRequest,
  RegisterPackageResult,
} from '@/api/client'
import { servicePath, taskPath } from '@/components/shell/router'
import { t } from '@/i18n'

import { describeFailure } from '@/shared/ui/errors'
import { kindLabel } from '@/shared/ui/labels'
import type { PagesPort } from '@/shared/ui/port'
import {
  ActionButton,
  CopyButton,
  InlineNotice,
  KeyValueList,
  Mono,
  Section,
  StatusBadge,
  type KeyValueItem,
} from '@/shared/ui/ui'

export interface RegisterPageProps {
  port: PagesPort
  navigate: (path: string) => void
  /** 登记成功后刷新侧栏导航快照。 */
  onRegistered: () => void
}

function readKindQuery(): string | null {
  if (typeof window === 'undefined') return null
  const value = new URLSearchParams(window.location.search).get('kind')
  if (value === 'task' || value === 'service' || value === 'plugin') return value
  return null
}

/** 从已移除记录页跳入时预填原扩展包目录（doc/04 §4.9）。 */
function readDirectoryQuery(): string | null {
  if (typeof window === 'undefined') return null
  const value = new URLSearchParams(window.location.search).get('directory') ?? ''
  const trimmed = value.trim()
  return trimmed.length > 0 && trimmed.length <= 1024 ? trimmed : null
}

function precheckItems(precheck: PrecheckResult): KeyValueItem[] {
  return [
    { label: t('register.name'), value: precheck.name },
    {
      label: t('register.kind'),
      value: (
        <StatusBadge
          label={kindLabel(precheck.kind)}
          tone={precheck.kind === 'task' ? 'info' : precheck.kind === 'service' ? 'running' : 'waiting'}
        />
      ),
    },
    { label: t('register.version'), value: precheck.version || t('common.dash') },
    { label: t('register.manifestId'), value: <Mono>{precheck.manifestId}</Mono> },
    { label: t('register.canonicalPath'), value: <Mono>{precheck.canonicalPath}</Mono> },
    { label: t('register.protocolVersion'), value: precheck.protocolVersion },
    { label: t('register.negotiatedCore'), value: precheck.negotiatedCore },
    {
      label: t('register.capabilities'),
      value:
        precheck.capabilities.length > 0
          ? precheck.capabilities.join(' · ')
          : t('common.none'),
    },
    {
      label: t('register.missingOptional'),
      value:
        precheck.missingOptional.length > 0
          ? precheck.missingOptional.join(' · ')
          : t('common.none'),
    },
    { label: t('register.packageFingerprint'), value: <Mono>{precheck.packageFingerprint}</Mono> },
  ]
}

function receiptItems(receipt: RegisterPackageResult): KeyValueItem[] {
  const items: KeyValueItem[] = [
    {
      label: t('register.registrationId'),
      value: (
        <span className="pm-row pm-row--tight">
          <Mono>{receipt.registrationId}</Mono>
          <CopyButton value={receipt.registrationId} label={t('register.copyRegistrationId')} />
        </span>
      ),
    },
    { label: t('register.name'), value: receipt.name },
    { label: t('register.kind'), value: kindLabel(receipt.kind) },
    { label: t('register.version'), value: receipt.version ?? t('common.dash') },
    { label: t('register.canonicalPath'), value: <Mono>{receipt.path}</Mono> },
    { label: t('register.trustStatus'), value: receipt.trusted ? t('register.trusted') : t('task.untrusted') },
    { label: t('register.autoStart'), value: receipt.autoStart ? t('common.yes') : t('common.no') },
    { label: t('register.available'), value: receipt.available ? t('common.yes') : t('common.no') },
    { label: t('register.packageGeneration'), value: <span className="pm-tabular">{receipt.packageGeneration}</span> },
  ]
  if (receipt.negotiationSummary) {
    items.push({ label: t('register.negotiationSummary'), value: receipt.negotiationSummary })
  }
  items.push(
    { label: t('register.authorizationRevision'), value: <span className="pm-tabular">{receipt.authorizationRevision}</span> },
    { label: t('register.kvVersion'), value: <span className="pm-tabular">{receipt.kvVersion}</span> },
  )
  if (receipt.taskDefinitionId) {
    items.push({ label: t('register.taskDefinitionId'), value: <Mono>{receipt.taskDefinitionId}</Mono> })
  }
  if (receipt.serviceDefinitionId) {
    items.push({ label: t('register.serviceDefinitionId'), value: <Mono>{receipt.serviceDefinitionId}</Mono> })
  }
  if (receipt.packageFingerprint) {
    items.push({ label: t('register.packageFingerprint'), value: <Mono>{receipt.packageFingerprint}</Mono> })
  }
  items.push({ label: t('register.revision'), value: <span className="pm-tabular">{receipt.revision}</span> })
  return items
}

export function RegisterPage({ port, navigate, onRegistered }: RegisterPageProps) {
  const [directory, setDirectory] = useState(() => readDirectoryQuery() ?? '')
  const [displayName, setDisplayName] = useState('')
  const [directoryError, setDirectoryError] = useState<string | null>(null)
  const [checking, setChecking] = useState(false)
  const [precheckError, setPrecheckError] = useState<string | null>(null)
  const [precheck, setPrecheck] = useState<PrecheckResult | null>(null)
  const [trustConfirmed, setTrustConfirmed] = useState(false)
  const [submitting, setSubmitting] = useState(false)
  const [submitError, setSubmitError] = useState<string | null>(null)
  const [receipt, setReceipt] = useState<RegisterPackageResult | null>(null)

  const kindQuery = readKindQuery()
  const lead = kindQuery
    ? t('register.leadKind', { kind: kindLabel(kindQuery) })
    : t('register.lead')

  const handleDirectoryChange = (next: string) => {
    setDirectory(next)
    setDirectoryError(null)
    setPrecheckError(null)
    setSubmitError(null)
    // 目录变化后旧的预检结果不再对应当前输入，必须重新预检。
    setPrecheck(null)
    setTrustConfirmed(false)
  }

  const handlePrecheck = async (event?: FormEvent) => {
    event?.preventDefault()
    const trimmed = directory.trim()
    if (!trimmed) {
      setDirectoryError(t('register.directoryRequired'))
      return
    }
    setDirectoryError(null)
    setPrecheckError(null)
    setSubmitError(null)
    setChecking(true)
    try {
      const result = await port.precheckRegistration(trimmed)
      setPrecheck(result)
      setTrustConfirmed(false)
    } catch (cause) {
      setPrecheck(null)
      setPrecheckError(describeFailure(cause).message)
    } finally {
      setChecking(false)
    }
  }

  const hasConflict =
    precheck !== null && (precheck.pathConflict !== null || precheck.manifestIdConflict !== null)
  const needsTrust = precheck?.requiresTrustConfirmation ?? false
  const trustSatisfied = !needsTrust || trustConfirmed
  const canSubmit = precheck !== null && !hasConflict && trustSatisfied && !submitting
  const blockReason =
    precheck === null
      ? ''
      : hasConflict
        ? t('register.conflictBlocks')
        : !trustSatisfied
          ? t('register.trustRequiredHint')
          : ''

  const handleRegister = async () => {
    if (!precheck || hasConflict || !trustSatisfied || submitting) return
    setSubmitting(true)
    setSubmitError(null)
    const request: RegisterPackageRequest = {
      directory: precheck.canonicalPath || directory.trim(),
      trustConfirmed: needsTrust ? trustConfirmed : false,
    }
    const name = displayName.trim()
    if (name) request.displayName = name
    try {
      const result = await port.registerPackage(request)
      setReceipt(result)
      onRegistered()
    } catch (cause) {
      setSubmitError(describeFailure(cause).message)
    } finally {
      setSubmitting(false)
    }
  }

  const handleRegisterAnother = () => {
    setReceipt(null)
    setPrecheck(null)
    setDirectory('')
    setDisplayName('')
    setTrustConfirmed(false)
    setDirectoryError(null)
    setPrecheckError(null)
    setSubmitError(null)
  }

  if (receipt) {
    const canOpenTask = receipt.kind === 'task'
    const canOpenService = receipt.kind === 'service'
    return (
      <div className="pm-page">
        <p className="pm-page__lead">{t('register.successLead')}</p>
        <div className="pm-notice" data-tone="success" role="status">
          <strong>{t('register.successTitle')}</strong>
        </div>
        <Section title={t('register.receiptTitle')}>
          <KeyValueList items={receiptItems(receipt)} />
        </Section>
        <div className="pm-page__actions">
          {canOpenTask ? (
            <ActionButton
              variant="primary"
              onClick={() => navigate(taskPath(receipt.registrationId))}
            >
              {t('register.openTask')}
            </ActionButton>
          ) : null}
          {canOpenService ? (
            <ActionButton
              variant="primary"
              onClick={() => navigate(servicePath(receipt.registrationId))}
            >
              {t('register.openService')}
            </ActionButton>
          ) : null}
          <ActionButton variant={canOpenTask || canOpenService ? 'secondary' : 'primary'} onClick={handleRegisterAnother}>
            {t('register.registerAnother')}
          </ActionButton>
        </div>
      </div>
    )
  }

  return (
    <div className="pm-page">
      <p className="pm-page__lead">{lead}</p>

      <form className="pm-form" onSubmit={(event) => void handlePrecheck(event)} noValidate>
        <div className="pm-field">
          <label className="pm-field__label" htmlFor="pm-register-directory">
            {t('register.directoryLabel')}
          </label>
          <div className="pm-row">
            <input
              id="pm-register-directory"
              className="pm-input"
              value={directory}
              onChange={(event) => handleDirectoryChange(event.target.value)}
              placeholder={t('register.directoryPlaceholder')}
              aria-describedby="pm-register-directory-hint"
              aria-invalid={directoryError ? true : undefined}
              autoComplete="off"
              spellCheck={false}
              disabled={checking || submitting}
            />
            <ActionButton
              variant={precheck ? 'secondary' : 'primary'}
              onClick={() => void handlePrecheck()}
              pending={checking}
              pendingLabel={t('register.prechecking')}
            >
              {t('register.precheck')}
            </ActionButton>
          </div>
          <p id="pm-register-directory-hint" className="pm-field__hint">
            {t('register.directoryHint')}
          </p>
          {directoryError ? (
            <p className="pm-field__error" role="alert">
              {directoryError}
            </p>
          ) : null}
        </div>
      </form>

      {precheckError ? (
        <InlineNotice tone="error">
          {t('register.precheckError', { message: precheckError })}
        </InlineNotice>
      ) : null}

      {precheck ? (
        <>
          <Section title={t('register.resultTitle')}>
            {hasConflict && precheck.pathConflict ? (
              <InlineNotice tone="error">
                <strong>{t('register.pathConflictTitle')}</strong>
                <span>
                  {t('register.pathConflictBody', {
                    manifestId: precheck.pathConflict.manifestId,
                    registrationId: precheck.pathConflict.registrationId,
                  })}
                </span>
              </InlineNotice>
            ) : null}
            {hasConflict && precheck.manifestIdConflict ? (
              <InlineNotice tone="error">
                <strong>{t('register.manifestIdConflictTitle')}</strong>
                <span>
                  {t('register.manifestIdConflictBody', {
                    manifestId: precheck.manifestIdConflict.manifestId,
                    registrationId: precheck.manifestIdConflict.registrationId,
                    path: precheck.manifestIdConflict.path,
                  })}
                </span>
              </InlineNotice>
            ) : null}
            <KeyValueList items={precheckItems(precheck)} />
          </Section>

          <Section title={t('register.trustTitle')}>
            {needsTrust ? (
              <div className="pm-stack pm-stack--tight">
                <p className="pm-page__text">{t('register.trustIntro')}</p>
                <label className="pm-check">
                  <input
                    type="checkbox"
                    className="pm-radio"
                    checked={trustConfirmed}
                    onChange={(event) => setTrustConfirmed(event.target.checked)}
                    disabled={hasConflict || submitting}
                  />
                  <span>{t('register.trustCheckbox')}</span>
                </label>
              </div>
            ) : (
              <p className="pm-page__text">{t('register.trustNotRequired')}</p>
            )}
          </Section>

          <div className="pm-field">
            <label className="pm-field__label" htmlFor="pm-register-display-name">
              {t('register.displayNameLabel')}
            </label>
            <input
              id="pm-register-display-name"
              className="pm-input"
              value={displayName}
              onChange={(event) => setDisplayName(event.target.value)}
              placeholder={t('register.displayNamePlaceholder')}
              autoComplete="off"
              disabled={hasConflict || submitting}
            />
          </div>

          <p className="pm-page__stateText">{t('register.policyNote')}</p>

          {submitError ? (
            <InlineNotice tone="error">
              {t('register.submitError', { message: submitError })}
            </InlineNotice>
          ) : null}

          <div className="pm-page__actions">
            <ActionButton
              variant="primary"
              onClick={() => void handleRegister()}
              disabled={!canSubmit}
              reason={blockReason}
              pending={submitting}
              pendingLabel={t('register.submitting')}
            >
              {t('register.submit')}
            </ActionButton>
          </div>
        </>
      ) : null}
    </div>
  )
}
