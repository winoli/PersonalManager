use super::slots::initial_authorized_targets;
use super::themes::{parse_theme_document, resolve_theme_path};
use super::*;
use crate::protocol::event_parser::ScriptKind;
use crate::protocol::manifest_loader::Manifest;
use serde_json::Value;
use std::fs;
use std::path::Path;

// ---------------------------------------------------------------------------
// Initial columns for new registrations
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitialPluginColumns {
    pub contributions_json: Option<String>,
    pub permissions_json: Option<String>,
    pub enabled_slots_json: Option<String>,
    pub widget_order_json: Option<String>,
    pub authorized_targets_json: Option<String>,
    pub allowed_media_roots_json: Option<String>,
    pub dev_ui_url: Option<String>,
    pub action_concurrency_limit: Option<i64>,
    pub kv_version: i64,
}

/// Columns written by `RegistrationService::register` for every package kind.
/// Task/service packages without `contributions` keep NULL contribution JSON
/// so existing behavior is unchanged.
pub fn initial_plugin_columns(manifest: &Manifest) -> InitialPluginColumns {
    let contributions = ContributionsView::from_manifest(manifest);
    let has_contributions = manifest.contributions.is_some();
    let enabled = EnabledSlots::initial(&contributions);
    let widget_order: Vec<String> = contributions
        .dashboard_widgets
        .iter()
        .map(|slot| slot.id.clone())
        .collect();
    let targets = initial_authorized_targets(&contributions);
    let kv_version = if manifest
        .permissions
        .iter()
        .any(|permission| permission == "storage")
    {
        manifest.storage_version.map(i64::from).unwrap_or(1)
    } else {
        1
    };
    InitialPluginColumns {
        contributions_json: has_contributions
            .then(|| serde_json::to_string(&contributions).unwrap_or_else(|_| "{}".to_string())),
        permissions_json: Some(
            serde_json::to_string(&manifest.permissions).unwrap_or_else(|_| "[]".to_string()),
        ),
        enabled_slots_json: has_contributions
            .then(|| serde_json::to_string(&enabled).unwrap_or_else(|_| "{}".to_string())),
        widget_order_json: has_contributions
            .then(|| serde_json::to_string(&widget_order).unwrap_or_else(|_| "[]".to_string())),
        authorized_targets_json: has_contributions
            .then(|| serde_json::to_string(&targets).unwrap_or_else(|_| "[]".to_string())),
        allowed_media_roots_json: has_contributions.then(|| "[]".to_string()),
        dev_ui_url: None,
        action_concurrency_limit: None,
        kv_version,
    }
}

// ---------------------------------------------------------------------------
// Manifest extension validation (themes, permissions, slot references)
// ---------------------------------------------------------------------------

/// Extra validation beyond manifest schema/loader checks: permission names,
/// kind-specific action/slot rules, and strict offline theme document parsing.
pub fn validate_manifest_extensions(manifest: &Manifest, package_dir: &Path) -> Result<(), String> {
    for permission in &manifest.permissions {
        if !PLUGIN_PERMISSIONS.contains(&permission.as_str()) {
            return Err(format!("unknown permission `{permission}`"));
        }
    }
    if manifest.kind != ScriptKind::Plugin && !manifest.actions.is_empty() {
        return Err("actions are only allowed for kind: plugin".to_string());
    }
    if manifest.kind != ScriptKind::Plugin
        && manifest
            .permissions
            .iter()
            .any(|permission| permission == "actions" || permission == "storage")
    {
        return Err(
            "the `actions` and `storage` permissions are only allowed for kind: plugin".to_string(),
        );
    }
    if manifest.kind == ScriptKind::Plugin
        && manifest
            .contributions
            .as_ref()
            .is_some_and(|contributions| contributions.themes.len() > 8)
    {
        return Err("contributions.themes exceed 8 themes".to_string());
    }
    if let Some(contributions) = &manifest.contributions {
        for theme in &contributions.themes {
            let resolved = resolve_theme_path(package_dir, &theme.file)?;
            let bytes = fs::read(&resolved)
                .map_err(|error| format!("cannot read theme `{}`: {error}", theme.id))?;
            if bytes.len() > MAX_THEME_BYTES {
                return Err(format!("theme `{}` exceeds 128 KiB", theme.id));
            }
            if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
                return Err(format!("theme `{}` must be UTF-8 without BOM", theme.id));
            }
            let text = std::str::from_utf8(&bytes)
                .map_err(|error| format!("theme `{}` is not UTF-8: {error}", theme.id))?;
            let value: Value = serde_json::from_str(text)
                .map_err(|error| format!("theme `{}` is not strict JSON: {error}", theme.id))?;
            let spec = ThemeSpecView {
                id: theme.id.clone(),
                name: theme.name.clone(),
                appearance: theme.appearance.clone(),
                extends: theme.extends.clone(),
                file: theme.file.clone(),
            };
            parse_theme_document(&spec, &value)?;
        }
    }
    Ok(())
}
