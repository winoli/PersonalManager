use super::rows::row_text;
use super::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn resolve_theme_path(package_dir: &Path, file: &str) -> Result<PathBuf, String> {
    let relative = Path::new(file);
    if relative.is_absolute() || file.contains(':') {
        return Err(format!(
            "theme file `{file}` must be a package-relative path"
        ));
    }
    let candidate = package_dir.join(relative);
    let canonical = fs::canonicalize(&candidate)
        .map_err(|error| format!("cannot resolve theme file `{file}`: {error}"))?;
    let root = fs::canonicalize(package_dir)
        .map_err(|error| format!("cannot resolve package directory: {error}"))?;
    if !canonical.starts_with(&root) {
        return Err(format!("theme file `{file}` escapes the package directory"));
    }
    Ok(canonical)
}

// ---------------------------------------------------------------------------
// Plugin theme documents and WCAG diagnostics
// ---------------------------------------------------------------------------

const THEME_COLOR_KEYS: [&str; 56] = [
    "bg.canvas",
    "bg.sidebar",
    "bg.surface",
    "bg.surfaceHover",
    "bg.elevated",
    "bg.input",
    "bg.log",
    "border.subtle",
    "border.default",
    "border.strong",
    "border.control",
    "text.primary",
    "text.secondary",
    "text.muted",
    "text.disabled",
    "accent.primary",
    "accent.hover",
    "accent.pressed",
    "accent.foreground",
    "accent.soft",
    "selection",
    "focus.ringInner",
    "focus.ringOuter",
    "focus.ring",
    "focus.inputGlow",
    "status.running",
    "status.running.text",
    "status.running.soft",
    "status.ready",
    "status.ready.text",
    "status.ready.soft",
    "status.success",
    "status.success.text",
    "status.success.soft",
    "status.waiting",
    "status.waiting.text",
    "status.waiting.soft",
    "status.warning",
    "status.warning.text",
    "status.warning.soft",
    "status.stopping",
    "status.stopping.text",
    "status.stopping.soft",
    "status.error",
    "status.error.text",
    "status.error.soft",
    "status.unavailable",
    "status.unavailable.text",
    "status.unavailable.soft",
    "status.info",
    "status.info.text",
    "status.info.soft",
    "log.stdout",
    "log.stderr",
    "log.timestamp",
    "log.protocol",
];

fn is_valid_theme_color_key(key: &str) -> bool {
    if THEME_COLOR_KEYS.contains(&key) {
        return true;
    }
    // Remaining documented log/status token families permitted by doc/03 搂27.5.
    let log_keys = [
        "log.warning",
        "log.rowHover",
        "log.rowCurrent",
        "log.searchHit",
    ];
    if log_keys.contains(&key) {
        return true;
    }
    for state in [
        "running",
        "ready",
        "success",
        "waiting",
        "warning",
        "stopping",
        "error",
        "unavailable",
        "info",
    ] {
        for suffix in ["", ".text", ".soft"] {
            if key == format!("status.{state}{suffix}") {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ThemeContrastCheck {
    pub foreground: String,
    pub background: String,
    pub ratio: String,
    pub passes_aa: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct ThemeDiagnostics {
    pub warnings: Vec<String>,
    pub contrast: Vec<ThemeContrastCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ValidatedTheme {
    pub spec: ThemeSpecView,
    pub colors: BTreeMap<String, String>,
    pub shadows: BTreeMap<String, String>,
    pub decorations: BTreeMap<String, Value>,
    pub diagnostics: ThemeDiagnostics,
}

pub(super) fn parse_theme_document(
    spec: &ThemeSpecView,
    value: &Value,
) -> Result<ValidatedTheme, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "theme document must be a JSON object".to_string())?;
    let schema_version = object
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .ok_or_else(|| "theme schemaVersion must be the integer 1".to_string())?;
    if schema_version != 1 {
        return Err("theme schemaVersion must be 1".to_string());
    }
    if object.get("name").and_then(Value::as_str) != Some(spec.name.as_str()) {
        return Err("theme name must match the manifest declaration".to_string());
    }
    if object.get("appearance").and_then(Value::as_str) != Some(spec.appearance.as_str()) {
        return Err("theme appearance must match the manifest declaration".to_string());
    }
    if object.get("extends").and_then(Value::as_str) != Some(spec.extends.as_str()) {
        return Err("theme extends must match the manifest declaration".to_string());
    }
    let colors_object = object
        .get("colors")
        .and_then(Value::as_object)
        .ok_or_else(|| "theme colors must be an object".to_string())?;
    let mut warnings = Vec::new();
    let mut colors = BTreeMap::new();
    for (key, value) in colors_object {
        let Some(raw) = value.as_str() else {
            return Err(format!("theme color `{key}` must be a string"));
        };
        if !is_valid_theme_color_key(key) {
            warnings.push(format!("unknown theme color key `{key}` ignored"));
            continue;
        }
        validate_color_literal(raw).map_err(|message| format!("theme color `{key}`: {message}"))?;
        colors.insert(key.clone(), raw.trim().to_string());
    }
    let mut shadows = BTreeMap::new();
    if let Some(shadow_value) = object.get("shadows") {
        let shadow_object = shadow_value
            .as_object()
            .ok_or_else(|| "theme shadows must be an object".to_string())?;
        for (key, value) in shadow_object {
            if !["popover", "dialog", "buttonSecondary"].contains(&key.as_str()) {
                warnings.push(format!("unknown theme shadow key `{key}` ignored"));
                continue;
            }
            let raw = value
                .as_str()
                .ok_or_else(|| format!("theme shadow `{key}` must be a string"))?;
            validate_shadow(raw).map_err(|message| format!("theme shadow `{key}`: {message}"))?;
            shadows.insert(key.clone(), raw.trim().to_string());
        }
    }
    let mut decorations = BTreeMap::new();
    if let Some(decoration_value) = object.get("decorations") {
        let decoration_object = decoration_value
            .as_object()
            .ok_or_else(|| "theme decorations must be an object".to_string())?;
        let mut log_font_size: Option<u64> = None;
        for (key, value) in decoration_object {
            match key.as_str() {
                "sidebarActiveIndicator" => match value.as_str() {
                    Some("bar") | Some("pill") => {
                        decorations.insert(key.clone(), value.clone());
                    }
                    _ => {
                        return Err(
                            "theme decorations.sidebarActiveIndicator must be `bar` or `pill`"
                                .to_string(),
                        )
                    }
                },
                "focusStyle" => {
                    match value.as_str() {
                        Some("dual-ring") | Some("outline-glow") => {
                            decorations.insert(key.clone(), value.clone());
                        }
                        _ => return Err(
                            "theme decorations.focusStyle must be `dual-ring` or `outline-glow`"
                                .to_string(),
                        ),
                    }
                }
                "logFontSize" => {
                    let Some(size) = value.as_u64() else {
                        return Err("theme decorations.logFontSize must be an integer".to_string());
                    };
                    if !(12..=16).contains(&size) {
                        return Err(
                            "theme decorations.logFontSize must be within 12..=16".to_string()
                        );
                    }
                    log_font_size = Some(size);
                    decorations.insert(key.clone(), value.clone());
                }
                "logLineHeight" => {
                    let Some(height) = value.as_u64() else {
                        return Err(
                            "theme decorations.logLineHeight must be an integer".to_string()
                        );
                    };
                    if !(18..=26).contains(&height) {
                        return Err(
                            "theme decorations.logLineHeight must be within 18..=26".to_string()
                        );
                    }
                    decorations.insert(key.clone(), value.clone());
                }
                _ => warnings.push(format!("unknown theme decoration key `{key}` ignored")),
            }
        }
        if let (Some(size), Some(height)) = (
            log_font_size,
            decorations.get("logLineHeight").and_then(Value::as_u64),
        ) {
            if height < size + 4 {
                return Err(
                    "theme decorations.logLineHeight must be >= logFontSize + 4".to_string()
                );
            }
        }
    }
    let diagnostics = diagnostics_for_theme(spec, &colors, warnings);
    Ok(ValidatedTheme {
        spec: spec.clone(),
        colors,
        shadows,
        decorations,
        diagnostics,
    })
}

fn validate_color_literal(raw: &str) -> Result<(), String> {
    let value = raw.trim();
    if let Some(hex) = value.strip_prefix('#') {
        if !matches!(hex.len(), 3 | 4 | 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid hex color literal".to_string());
        }
        return Ok(());
    }
    let lower = value.to_ascii_lowercase();
    let body = if let Some(rest) = lower.strip_prefix("rgba(") {
        rest.strip_suffix(')')
            .ok_or_else(|| "unterminated rgba()".to_string())?
    } else if let Some(rest) = lower.strip_prefix("rgb(") {
        rest.strip_suffix(')')
            .ok_or_else(|| "unterminated rgb()".to_string())?
    } else {
        return Err("color must be #RGB/#RRGGBB/#RRGGBBAA/rgb()/rgba()".to_string());
    };
    let parts: Vec<&str> = body.split(',').map(str::trim).collect();
    if lower.starts_with("rgb(") && parts.len() != 3
        || lower.starts_with("rgba(") && parts.len() != 4
    {
        return Err("wrong rgb()/rgba() argument count".to_string());
    }
    for (index, part) in parts.iter().enumerate() {
        let value: f64 = part
            .parse()
            .map_err(|_| "rgb() arguments must be numeric".to_string())?;
        if index < 3 {
            if !(0.0..=255.0).contains(&value) {
                return Err("rgb() channels must be within 0..=255".to_string());
            }
        } else if !(0.0..=1.0).contains(&value) {
            return Err("rgba() alpha must be within 0..=1".to_string());
        }
    }
    Ok(())
}

fn validate_shadow(raw: &str) -> Result<(), String> {
    let value = raw.trim();
    if value == "none" {
        return Ok(());
    }
    if value.is_empty() || value.len() > 256 {
        return Err("box-shadow must be 1..=256 characters".to_string());
    }
    let lower = value.to_ascii_lowercase();
    for forbidden in ["url(", "@", ";", "{", "}", "expression(", "javascript:"] {
        if lower.contains(forbidden) {
            return Err(format!("box-shadow contains forbidden `{forbidden}`"));
        }
    }
    let mut depth = 0i32;
    for ch in value.chars() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return Err("unbalanced parentheses in box-shadow".to_string());
                }
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err("unbalanced parentheses in box-shadow".to_string());
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || " ,.#%()-+".contains(c))
    {
        return Err("box-shadow contains unsupported characters".to_string());
    }
    Ok(())
}

// Built-in baseline token maps are read from the shipped theme CSS at compile
// time so the offline theme catalog never needs runtime source files.
fn css_token_map(css: &str) -> BTreeMap<String, String> {
    let mut tokens = BTreeMap::new();
    for line in css.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("--") else {
            continue;
        };
        let Some((name, value)) = rest.split_once(':') else {
            continue;
        };
        let value = value.trim().trim_end_matches(';').trim();
        if name.is_empty() || value.is_empty() {
            continue;
        }
        tokens.insert(name.to_string(), value.to_string());
    }
    // Resolve simple var(--x) indirections within the same sheet.
    for _ in 0..4 {
        let snapshot = tokens.clone();
        for value in tokens.values_mut() {
            if let Some(inner) = value
                .trim()
                .strip_prefix("var(")
                .and_then(|v| v.strip_suffix(')'))
            {
                if let Some(resolved) = snapshot.get(inner.trim()) {
                    *value = resolved.clone();
                }
            }
        }
    }
    tokens
}

fn builtin_tokens(base: &str) -> Option<BTreeMap<String, String>> {
    match base {
        "cyberpunk-2077" => Some(css_token_map(include_str!(
            "../../../../src/styles/cyberpunk-2077.css"
        ))),
        "notion-linear" => Some(css_token_map(include_str!(
            "../../../../src/styles/notion-linear.css"
        ))),
        _ => None,
    }
}

fn theme_color_css_var(key: &str) -> String {
    let mut out = String::from("--");
    for ch in key.chars() {
        match ch {
            '.' => out.push('-'),
            c if c.is_ascii_uppercase() => {
                out.push('-');
                out.push(c.to_ascii_lowercase());
            }
            c => out.push(c),
        }
    }
    out
}

fn resolve_theme_tokens(
    spec: &ThemeSpecView,
    colors: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut tokens = builtin_tokens(&spec.extends).unwrap_or_default();
    for (key, value) in colors {
        tokens.insert(theme_color_css_var(key), value.clone());
    }
    tokens
}

fn parse_css_color(raw: &str) -> Option<(f64, f64, f64)> {
    let value = raw.trim();
    if let Some(hex) = value.strip_prefix('#') {
        let expanded = match hex.len() {
            3 => hex.chars().flat_map(|c| [c, c]).collect::<String>(),
            4 => hex.chars().take(3).flat_map(|c| [c, c]).collect::<String>(),
            6 | 8 => hex.chars().take(6).collect::<String>(),
            _ => return None,
        };
        if expanded.len() != 6 {
            return None;
        }
        let r = u8::from_str_radix(&expanded[0..2], 16).ok()? as f64;
        let g = u8::from_str_radix(&expanded[2..4], 16).ok()? as f64;
        let b = u8::from_str_radix(&expanded[4..6], 16).ok()? as f64;
        return Some((r, g, b));
    }
    let lower = value.to_ascii_lowercase();
    let body = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<f64> = body
        .split(',')
        .map(|part| part.trim().parse::<f64>())
        .collect::<Result<_, _>>()
        .ok()?;
    if parts.len() < 3 {
        return None;
    }
    Some((parts[0], parts[1], parts[2]))
}

fn relative_luminance(rgb: (f64, f64, f64)) -> f64 {
    fn channel(value: f64) -> f64 {
        let s = value / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(rgb.0) + 0.7152 * channel(rgb.1) + 0.0722 * channel(rgb.2)
}

fn contrast_ratio(foreground: &str, background: &str) -> Option<f64> {
    let fg = relative_luminance(parse_css_color(foreground)?);
    let bg = relative_luminance(parse_css_color(background)?);
    let (lighter, darker) = if fg >= bg { (fg, bg) } else { (bg, fg) };
    Some((lighter + 0.05) / (darker + 0.05))
}

fn diagnostics_for_theme(
    spec: &ThemeSpecView,
    colors: &BTreeMap<String, String>,
    mut warnings: Vec<String>,
) -> ThemeDiagnostics {
    let tokens = resolve_theme_tokens(spec, colors);
    let mut pairs: Vec<(String, String)> = vec![
        ("--text-primary".to_string(), "--bg-canvas".to_string()),
        ("--text-primary".to_string(), "--bg-surface".to_string()),
        (
            "--accent-foreground".to_string(),
            "--accent-primary".to_string(),
        ),
        ("--log-stdout".to_string(), "--bg-log".to_string()),
    ];
    for state in [
        "running",
        "ready",
        "success",
        "waiting",
        "warning",
        "stopping",
        "error",
        "unavailable",
        "info",
    ] {
        pairs.push((format!("--status-{state}-text"), "--bg-surface".to_string()));
    }
    let mut contrast = Vec::new();
    for (fg_var, bg_var) in pairs {
        let Some(fg) = tokens.get(&fg_var) else {
            continue;
        };
        let Some(bg) = tokens.get(&bg_var) else {
            continue;
        };
        if let Some(ratio) = contrast_ratio(fg, bg) {
            let passes = ratio >= 4.5;
            if !passes {
                warnings.push(format!(
                    "contrast check {fg_var}/{bg_var} is {:.2}:1 (< 4.5:1 WCAG AA)",
                    ratio
                ));
            }
            contrast.push(ThemeContrastCheck {
                foreground: fg_var,
                background: bg_var,
                ratio: format!("{ratio:.2}"),
                passes_aa: passes,
            });
        }
    }
    ThemeDiagnostics { warnings, contrast }
}

impl<'a> PluginHostService<'a> {
    pub fn theme_catalog(&self) -> Result<PluginThemeCatalog, PluginError> {
        let mut themes = Vec::new();
        let mut warnings = Vec::new();
        for (id, name, appearance) in [
            ("cyberpunk-2077", "Cyberpunk 2077", "dark"),
            ("notion-linear", "Notion / Linear", "light"),
        ] {
            let tokens = builtin_tokens(id).unwrap_or_default();
            let contrast = builtin_diagnostics(id, &tokens, &mut warnings);
            themes.push(ThemeCatalogEntry {
                id: id.to_string(),
                name: name.to_string(),
                appearance: appearance.to_string(),
                extends: None,
                source: "builtin".to_string(),
                plugin_registration_id: None,
                plugin_manifest_id: None,
                tokens,
                warnings: Vec::new(),
                contrast,
            });
        }
        let rows = self
            .db
            .read_json(
                "SELECT id, path, manifest_id, name, manifest_json, contributions_json,
                        enabled_slots_json, permissions_json
                 FROM registered_scripts
                 WHERE removed_at IS NULL AND kind = 'plugin'
                   AND contributions_json IS NOT NULL
                 ORDER BY name COLLATE NOCASE, id",
                &[],
            )
            .map_err(PluginError::storage)?;
        for row in rows {
            let registration_id = row_text(&row, "id");
            let package_path = PathBuf::from(row_text(&row, "path"));
            let manifest_id = row_text(&row, "manifest_id");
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
            let _permissions: Vec<String> = row
                .get("permissions_json")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            for spec in &contributions.themes {
                let global_id = format!("plugin:{manifest_id}:{}", spec.id);
                if !enabled.is_enabled(PluginSlotKind::Themes, &spec.id) {
                    warnings.push(format!("theme `{global_id}` is disabled"));
                    continue;
                }
                let spec_view = ThemeSpecView {
                    id: spec.id.clone(),
                    name: spec.name.clone(),
                    appearance: spec.appearance.clone(),
                    extends: spec.extends.clone(),
                    file: spec.file.clone(),
                };
                let parsed = resolve_theme_path(&package_path, &spec.file).and_then(|path| {
                    let text = fs::read_to_string(&path)
                        .map_err(|error| format!("cannot read theme `{}`: {error}", spec.id))?;
                    let value: Value = serde_json::from_str(&text).map_err(|error| {
                        format!("theme `{}` is not strict JSON: {error}", spec.id)
                    })?;
                    parse_theme_document(&spec_view, &value)
                });
                match parsed {
                    Ok(validated) => {
                        themes.push(ThemeCatalogEntry {
                            id: global_id,
                            name: spec.name.clone(),
                            appearance: spec.appearance.clone(),
                            extends: Some(spec.extends.clone()),
                            source: "plugin".to_string(),
                            plugin_registration_id: Some(registration_id.clone()),
                            plugin_manifest_id: Some(manifest_id.clone()),
                            tokens: resolve_theme_tokens(&spec_view, &validated.colors),
                            warnings: validated.diagnostics.warnings,
                            contrast: validated.diagnostics.contrast,
                        });
                    }
                    Err(message) => {
                        warnings.push(format!("theme `{global_id}` unavailable: {message}"));
                    }
                }
            }
        }
        Ok(PluginThemeCatalog { themes, warnings })
    }
}

fn builtin_diagnostics(
    base: &str,
    tokens: &BTreeMap<String, String>,
    warnings: &mut Vec<String>,
) -> Vec<ThemeContrastCheck> {
    let pairs = [
        ("--text-primary", "--bg-canvas"),
        ("--text-primary", "--bg-surface"),
        ("--accent-foreground", "--accent-primary"),
        ("--log-stdout", "--bg-log"),
    ];
    let mut checks = Vec::new();
    for (fg_var, bg_var) in pairs {
        let (Some(fg), Some(bg)) = (tokens.get(fg_var), tokens.get(bg_var)) else {
            continue;
        };
        if let Some(ratio) = contrast_ratio(fg, bg) {
            let passes = ratio >= 4.5;
            if !passes {
                warnings.push(format!(
                    "built-in theme {base} contrast {fg_var}/{bg_var} is {ratio:.2}:1"
                ));
            }
            checks.push(ThemeContrastCheck {
                foreground: fg_var.to_string(),
                background: bg_var.to_string(),
                ratio: format!("{ratio:.2}"),
                passes_aa: passes,
            });
        }
    }
    checks
}
