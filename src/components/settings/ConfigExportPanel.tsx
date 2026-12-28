/**
 * 设置页 · 配置导出卡片（doc/04 §4.7–§4.8，doc/01 §6.9）。
 * 通过真实 `exportConfig` 生成脱敏的 v1.2（formatVersion 3）JSON；
 * 优先用 Blob 下载保存，环境不支持时回退为可复制的 JSON 文本。
 */
import { useState } from 'react'

import type { ConfigExportDocument } from '@/api/client'
import { describeFailure } from '@/components/pages/errors'
import type { PagesPort } from '@/components/pages/port'
import { ActionButton, CopyButton, InlineNotice } from '@/components/pages/ui'
import { formatDateTime, isoTitle, t } from '@/i18n'

import { configExportFileName, describeExportModules, downloadJsonFile } from './configFormat'

export interface ConfigExportPanelProps {
  port: PagesPort
}

interface DownloadNotice {
  tone: 'info' | 'warning'
  message: string
}

export function ConfigExportPanel({ port }: ConfigExportPanelProps) {
  const [exporting, setExporting] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [document, setDocument] = useState<ConfigExportDocument | null>(null)
  const [json, setJson] = useState<string | null>(null)
  const [downloadNotice, setDownloadNotice] = useState<DownloadNotice | null>(null)

  const handleExport = async () => {
    if (exporting) return
    setExporting(true)
    setError(null)
    setDownloadNotice(null)
    try {
      const next = await port.exportConfig()
      setDocument(next)
      setJson(JSON.stringify(next, null, 2))
    } catch (cause) {
      setDocument(null)
      setJson(null)
      setError(describeFailure(cause).message)
    } finally {
      setExporting(false)
    }
  }

  const handleDownload = () => {
    if (!json || !document) return
    const fileName = configExportFileName(document.exportedAt)
    const outcome = downloadJsonFile(fileName, json)
    if (outcome === 'started') {
      setDownloadNotice({
        tone: 'info',
        message: t('config.export.downloadStarted', { fileName }),
      })
    } else {
      setDownloadNotice({
        tone: 'warning',
        message: t('config.export.downloadUnavailable'),
      })
    }
  }

  return (
    <div className="pm-card pm-stack pm-config-export">
      <div className="pm-section__head">
        <h3 className="pm-card__title">{t('config.export.title')}</h3>
        <ActionButton
          variant="secondary"
          onClick={() => void handleExport()}
          pending={exporting}
          pendingLabel={t('config.export.pending')}
        >
          {t('config.export.action')}
        </ActionButton>
      </div>
      <p className="pm-page__text">{t('config.export.lead')}</p>

      {error ? (
        <InlineNotice tone="error">
          {t('config.export.error', { message: error })}
        </InlineNotice>
      ) : null}

      {document && json ? (
        <div className="pm-stack pm-stack--tight">
          <div className="pm-row pm-row--wrap">
            <span className="pm-meta">
              {t('config.export.summary', { count: document.registrations.length })}
            </span>
            <span className="pm-meta pm-tabular" title={isoTitle(document.exportedAt)}>
              {t('config.export.exportedAt', { time: formatDateTime(document.exportedAt) })}
            </span>
          </div>
          <p className="pm-meta">
            {t('config.export.modules', {
              modules: describeExportModules(document.settings).join('、'),
            })}
          </p>
          <div className="pm-page__actions">
            <button
              type="button"
              className="pm-button pm-button--primary"
              onClick={handleDownload}
            >
              {t('config.export.download')}
            </button>
            <CopyButton value={json} label={t('config.export.copyJson')} size="md" />
          </div>
          {downloadNotice ? (
            <InlineNotice tone={downloadNotice.tone}>{downloadNotice.message}</InlineNotice>
          ) : null}
          <p className="pm-page__stateText">{t('config.export.jsonHint')}</p>
          <textarea
            className="pm-input pm-code--block pm-config-json"
            readOnly
            rows={10}
            value={json}
            aria-label={t('config.export.jsonLabel')}
            onFocus={(event) => event.currentTarget.select()}
          />
        </div>
      ) : null}
    </div>
  )
}
