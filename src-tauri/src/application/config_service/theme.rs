use super::*;
#[derive(Default)]
pub(crate) struct EffectiveSettings {
    pub(crate) theme: Option<String>,
    pub(crate) preferred_light_theme: Option<String>,
    pub(crate) preferred_dark_theme: Option<String>,
    pub(crate) density: Option<String>,
    pub(crate) passthrough_scalars: Vec<(String, Value)>,
}

pub(crate) struct LocalAppearance {
    pub(crate) theme: String,
    pub(crate) preferred_light_theme: String,
    pub(crate) preferred_dark_theme: String,
    pub(crate) density: String,
}

pub(crate) fn normalize_legacy_theme(value: &mut Value) {
    let Some(settings) = value.get_mut("settings").and_then(Value::as_object_mut) else {
        return;
    };
    if let Some(Value::String(theme)) = settings.get_mut("theme") {
        *theme = match theme.as_str() {
            "follow-system" => "system".to_string(),
            "tokyo-night" => "cyberpunk-2077".to_string(),
            other => other.to_string(),
        };
    }
}


pub(crate) fn effective_settings(settings: &ParsedSettings) -> Result<EffectiveSettings, ConfigError> {
    Ok(effective_settings_with_fallbacks(settings)?.0)
}

pub(crate) fn effective_settings_with_fallbacks(
    settings: &ParsedSettings,
) -> Result<(EffectiveSettings, Vec<ConfigThemeFallback>), ConfigError> {
    let mut fallbacks = Vec::new();
    let mut resolve = |field: &str, requested: &Option<String>, fallback: &str, allow_system: bool| {
        requested.as_ref().map(|value| {
            if value.starts_with("plugin:") {
                fallbacks.push(ConfigThemeFallback {
                    field: field.to_string(),
                    requested: value.clone(),
                    applied: fallback.to_string(),
                });
                fallback.to_string()
            } else if value == "system" && allow_system
                || value == "notion-linear"
                || value == "cyberpunk-2077"
            {
                value.clone()
            } else {
                // Validation happens below through the schema, but keep an
                // explicit guard here for legacy conversions.
                value.clone()
            }
        })
    };
    let theme = resolve("theme", &settings.theme, "system", true);
    let preferred_light_theme = resolve(
        "preferredLightTheme",
        &settings.preferred_light_theme,
        DEFAULT_PREFERRED_LIGHT_THEME,
        false,
    );
    let preferred_dark_theme = resolve(
        "preferredDarkTheme",
        &settings.preferred_dark_theme,
        DEFAULT_PREFERRED_DARK_THEME,
        false,
    );
    for (field, value) in [
        ("theme", &theme),
        ("preferredLightTheme", &preferred_light_theme),
        ("preferredDarkTheme", &preferred_dark_theme),
    ] {
        if let Some(value) = value {
            let valid = match field {
                "theme" => matches!(
                    value.as_str(),
                    "system" | "notion-linear" | "cyberpunk-2077"
                ),
                _ => matches!(value.as_str(), "notion-linear" | "cyberpunk-2077"),
            };
            if !valid {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("settings.{field} value `{value}` is not supported"),
                ));
            }
        }
    }
    if let Some(density) = &settings.density {
        if !matches!(density.as_str(), "comfortable" | "compact") {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("settings.density value `{density}` is not supported"),
            ));
        }
    }
    Ok((
        EffectiveSettings {
            theme,
            preferred_light_theme,
            preferred_dark_theme,
            density: settings.density.clone(),
            passthrough_scalars: settings.passthrough_scalars.clone(),
        },
        fallbacks,
    ))
}

pub(crate) fn local_appearance(db: &Database) -> Result<LocalAppearance, ConfigError> {
        let mut values: HashMap<String, String> = HashMap::new();
        for row in db.read_json(
            "SELECT key, value_json FROM settings
             WHERE key IN ('theme', 'preferred_light_theme', 'preferred_dark_theme', 'density')",
            &[],
        )? {
            let key = row_text(&row, "key");
            if let Some(raw) = row.get("value_json").and_then(Value::as_str) {
                if let Ok(Value::String(value)) = serde_json::from_str::<Value>(raw) {
                    values.insert(key, value);
                }
            }
        }
        Ok(LocalAppearance {
            theme: values
                .remove("theme")
                .unwrap_or_else(|| DEFAULT_THEME.to_string()),
            preferred_light_theme: values
                .remove("preferred_light_theme")
                .unwrap_or_else(|| DEFAULT_PREFERRED_LIGHT_THEME.to_string()),
            preferred_dark_theme: values
                .remove("preferred_dark_theme")
                .unwrap_or_else(|| DEFAULT_PREFERRED_DARK_THEME.to_string()),
            density: values
                .remove("density")
                .unwrap_or_else(|| DEFAULT_DENSITY.to_string()),
        })
    }
