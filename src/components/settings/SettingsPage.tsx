/**
 * 设置页（doc/04 §4.7）：外观（主题与密度）+ 通知与多渠道路由 + 配置导入导出 + 其余待接入分组说明。
 * 所有读写通过注入的 `PagesPort` 调用真实 IPC；未注入端口时明确说明不可用。
 */
import { AppearanceControls } from '@/components/AppearanceControls'
import type { PagesPort } from '@/components/pages/port'
import { InlineNotice } from '@/components/pages/ui'
import type { AppearanceController } from '@/components/shell/useAppearance'
import { t } from '@/i18n'

import { ConfigExportPanel } from './ConfigExportPanel'
import { ConfigImportWizard } from './ConfigImportWizard'
import { NotificationSettings } from './NotificationSettings'

export interface SettingsPageProps {
  appearance: AppearanceController
  port: PagesPort | null
  /** 配置导入成功应用后触发：刷新导航快照与外观设置。 */
  onConfigApplied?: () => void
}

export function SettingsPage({ appearance, port, onConfigApplied }: SettingsPageProps) {
  return (
    <div className="pm-page">
      <p className="pm-page__lead">{t('settings.pageDescription')}</p>

      <AppearanceControls appearance={appearance} variant="page" />

      <section
        className="pm-settings__section pm-settings__notifications"
        aria-labelledby="pm-settings-notifications-title"
      >
        <h2 id="pm-settings-notifications-title" className="pm-page__sectionTitle">
          {t('settings.notificationsTitle')}
        </h2>
        <p className="pm-page__text">{t('settings.notificationsLead')}</p>
        {port ? (
          <NotificationSettings port={port} />
        ) : (
          <InlineNotice tone="info">{t('notify.notConnected')}</InlineNotice>
        )}
      </section>

      <section
        className="pm-settings__section pm-settings__config"
        aria-labelledby="pm-settings-config-title"
      >
        <h2 id="pm-settings-config-title" className="pm-page__sectionTitle">
          {t('settings.configTitle')}
        </h2>
        <p className="pm-page__text">{t('settings.configLead')}</p>
        {port ? (
          <>
            <ConfigExportPanel port={port} />
            <ConfigImportWizard port={port} onApplied={onConfigApplied} />
          </>
        ) : (
          <InlineNotice tone="info">{t('config.notConnected')}</InlineNotice>
        )}
      </section>

      <section className="pm-settings__section">
        <h2 className="pm-page__sectionTitle">{t('settings.otherTitle')}</h2>
        <p className="pm-page__text">{t('settings.otherBody')}</p>
      </section>
    </div>
  )
}
