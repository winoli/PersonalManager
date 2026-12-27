import { useId } from 'react'

import { t } from '@/i18n'

import {
  BUILTIN_THEMES,
  type Density,
  type ThemeDescriptor,
  type ThemeId,
} from './shell/contracts'
import type { AppearanceController } from './shell/useAppearance'

export interface AppearanceControlsProps {
  appearance: AppearanceController
  variant: 'popover' | 'page'
}

const DENSITIES: readonly Density[] = ['comfortable', 'compact']

function themeHint(theme: ThemeDescriptor): string {
  if (theme.id === 'notion-linear') return t('appearance.theme.notion.hint')
  if (theme.id === 'cyberpunk-2077') return t('appearance.theme.cyber.hint')
  const appearanceLabel = t(`appearance.appearance.${theme.appearance}`)
  return theme.pluginName ? `${appearanceLabel} · ${theme.pluginName}` : appearanceLabel
}

function buildResolvedText(appearance: AppearanceController, nameOf: (id: string) => string): string {
  const { resolved, systemAppearance } = appearance
  if (resolved.fallbackApplied) {
    const theme = nameOf(resolved.baseTheme)
    return systemAppearance === 'light'
      ? t('appearance.system.resolvedLightFallback', { theme })
      : t('appearance.system.resolvedDarkFallback', { theme })
  }
  const theme = nameOf(resolved.themeId)
  return systemAppearance === 'light'
    ? t('appearance.system.resolvedLight', { theme })
    : t('appearance.system.resolvedDark', { theme })
}

/**
 * 主题、系统首选主题与密度控件。弹层与设置页共用同一实现，
 * 主键通过 `useId` 隔离，避免多实例时 radio 组互相干扰。
 */
export function AppearanceControls({ appearance, variant }: AppearanceControlsProps) {
  const uid = useId()
  const state = appearance.state
  const themes = state.themes.length > 0 ? state.themes : BUILTIN_THEMES
  const lightThemes = themes.filter((theme) => theme.appearance === 'light')
  const darkThemes = themes.filter((theme) => theme.appearance === 'dark')
  const themeGroupName = `pm-theme-${uid}`
  const densityGroupName = `pm-density-${uid}`
  const lightSelectId = `${uid}-preferred-light`
  const darkSelectId = `${uid}-preferred-dark`

  const nameOf = (id: string): string => {
    const fromCatalog = themes.find((theme) => theme.id === id)
    if (fromCatalog) return fromCatalog.name
    const builtin = BUILTIN_THEMES.find((theme) => theme.id === id)
    return builtin ? builtin.name : id
  }

  const resolvedText = buildResolvedText(appearance, nameOf)
  const isSystem = state.preference === 'system'
  const activeDescriptor = themes.find((theme) => theme.id === appearance.resolved.themeId)
  const themeWarnings = [
    ...state.warnings,
    ...(activeDescriptor?.warnings ?? []),
  ].filter((warning, index, all) => all.indexOf(warning) === index)

  const renderThemeOption = (theme: ThemeDescriptor) => (
    <label key={theme.id} className="pm-appearance__option">
      <input
        type="radio"
        className="pm-radio"
        name={themeGroupName}
        value={theme.id}
        checked={state.preference === theme.id}
        onChange={() => {
          void appearance.update({ preference: theme.id })
        }}
      />
      <span
        className="pm-appearance__swatch"
        aria-hidden="true"
        data-theme-preview={theme.extends}
        data-preview-appearance={theme.appearance}
      />
      <span className="pm-appearance__optionBody">
        <span className="pm-appearance__optionName">
          {theme.name}
          {theme.source === 'plugin' ? (
            <span className="pm-badge" data-tone="neutral">
              {t('appearance.pluginBadge')}
            </span>
          ) : null}
        </span>
        <span className="pm-appearance__optionHint">{themeHint(theme)}</span>
      </span>
    </label>
  )

  return (
    <section
      className={`pm-appearance pm-appearance--${variant}`}
      aria-label={t('appearance.title')}
    >
      <header className="pm-appearance__header">
        <h2 className="pm-appearance__title">
          {variant === 'page' ? t('appearance.title') : t('appearance.popoverLabel')}
        </h2>
        <p className="pm-appearance__desc">{t('appearance.description')}</p>
      </header>

      <fieldset className="pm-appearance__group">
        <legend className="pm-appearance__legend">{t('appearance.modeLabel')}</legend>

        <div className="pm-appearance__options">
          <label className="pm-appearance__option">
            <input
              type="radio"
              className="pm-radio"
              name={themeGroupName}
              value="system"
              checked={state.preference === 'system'}
              onChange={() => {
                void appearance.update({ preference: 'system' })
              }}
            />
            <span
              className="pm-appearance__swatch pm-appearance__swatch--system"
              aria-hidden="true"
              data-theme-preview="system"
            />
            <span className="pm-appearance__optionBody">
              <span className="pm-appearance__optionName">{t('appearance.system.name')}</span>
              <span className="pm-appearance__optionHint">{t('appearance.system.hint')}</span>
            </span>
          </label>
        </div>

        <p className="pm-appearance__sectionLabel">{t('appearance.group.light')}</p>
        <div className="pm-appearance__options">{lightThemes.map(renderThemeOption)}</div>

        <p className="pm-appearance__sectionLabel">{t('appearance.group.dark')}</p>
        <div className="pm-appearance__options">{darkThemes.map(renderThemeOption)}</div>

        {isSystem ? (
          <div className="pm-appearance__system">
            <p className="pm-appearance__resolved" role="status">
              {resolvedText}
            </p>
            <div className="pm-appearance__selectRow">
              <div className="pm-appearance__field">
                <label className="pm-appearance__label" htmlFor={lightSelectId}>
                  {t('appearance.preferredLight')}
                </label>
                {lightThemes.length > 0 ? (
                  <select
                    id={lightSelectId}
                    className="pm-select"
                    value={state.preferredLightTheme}
                    onChange={(event) => {
                      void appearance.update({ preferredLightTheme: event.target.value as ThemeId })
                    }}
                  >
                    {lightThemes.map((theme) => (
                      <option key={theme.id} value={theme.id}>
                        {theme.name}
                      </option>
                    ))}
                  </select>
                ) : (
                  <p className="pm-appearance__hint">{t('appearance.preferredEmpty')}</p>
                )}
                <span className="pm-appearance__hint">{t('appearance.preferredLightHint')}</span>
              </div>
              <div className="pm-appearance__field">
                <label className="pm-appearance__label" htmlFor={darkSelectId}>
                  {t('appearance.preferredDark')}
                </label>
                {darkThemes.length > 0 ? (
                  <select
                    id={darkSelectId}
                    className="pm-select"
                    value={state.preferredDarkTheme}
                    onChange={(event) => {
                      void appearance.update({ preferredDarkTheme: event.target.value as ThemeId })
                    }}
                  >
                    {darkThemes.map((theme) => (
                      <option key={theme.id} value={theme.id}>
                        {theme.name}
                      </option>
                    ))}
                  </select>
                ) : (
                  <p className="pm-appearance__hint">{t('appearance.preferredEmpty')}</p>
                )}
                <span className="pm-appearance__hint">{t('appearance.preferredDarkHint')}</span>
              </div>
            </div>
          </div>
        ) : null}
      </fieldset>

      <fieldset className="pm-appearance__group">
        <legend className="pm-appearance__legend">{t('appearance.densityLabel')}</legend>
        <div className="pm-appearance__options pm-appearance__options--inline">
          {DENSITIES.map((density) => (
            <label key={density} className="pm-appearance__option pm-appearance__option--density">
              <input
                type="radio"
                className="pm-radio"
                name={densityGroupName}
                value={density}
                checked={state.density === density}
                onChange={() => {
                  void appearance.update({ density })
                }}
              />
              <span className="pm-appearance__optionBody">
                <span className="pm-appearance__optionName">{t(`appearance.density.${density}`)}</span>
                <span className="pm-appearance__optionHint">{t(`appearance.density.${density}Hint`)}</span>
              </span>
            </label>
          ))}
        </div>
      </fieldset>

      {appearance.resolved.fallbackApplied ? (
        <p className="pm-appearance__warning" role="status">
          {t('appearance.fallback', { theme: nameOf(appearance.resolved.baseTheme) })}
        </p>
      ) : null}
      {themeWarnings.map((warning) => (
        <p className="pm-appearance__warning" role="status" key={warning}>
          {t('appearance.pluginWarning', { message: warning })}
        </p>
      ))}
      {activeDescriptor?.contrast?.some((check) => !check.passesAa) ? (
        <p className="pm-appearance__warning" role="status">
          {t('appearance.contrastWarning')}
        </p>
      ) : null}

      <div className="pm-appearance__status" aria-live="polite">
        {appearance.status === 'loading' ? (
          <p className="pm-appearance__note" role="status">
            {t('appearance.loading')}
          </p>
        ) : null}
        {appearance.loadError ? (
          <p className="pm-appearance__warning" role="status">
            {t('appearance.loadWarning', { message: appearance.loadError })}
          </p>
        ) : null}
        {appearance.saveError ? (
          <p className="pm-appearance__error" role="alert">
            {t('appearance.updateError', { message: appearance.saveError })}
          </p>
        ) : null}
        {appearance.canPersist ? (
          appearance.saving ? (
            <p className="pm-appearance__note" role="status">
              {t('appearance.saving')}
            </p>
          ) : appearance.saved ? (
            <p className="pm-appearance__saved" role="status">
              {t('appearance.saved')}
            </p>
          ) : null
        ) : (
          <p className="pm-appearance__note">{t('appearance.sessionOnly')}</p>
        )}
      </div>
    </section>
  )
}
