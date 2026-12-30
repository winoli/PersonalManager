use super::*;
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportTargetSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) manifest_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) kinds: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportAuthorizedTarget {
    pub(crate) slot_type: String,
    pub(crate) slot_id: String,
    pub(crate) target: ExportTargetSnapshot,
}

pub(crate) fn parse_slot_reference(raw: &str) -> Option<(&'static str, String)> {
    let (prefix, id) = raw.split_once(':')?;
    if id.is_empty() || id.len() > 64 {
        return None;
    }
    if !id
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return None;
    }
    let kind = match prefix {
        "sidebarPage" => "sidebarPage",
        "dashboardWidget" => "dashboardWidget",
        "detailTab" => "detailTab",
        "detailAction" => "detailAction",
        "theme" => "theme",
        _ => return None,
    };
    Some((kind, id.to_string()))
}

pub(crate) fn contribution_declared_ids(contributions: &ContributionsView, slot_kind: &str) -> Vec<String> {
    match slot_kind {
        "sidebarPage" => contributions
            .sidebar_pages
            .iter()
            .map(|slot| slot.id.clone())
            .collect(),
        "dashboardWidget" => contributions
            .dashboard_widgets
            .iter()
            .map(|slot| slot.id.clone())
            .collect(),
        "detailTab" => contributions
            .detail_tabs
            .iter()
            .map(|slot| slot.id.clone())
            .collect(),
        "detailAction" => contributions
            .detail_actions
            .iter()
            .map(|slot| slot.id.clone())
            .collect(),
        "theme" => contributions
            .themes
            .iter()
            .map(|theme| theme.id.clone())
            .collect(),
        _ => Vec::new(),
    }
}


#[derive(Debug, Clone, Default)]
pub(crate) struct PartialRegistrationColumns {
    pub(crate) permissions_json: Option<String>,
    pub(crate) enabled_slots_json: Option<String>,
    pub(crate) widget_order_json: Option<String>,
    pub(crate) authorized_targets_json: Option<String>,
    pub(crate) allowed_media_roots_json: Option<String>,
}


pub(crate) fn serialize_column<T: Serialize>(value: &T) -> Result<String, ConfigError> {
    serde_json::to_string(value)
        .map_err(|error| ConfigError::storage(format!("serialize registration column: {error}")))
}

pub(crate) fn desired_partial_columns(
    registration: &ParsedRegistration,
    manifest: &Manifest,
) -> Result<PartialRegistrationColumns, ConfigError> {
    let mut columns = PartialRegistrationColumns::default();
    if let Some(permissions) = &registration.granted_permissions {
        let ordered: Vec<String> = manifest
            .permissions
            .iter()
            .filter(|permission| permissions.iter().any(|entry| entry == *permission))
            .cloned()
            .collect();
        columns.permissions_json = Some(serialize_column(&ordered)?);
    }
    if let Some(slots) = &registration.enabled_slots {
        let contributions = ContributionsView::from_manifest(manifest);
        let mut enabled = EnabledSlots::default();
        for (slot_kind, prefix, map) in [
            (
                "sidebarPage",
                "sidebarPage",
                &mut enabled.sidebar_pages as &mut std::collections::BTreeMap<String, bool>,
            ),
            (
                "dashboardWidget",
                "dashboardWidget",
                &mut enabled.dashboard_widgets,
            ),
            ("detailTab", "detailTab", &mut enabled.detail_tabs),
            ("detailAction", "detailAction", &mut enabled.detail_actions),
            ("theme", "theme", &mut enabled.themes),
        ] {
            for id in contribution_declared_ids(&contributions, slot_kind) {
                let key = format!("{prefix}:{id}");
                map.insert(id, slots.iter().any(|slot| slot == &key));
            }
        }
        columns.enabled_slots_json = Some(serialize_column(&enabled)?);
    }
    if let Some(order) = &registration.widget_order {
        columns.widget_order_json = Some(serialize_column(order)?);
    }
    if let Some(targets) = &registration.authorized_targets {
        let converted: Vec<AuthorizedTarget> = targets
            .iter()
            .map(|target| {
                let mut manifest_ids =
                    target.target.manifest_ids.clone().unwrap_or_default();
                manifest_ids.sort();
                manifest_ids.dedup();
                let mut kinds = target.target.kinds.clone().unwrap_or_default();
                kinds.sort();
                kinds.dedup();
                AuthorizedTarget {
                    slot_id: target.slot_id.clone(),
                    manifest_ids,
                    kinds,
                }
            })
            .filter(|target| !target.manifest_ids.is_empty() || !target.kinds.is_empty())
            .collect();
        let mut converted = converted;
        converted.sort_by(|a, b| a.slot_id.cmp(&b.slot_id));
        columns.authorized_targets_json = Some(serialize_column(&converted)?);
    }
    if let Some(roots) = &registration.allowed_media_roots {
        columns.allowed_media_roots_json = Some(serialize_column(roots)?);
    }
    Ok(columns)
}

pub(crate) fn new_registration_columns(
    registration: &ParsedRegistration,
    manifest: &Manifest,
) -> Result<crate::application::plugins::InitialPluginColumns, ConfigError> {
    validate_registration_config(registration, manifest)?;
    let partial = desired_partial_columns(registration, manifest)?;
    let mut columns = initial_plugin_columns(manifest);
    if let Some(value) = partial.permissions_json {
        columns.permissions_json = Some(value);
    }
    if let Some(value) = partial.enabled_slots_json {
        columns.enabled_slots_json = Some(value);
    }
    if let Some(value) = partial.widget_order_json {
        columns.widget_order_json = Some(value);
    }
    if let Some(value) = partial.authorized_targets_json {
        columns.authorized_targets_json = Some(value);
    }
    if let Some(value) = partial.allowed_media_roots_json {
        columns.allowed_media_roots_json = Some(value);
    }
    Ok(columns)
}

pub(crate) fn flatten_enabled_slots(slots: &EnabledSlots) -> Vec<String> {
    let mut out = Vec::new();
    for (prefix, map) in [
        ("sidebarPage", &slots.sidebar_pages),
        ("dashboardWidget", &slots.dashboard_widgets),
        ("detailTab", &slots.detail_tabs),
        ("detailAction", &slots.detail_actions),
        ("theme", &slots.themes),
    ] {
        for (id, enabled) in map {
            if *enabled {
                out.push(format!("{prefix}:{id}"));
            }
        }
    }
    out
}

pub(crate) fn contributions_from_export_row(row: &Map<String, Value>) -> ContributionsView {
    if let Some(raw) = row
        .get("contributions_json")
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str::<ContributionsView>(raw).ok())
    {
        return raw;
    }
    if let Some(raw) = row.get("manifest_json").and_then(Value::as_str) {
        if let Ok(manifest) = parse_manifest_bytes(raw.as_bytes()) {
            return ContributionsView::from_manifest(&manifest);
        }
    }
    ContributionsView::default()
}

pub(crate) fn export_authorized_target(
    contributions: &ContributionsView,
    target: AuthorizedTarget,
) -> Option<ExportAuthorizedTarget> {
    let slot_type = if contributions
        .detail_tabs
        .iter()
        .any(|slot| slot.id == target.slot_id)
    {
        "detailTab"
    } else if contributions
        .detail_actions
        .iter()
        .any(|slot| slot.id == target.slot_id)
    {
        "detailAction"
    } else {
        return None;
    };
    let manifest_ids = if target.manifest_ids.is_empty() {
        None
    } else {
        Some(target.manifest_ids)
    };
    let kinds = if target.kinds.is_empty() {
        None
    } else {
        Some(target.kinds)
    };
    if manifest_ids.is_none() && kinds.is_none() {
        return None;
    }
    Some(ExportAuthorizedTarget {
        slot_type: slot_type.to_string(),
        slot_id: target.slot_id,
        target: ExportTargetSnapshot {
            manifest_ids,
            kinds,
        },
    })
}

pub(crate) fn normalize_export_path(raw: &str) -> String {
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    if stripped.len() >= 3 && stripped.as_bytes()[1] == b':' {
        stripped.to_string()
    } else {
        raw.to_string()
    }
}

pub(crate) fn export_plugin_and_ai_fields(
    db: &Database,
    row: &Map<String, Value>,
    registration_id: &str,
    entry: &mut Map<String, Value>,
) -> Result<(), ConfigError> {
        if let Some(raw) = row.get("permissions_json").and_then(Value::as_str) {
            if let Ok(permissions) = serde_json::from_str::<Vec<String>>(raw) {
                entry.insert("grantedPermissions".to_string(), json!(permissions));
            }
        }
        if let Some(raw) = row.get("enabled_slots_json").and_then(Value::as_str) {
            if let Ok(slots) = serde_json::from_str::<EnabledSlots>(raw) {
                entry.insert("enabledSlots".to_string(), json!(flatten_enabled_slots(&slots)));
            }
        }
        if let Some(raw) = row.get("widget_order_json").and_then(Value::as_str) {
            if let Ok(order) = serde_json::from_str::<Vec<String>>(raw) {
                entry.insert("widgetOrder".to_string(), json!(order));
            }
        }
        if let Some(raw) = row
            .get("authorized_targets_json")
            .and_then(Value::as_str)
        {
            if let Ok(targets) = serde_json::from_str::<Vec<AuthorizedTarget>>(raw) {
                let contributions = contributions_from_export_row(row);
                let exported: Vec<ExportAuthorizedTarget> = targets
                    .into_iter()
                    .filter_map(|target| export_authorized_target(&contributions, target))
                    .collect();
                entry.insert(
                    "authorizedTargets".to_string(),
                    serde_json::to_value(exported)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                );
            }
        }
        if let Some(raw) = row
            .get("allowed_media_roots_json")
            .and_then(Value::as_str)
        {
            if let Ok(roots) = serde_json::from_str::<Vec<String>>(raw) {
                let normalized: Vec<String> = roots
                    .into_iter()
                    .map(|root| normalize_export_path(&root))
                    .filter(|root| validate_local_drive_absolute_path(root).is_ok())
                    .collect();
                entry.insert("allowedMediaRoots".to_string(), json!(normalized));
            }
        }
        if let Some(policy) = export_ai_policy(db, registration_id)? {
            entry.insert(
                "aiPolicy".to_string(),
                serde_json::to_value(policy)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
            );
        }
        let grants = export_registration_grants(db, registration_id)?;
        entry.insert(
            "grants".to_string(),
            serde_json::to_value(grants).map_err(|error| ConfigError::storage(error.to_string()))?,
        );
        Ok(())
    }

pub(crate) fn apply_partial_columns_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
    partial: &PartialRegistrationColumns,
    ts: &str,
) -> Result<(), ConfigError> {
    if let Some(value) = &partial.permissions_json {
        tx.execute(
            "UPDATE registered_scripts
             SET permissions_json = ?1,
                 authorization_revision = authorization_revision + 1,
                 updated_at = ?2
             WHERE id = ?3",
            params![value, ts, registration_id],
        )
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    }
    if let Some(value) = &partial.enabled_slots_json {
        tx.execute(
            "UPDATE registered_scripts SET enabled_slots_json = ?1, updated_at = ?2 WHERE id = ?3",
            params![value, ts, registration_id],
        )
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    }
    if let Some(value) = &partial.widget_order_json {
        tx.execute(
            "UPDATE registered_scripts SET widget_order_json = ?1, updated_at = ?2 WHERE id = ?3",
            params![value, ts, registration_id],
        )
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    }
    if let Some(value) = &partial.authorized_targets_json {
        tx.execute(
            "UPDATE registered_scripts
             SET authorized_targets_json = ?1,
                 authorization_revision = authorization_revision + 1,
                 updated_at = ?2
             WHERE id = ?3",
            params![value, ts, registration_id],
        )
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    }
    if let Some(value) = &partial.allowed_media_roots_json {
        tx.execute(
            "UPDATE registered_scripts
             SET allowed_media_roots_json = ?1,
                 authorization_revision = authorization_revision + 1,
                 updated_at = ?2
             WHERE id = ?3",
            params![value, ts, registration_id],
        )
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    }
    Ok(())
}

/// Config-section codec for plugin binding fields (slots, permissions,
/// authorized targets, media roots) and the per-registration grant matrix.
pub(crate) struct PluginsCodec;

impl ConfigSectionCodec for PluginsCodec {
    fn section(&self) -> &'static str {
        "plugins"
    }

    fn keys(&self) -> &'static [&'static str] {
        &[]
    }

    fn export(&self, db: &Database) -> Result<Value, ConfigError> {
        let rows = db.read_json(
            "SELECT id, manifest_json, contributions_json, permissions_json,
                    enabled_slots_json, widget_order_json, authorized_targets_json,
                    allowed_media_roots_json
             FROM registered_scripts
             WHERE removed_at IS NULL
             ORDER BY created_at, id",
            &[],
        )?;
        let mut by_id = Map::new();
        for row in &rows {
            let id = row_text(row, "id");
            let mut fields = Map::new();
            export_plugin_and_ai_fields(db, row, &id, &mut fields)?;
            by_id.insert(id, Value::Object(fields));
        }
        Ok(Value::Object(by_id))
    }

    fn validate_and_diff(
        &self,
        _db: &Database,
        _incoming: &Value,
    ) -> Result<Vec<ConfigSettingChange>, ConfigError> {
        // Plugin bindings live on registration entries and are validated per
        // item in `parse_registration`/`validate_registration_config` instead
        // of contributing a settings-level diff.
        Ok(Vec::new())
    }

    fn apply(
        &self,
        tx: &Transaction<'_>,
        ctx: &SectionApplyContext<'_>,
    ) -> Result<(), ConfigError> {
        for write in ctx.planned {
            let target = match write {
                PlannedWrite::Skip => None,
                PlannedWrite::Add { registration, .. }
                | PlannedWrite::RelocateNew { registration, .. } => {
                    live_registration_id_tx(tx, &registration.manifest_id)?
                        .map(|id| (id, registration))
                }
                PlannedWrite::UpdatePolicy {
                    registration_id,
                    registration,
                    ..
                }
                | PlannedWrite::RelocateExisting {
                    registration_id,
                    registration,
                    ..
                } => Some((registration_id.clone(), registration)),
            };
            if let Some((target_id, registration)) = target {
                if let Some(grants) = &registration.grants {
                    replace_registration_grants_tx(tx, &target_id, grants, ctx.ts)?;
                }
            }
        }
        Ok(())
    }
}
