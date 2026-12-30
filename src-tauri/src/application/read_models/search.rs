//! Global shell search read model.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::activity::ActivityResolver;
use super::shared::{opt_text, text_or};
use super::{ReadModelError, ReadModels};

pub const DEFAULT_SEARCH_LIMIT: u32 = 20;
pub const MAX_SEARCH_LIMIT: u32 = 50;
pub const MAX_SEARCH_QUERY_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ShellSearchResult {
    pub id: String,
    /// `registration`, `pluginPage` or `activity` (model aliases and external
    /// callers are not persisted by the backend yet and are never fabricated).
    pub category: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ShellSearchResponse {
    pub query: String,
    pub results: Vec<ShellSearchResult>,
    pub truncated: bool,
}

impl ReadModels {
    pub fn search_shell(
        &self,
        query: &str,
        limit: Option<u32>,
    ) -> Result<ShellSearchResponse, ReadModelError> {
        let trimmed = query.trim();
        if trimmed.chars().count() > MAX_SEARCH_QUERY_CHARS {
            return Err(ReadModelError::validation(format!(
                "search query must be at most {MAX_SEARCH_QUERY_CHARS} characters"
            )));
        }
        if trimmed.is_empty() {
            return Ok(ShellSearchResponse {
                query: String::new(),
                results: Vec::new(),
                truncated: false,
            });
        }
        let limit = limit.unwrap_or(DEFAULT_SEARCH_LIMIT).clamp(1, MAX_SEARCH_LIMIT) as usize;
        let cap = (limit + 1) as i64;
        let pattern = like_pattern(trimmed);
        let mut results: Vec<ShellSearchResult> = Vec::new();

        let registration_rows = self.db.read_json(
            "SELECT id, kind, manifest_id, name
             FROM registered_scripts
             WHERE removed_at IS NULL
               AND (name LIKE ?1 ESCAPE '\\'
                    OR manifest_id LIKE ?1 ESCAPE '\\'
                    OR id LIKE ?1 ESCAPE '\\')
             ORDER BY name COLLATE NOCASE, id
             LIMIT ?2",
            &[&pattern, &cap],
        )?;
        for row in &registration_rows {
            let id = text_or(row, "id");
            let kind = text_or(row, "kind");
            let path = match kind.as_str() {
                "task" => format!("/tasks/{id}"),
                "service" => format!("/services/{id}"),
                "plugin" => format!("/plugins/{id}"),
                _ => continue,
            };
            let manifest_id = opt_text(row, "manifest_id");
            let title = opt_text(row, "name")
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| manifest_id.clone().unwrap_or_else(|| id.clone()));
            results.push(ShellSearchResult {
                id,
                category: "registration".to_string(),
                title,
                subtitle: manifest_id,
                path,
                icon: None,
                kind: Some(kind),
            });
        }

        // Plugin sidebar pages come from the stored plugin manifest's real
        // `contributions.sidebarPages` declarations (live registrations only).
        let plugin_rows = self.db.read_json(
            "SELECT id, manifest_id, name, manifest_json
             FROM registered_scripts
             WHERE removed_at IS NULL AND kind = 'plugin' AND manifest_json IS NOT NULL
             ORDER BY name COLLATE NOCASE, id",
            &[],
        )?;
        let needle = trimmed.to_lowercase();
        let mut plugin_pages: Vec<ShellSearchResult> = Vec::new();
        'plugins: for row in &plugin_rows {
            let registration_id = text_or(row, "id");
            let registration_name = opt_text(row, "name").unwrap_or_default();
            let manifest_id = opt_text(row, "manifest_id").unwrap_or_default();
            let Some(manifest) = opt_text(row, "manifest_json")
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            else {
                continue;
            };
            let Some(pages) = manifest
                .pointer("/contributions/sidebarPages")
                .and_then(Value::as_array)
            else {
                continue;
            };
            for page in pages {
                let Some(view_id) = page
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                else {
                    continue;
                };
                let title = page
                    .get("title")
                    .and_then(Value::as_str)
                    .or_else(|| page.get("label").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .unwrap_or(view_id);
                let matches = [
                    title.to_lowercase(),
                    view_id.to_lowercase(),
                    registration_name.to_lowercase(),
                    manifest_id.to_lowercase(),
                ]
                .iter()
                .any(|candidate| candidate.contains(&needle));
                if !matches {
                    continue;
                }
                let icon = page
                    .get("icon")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string);
                plugin_pages.push(ShellSearchResult {
                    id: format!("{registration_id}:{view_id}"),
                    category: "pluginPage".to_string(),
                    title: title.to_string(),
                    subtitle: Some(registration_name.clone()),
                    path: format!("/plugins/{registration_id}/{view_id}"),
                    icon,
                    kind: Some("plugin".to_string()),
                });
                if plugin_pages.len() > limit {
                    break 'plugins;
                }
            }
        }
        results.extend(plugin_pages);

        let activity_rows = self.db.read_json(
            "SELECT id, entity_type, entity_id, kind, message, payload_json, created_at
             FROM activities
             WHERE message LIKE ?1 ESCAPE '\\'
                OR kind LIKE ?1 ESCAPE '\\'
                OR entity_id LIKE ?1 ESCAPE '\\'
             ORDER BY id DESC
             LIMIT ?2",
            &[&pattern, &cap],
        )?;
        let mut resolver = ActivityResolver::new(&self.db)?;
        for row in &activity_rows {
            let item = resolver.map_row(row)?;
            let title = if item.message.trim().is_empty() {
                item.kind.clone()
            } else {
                item.message.clone()
            };
            results.push(ShellSearchResult {
                id: format!("activity:{}", item.id),
                category: "activity".to_string(),
                title,
                subtitle: if item.kind.trim().is_empty() {
                    None
                } else {
                    Some(item.kind.clone())
                },
                path: item
                    .navigate_to
                    .unwrap_or_else(|| "/activity".to_string()),
                icon: None,
                kind: None,
            });
        }

        let truncated = results.len() > limit;
        results.truncate(limit);
        Ok(ShellSearchResponse {
            query: trimmed.to_string(),
            results,
            truncated,
        })
    }
}

/// Escapes `%`, `_` and `\` so user search terms are matched literally inside
/// a `LIKE ? ESCAPE '\'` pattern.
fn like_pattern(query: &str) -> String {
    let mut pattern = String::with_capacity(query.len() + 2);
    pattern.push('%');
    for ch in query.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    pattern
}
