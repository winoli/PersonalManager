//! Appearance settings read/write models, including plugin theme validation.

use crate::application::plugins::{ContributionsView, EnabledSlots, PluginSlotKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::shared::{text_or, upsert_setting_tx};
use super::{ReadModelError, ReadModels};

pub const DEFAULT_THEME: &str = "system";
pub const DEFAULT_PREFERRED_LIGHT_THEME: &str = "notion-linear";
pub const DEFAULT_PREFERRED_DARK_THEME: &str = "cyberpunk-2077";
pub const DEFAULT_DENSITY: &str = "comfortable";

/// Built-in theme preferences accepted by `update_appearance_settings`.
/// Plugin themes (`plugin:<manifestId>:<themeId>`) are additionally accepted
/// when they resolve to an enabled theme of a live registered plugin.
pub const BUILT_IN_THEMES: [&str; 3] = ["system", "notion-linear", "cyberpunk-2077"];
/// Concrete built-in themes accepted for the light/dark preferred slots
/// (plugin themes are validated against their declared appearance).
pub const BUILT_IN_PREFERRED_THEMES: [&str; 2] = ["notion-linear", "cyberpunk-2077"];
pub const DENSITIES: [&str; 2] = ["comfortable", "compact"];

// ---------------------------------------------------------------------------
// Appearance settings
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AppearanceSettings {
    pub revision: i64,
    pub theme: String,
    pub preferred_light_theme: String,
    pub preferred_dark_theme: String,
    pub density: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateAppearanceSettingsRequest {
    pub theme: Option<String>,
    pub preferred_light_theme: Option<String>,
    pub preferred_dark_theme: Option<String>,
    pub density: Option<String>,
}

impl ReadModels {
    // -- Appearance settings ------------------------------------------------

    /// Resolves a selectable plugin theme (`plugin:<manifestId>:<themeId>`)
    /// from the same persisted source as `PluginHostService::theme_catalog`:
    /// live (`removed_at IS NULL`) plugin registrations whose contributions
    /// declare the theme and whose themes slot is enabled. Returns the theme's
    /// declared `appearance` (`light` / `dark`) when selectable; malformed,
    /// unknown, disabled, or archived themes yield `None`.
    fn selectable_plugin_theme_appearance(
        &self,
        theme_id: &str,
    ) -> Result<Option<String>, ReadModelError> {
        let Some((manifest_id, local_theme_id)) = split_plugin_theme_id(theme_id) else {
            return Ok(None);
        };
        let rows = self.db.read_json(
            "SELECT manifest_id, contributions_json, enabled_slots_json
             FROM registered_scripts
             WHERE removed_at IS NULL AND kind = 'plugin'
               AND contributions_json IS NOT NULL",
            &[],
        )?;
        for row in &rows {
            if text_or(row, "manifest_id") != manifest_id {
                continue;
            }
            let contributions: ContributionsView = row
                .get("contributions_json")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            let enabled: EnabledSlots = row
                .get("enabled_slots_json")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            let Some(theme) = contributions
                .themes
                .iter()
                .find(|theme| theme.id == local_theme_id)
            else {
                continue;
            };
            if enabled.is_enabled(PluginSlotKind::Themes, &theme.id) {
                return Ok(Some(theme.appearance.clone()));
            }
            return Ok(None);
        }
        Ok(None)
    }

    pub fn appearance_settings(&self) -> Result<AppearanceSettings, ReadModelError> {
        let revision = self.db.current_revision()?;
        let read_text = |key: &str, fallback: &str| -> Result<String, ReadModelError> {
            Ok(match self.read_setting(key)? {
                Some(Value::String(value)) => value,
                _ => fallback.to_string(),
            })
        };
        Ok(AppearanceSettings {
            revision,
            theme: read_text("theme", DEFAULT_THEME)?,
            preferred_light_theme: read_text(
                "preferred_light_theme",
                DEFAULT_PREFERRED_LIGHT_THEME,
            )?,
            preferred_dark_theme: read_text("preferred_dark_theme", DEFAULT_PREFERRED_DARK_THEME)?,
            density: read_text("density", DEFAULT_DENSITY)?,
        })
    }

    pub fn update_appearance_settings(
        &self,
        request: &UpdateAppearanceSettingsRequest,
    ) -> Result<AppearanceSettings, ReadModelError> {
        let mut updates: Vec<(&'static str, String)> = Vec::new();
        if let Some(theme) = &request.theme {
            if !BUILT_IN_THEMES.contains(&theme.as_str())
                && self.selectable_plugin_theme_appearance(theme)?.is_none()
            {
                return Err(ReadModelError::validation(format!(
                    "unsupported theme `{theme}`; expected system, notion-linear, cyberpunk-2077, or an enabled theme from a registered plugin"
                )));
            }
            updates.push(("theme", encode_setting_string(theme)));
        }
        if let Some(theme) = &request.preferred_light_theme {
            if !BUILT_IN_PREFERRED_THEMES.contains(&theme.as_str()) {
                match self.selectable_plugin_theme_appearance(theme)? {
                    Some(appearance) if appearance == "light" => {}
                    Some(appearance) => {
                        return Err(ReadModelError::validation(format!(
                            "unsupported preferredLightTheme `{theme}`; plugin theme appearance is `{appearance}`, expected `light`"
                        )))
                    }
                    None => {
                        return Err(ReadModelError::validation(format!(
                            "unsupported preferredLightTheme `{theme}`; expected notion-linear, cyberpunk-2077, or an enabled light theme from a registered plugin"
                        )))
                    }
                }
            }
            updates.push(("preferred_light_theme", encode_setting_string(theme)));
        }
        if let Some(theme) = &request.preferred_dark_theme {
            if !BUILT_IN_PREFERRED_THEMES.contains(&theme.as_str()) {
                match self.selectable_plugin_theme_appearance(theme)? {
                    Some(appearance) if appearance == "dark" => {}
                    Some(appearance) => {
                        return Err(ReadModelError::validation(format!(
                            "unsupported preferredDarkTheme `{theme}`; plugin theme appearance is `{appearance}`, expected `dark`"
                        )))
                    }
                    None => {
                        return Err(ReadModelError::validation(format!(
                            "unsupported preferredDarkTheme `{theme}`; expected notion-linear, cyberpunk-2077, or an enabled dark theme from a registered plugin"
                        )))
                    }
                }
            }
            updates.push(("preferred_dark_theme", encode_setting_string(theme)));
        }
        if let Some(density) = &request.density {
            if !DENSITIES.contains(&density.as_str()) {
                return Err(ReadModelError::validation(format!(
                    "unsupported density `{density}`; expected comfortable or compact"
                )));
            }
            updates.push(("density", encode_setting_string(density)));
        }
        if updates.is_empty() {
            return Err(ReadModelError::validation(
                "at least one appearance setting is required",
            ));
        }
        self.db.with_write_txn(|tx| {
            for (key, value_json) in &updates {
                upsert_setting_tx(tx, key, value_json)?;
            }
            Ok(())
        })?;
        self.appearance_settings()
    }
}

fn encode_setting_string(value: &str) -> String {
    Value::String(value.to_string()).to_string()
}

/// Splits `plugin:<manifestId>:<themeId>` into its two non-empty segments.
/// Both manifest and theme IDs are colon-free by manifest schema, so any
/// empty segment or extra separator is rejected as malformed.
fn split_plugin_theme_id(value: &str) -> Option<(&str, &str)> {
    let rest = value.strip_prefix("plugin:")?;
    let (manifest_id, theme_id) = rest.split_once(':')?;
    if manifest_id.is_empty() || theme_id.is_empty() || theme_id.contains(':') {
        return None;
    }
    Some((manifest_id, theme_id))
}
