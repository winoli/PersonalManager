use super::*;
pub(crate) fn config_default_true() -> bool {
    true
}

pub(crate) fn config_default_empty_object() -> Value {
    json!({})
}

pub(crate) fn config_default_min_level() -> String {
    "info".to_string()
}

pub(crate) fn config_default_source_scope() -> String {
    "all".to_string()
}


#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportNotificationChannel {
    pub(crate) name: String,
    #[serde(rename = "type")]
    pub(crate) channel_type: String,
    #[serde(default = "config_default_true")]
    pub(crate) enabled: bool,
    #[serde(default = "config_default_empty_object")]
    pub(crate) params: Value,
    #[serde(default = "config_default_channel_timeout")]
    pub(crate) timeout_seconds: u32,
    #[serde(default = "config_default_channel_rate")]
    pub(crate) rate_limit_per_minute: u32,
    #[serde(default = "config_default_true")]
    pub(crate) follow_quiet_hours: bool,
    #[serde(default)]
    pub(crate) credentials_redacted: bool,
}

pub(crate) fn config_default_channel_timeout() -> u32 {
    DEFAULT_CHANNEL_TIMEOUT_SECONDS
}

pub(crate) fn config_default_channel_rate() -> u32 {
    DEFAULT_CHANNEL_RATE_LIMIT
}


#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportNotificationRoute {
    pub(crate) name: String,
    #[serde(default = "config_default_true")]
    pub(crate) enabled: bool,
    #[serde(default)]
    pub(crate) sort_order: i64,
    #[serde(default = "config_default_source_scope")]
    pub(crate) source_scope: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) source_registration_manifest_ids: Vec<String>,
    #[serde(default = "config_default_min_level")]
    pub(crate) min_level: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) event_types: Vec<String>,
    pub(crate) channel_names: Vec<String>,
}

pub(crate) fn local_quiet_hours(db: &Database) -> Result<QuietHours, ConfigError> {
        let rows = db.read_json(
            "SELECT value_json FROM settings WHERE key = 'quiet_hours'",
            &[],
        )?;
        let Some(raw) = rows
            .first()
            .and_then(|row| row.get("value_json"))
            .and_then(Value::as_str)
        else {
            return Ok(QuietHours::default());
        };
        serde_json::from_str::<QuietHours>(raw)
            .map_err(|error| ConfigError::storage(format!("invalid quiet_hours setting: {error}")))
    }

pub(crate) fn export_notification_channels(
    db: &Database,
) -> Result<Vec<ExportNotificationChannel>, ConfigError> {
        let rows = db.read_json(
            "SELECT id, name, channel_type, enabled, params_json, timeout_seconds,
                    rate_limit_per_minute, follow_quiet_hours, built_in, created_at
             FROM notification_channels
             ORDER BY built_in DESC, created_at, id",
            &[],
        )?;
        let mut channels = Vec::with_capacity(rows.len());
        for row in rows {
            let params = serde_json::from_str::<Value>(&row_text(&row, "params_json"))
                .map(|value| sanitize_export_params(&value))
                .unwrap_or_else(|_| json!({}));
            channels.push(ExportNotificationChannel {
                name: row_text(&row, "name"),
                channel_type: row_text(&row, "channel_type"),
                enabled: row_flag(&row, "enabled"),
                params,
                timeout_seconds: row_i64(&row, "timeout_seconds")
                    .unwrap_or(DEFAULT_CHANNEL_TIMEOUT_SECONDS as i64) as u32,
                rate_limit_per_minute: row_i64(&row, "rate_limit_per_minute")
                    .unwrap_or(DEFAULT_CHANNEL_RATE_LIMIT as i64) as u32,
                follow_quiet_hours: row_flag(&row, "follow_quiet_hours"),
                credentials_redacted: true,
            });
        }
        Ok(channels)
    }

pub(crate) fn export_notification_routes(
    db: &Database,
) -> Result<Vec<ExportNotificationRoute>, ConfigError> {
        let channel_names: HashMap<String, String> = db
            .read_json(
                "SELECT id, name FROM notification_channels ORDER BY created_at, id",
                &[],
            )?
            .into_iter()
            .map(|row| (row_text(&row, "id"), row_text(&row, "name")))
            .collect();
        let manifest_ids: HashMap<String, String> = db
            .read_json("SELECT id, manifest_id FROM registered_scripts", &[])?
            .into_iter()
            .map(|row| (row_text(&row, "id"), row_text(&row, "manifest_id")))
            .collect();
        let rows = db.read_json(
            "SELECT id, name, enabled, sort_order, source_scope,
                    source_registration_ids_json, min_level, target_channel_ids_json
             FROM notification_routes
             ORDER BY sort_order, created_at, id",
            &[],
        )?;
        let mut routes = Vec::with_capacity(rows.len());
        for row in rows {
            let target_ids: Vec<String> = serde_json::from_str::<Vec<String>>(
                &row_text(&row, "target_channel_ids_json"),
            )
            .unwrap_or_default();
            let channel_names: Vec<String> = target_ids
                .iter()
                .filter_map(|id| channel_names.get(id).cloned())
                .collect();
            if channel_names.is_empty() {
                continue;
            }
            let source_ids: Vec<String> = serde_json::from_str::<Vec<String>>(
                &row_text(&row, "source_registration_ids_json"),
            )
            .unwrap_or_default();
            let source_registration_manifest_ids: Vec<String> = source_ids
                .iter()
                .filter_map(|id| manifest_ids.get(id).cloned())
                .collect();
            routes.push(ExportNotificationRoute {
                name: row_text(&row, "name"),
                enabled: row_flag(&row, "enabled"),
                sort_order: row_i64(&row, "sort_order").unwrap_or(0),
                source_scope: row_text(&row, "source_scope"),
                source_registration_manifest_ids,
                min_level: row_text(&row, "min_level"),
                event_types: Vec::new(),
                channel_names,
            });
        }
        Ok(routes)
    }

pub(crate) fn parse_notification_channels(
    value: &Value,
) -> Result<Vec<ExportNotificationChannel>, ConfigError> {
    let mut channels: Vec<ExportNotificationChannel> =
        parse_module_value(value, "settings.notificationChannels")?;
    let mut seen_names = HashSet::new();
    let mut native_seen = false;
    for channel in &mut channels {
        channel.name = channel.name.trim().to_string();
        if channel.name.is_empty() || channel.name.chars().count() > MAX_CHANNEL_NAME_CHARS {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "settings.notificationChannels name must contain 1..={MAX_CHANNEL_NAME_CHARS} characters"
                ),
            ));
        }
        if !seen_names.insert(channel.name.clone()) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("duplicate notification channel name `{}`", channel.name),
            ));
        }
        if !channel.credentials_redacted {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification channel `{}` must be marked credentialsRedacted",
                    channel.name
                ),
            ));
        }
        let channel_type = ChannelType::parse(&channel.channel_type).ok_or_else(|| {
            ConfigError::validation(
                "invalid_export",
                format!(
                    "notification channel `{}` has unknown type `{}`",
                    channel.name, channel.channel_type
                ),
            )
        })?;
        if channel_type == ChannelType::WindowsNative {
            if native_seen {
                return Err(ConfigError::validation(
                    "invalid_export",
                    "only one windows_native notification channel is allowed",
                ));
            }
            native_seen = true;
        } else {
            channel.enabled = false;
        }
        if channel.params.is_null() {
            channel.params = json!({});
        }
        if !channel.params.is_object() {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification channel `{}` params must be an object",
                    channel.name
                ),
            ));
        }
        if !(1..=300).contains(&channel.timeout_seconds) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification channel `{}` timeoutSeconds must be within 1..=300",
                    channel.name
                ),
            ));
        }
        if !(1..=1000).contains(&channel.rate_limit_per_minute) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification channel `{}` rateLimitPerMinute must be within 1..=1000",
                    channel.name
                ),
            ));
        }
        validate_channel_params(channel_type, &channel.params).map_err(|error| {
            ConfigError::validation(
                "invalid_export",
                format!(
                    "notification channel `{}` params are invalid: {error}",
                    channel.name
                ),
            )
        })?;
    }
    Ok(channels)
}

pub(crate) fn parse_notification_routes(value: &Value) -> Result<Vec<ExportNotificationRoute>, ConfigError> {
    let mut routes: Vec<ExportNotificationRoute> =
        parse_module_value(value, "settings.notificationRoutes")?;
    let mut seen_names = HashSet::new();
    for route in &mut routes {
        route.name = route.name.trim().to_string();
        if route.name.is_empty() || route.name.chars().count() > MAX_ROUTE_NAME_CHARS {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification route name must contain 1..={MAX_ROUTE_NAME_CHARS} characters"
                ),
            ));
        }
        if !seen_names.insert(route.name.clone()) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("duplicate notification route name `{}`", route.name),
            ));
        }
        if !matches!(
            route.source_scope.as_str(),
            "all" | "tasks" | "services" | "gateway_system" | "registrations"
        ) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification route `{}` has invalid sourceScope `{}`",
                    route.name, route.source_scope
                ),
            ));
        }
        if !matches!(route.min_level.as_str(), "info" | "warning" | "error") {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification route `{}` has invalid minLevel `{}`",
                    route.name, route.min_level
                ),
            ));
        }
        let mut channel_names = Vec::new();
        for raw in &route.channel_names {
            let name = raw.trim();
            if name.is_empty() || name.chars().count() > MAX_CHANNEL_NAME_CHARS {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "notification route `{}` channelNames entries must contain 1..={MAX_CHANNEL_NAME_CHARS} characters",
                        route.name
                    ),
                ));
            }
            if !channel_names.iter().any(|existing| existing == name) {
                channel_names.push(name.to_string());
            }
        }
        if channel_names.is_empty() {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification route `{}` needs at least one target channel",
                    route.name
                ),
            ));
        }
        route.channel_names = channel_names;
        let mut source_manifest_ids = Vec::new();
        for raw in &route.source_registration_manifest_ids {
            let id = raw.trim();
            if !is_valid_manifest_id_text(id) {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "notification route `{}` has invalid manifestId `{raw}`",
                        route.name
                    ),
                ));
            }
            if !source_manifest_ids.iter().any(|existing| existing == id) {
                source_manifest_ids.push(id.to_string());
            }
        }
        if route.source_scope == "registrations" && source_manifest_ids.is_empty() {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification route `{}` registrations scope requires sourceRegistrationManifestIds",
                    route.name
                ),
            ));
        }
        route.source_registration_manifest_ids = source_manifest_ids;
    }
    Ok(routes)
}


pub(crate) fn apply_notification_channels_tx(
    tx: &Transaction<'_>,
    channels: &[ExportNotificationChannel],
    ts: &str,
) -> Result<(), ConfigError> {
    let existing: Vec<(String, String, String, bool, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id, name, channel_type, built_in, created_at
                 FROM notification_channels
                 ORDER BY built_in DESC, created_at, id",
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)? != 0,
                    row.get::<_, String>(4)?,
                ))
            })
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ConfigError::storage(error.to_string()))?
    };
    let mut matched = HashSet::new();
    for channel in channels {
        let is_native = channel.channel_type == "windows_native";
        let existing_row = if is_native {
            existing
                .iter()
                .find(|row| row.2 == "windows_native" && !matched.contains(&row.0))
        } else {
            existing
                .iter()
                .find(|row| row.1 == channel.name && !matched.contains(&row.0))
        };
        let params_json = channel.params.to_string();
        if let Some(row) = existing_row {
            matched.insert(row.0.clone());
            tx.execute(
                "UPDATE notification_channels
                 SET name = ?2, channel_type = ?3, enabled = ?4, params_json = ?5,
                     credential_ciphertext = NULL, timeout_seconds = ?6,
                     rate_limit_per_minute = ?7, follow_quiet_hours = ?8,
                     built_in = ?9, updated_at = ?10
                 WHERE id = ?1",
                params![
                    row.0,
                    channel.name,
                    channel.channel_type,
                    bool_i64(channel.enabled),
                    params_json,
                    channel.timeout_seconds as i64,
                    channel.rate_limit_per_minute as i64,
                    bool_i64(channel.follow_quiet_hours),
                    bool_i64(is_native),
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        } else {
            tx.execute(
                "INSERT INTO notification_channels
                     (id, name, channel_type, enabled, params_json, credential_ciphertext,
                      timeout_seconds, rate_limit_per_minute, follow_quiet_hours, built_in,
                      created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, ?8, ?9, ?10, ?10)",
                params![
                    uuid::Uuid::now_v7().to_string(),
                    channel.name,
                    channel.channel_type,
                    bool_i64(channel.enabled),
                    params_json,
                    channel.timeout_seconds as i64,
                    channel.rate_limit_per_minute as i64,
                    bool_i64(channel.follow_quiet_hours),
                    bool_i64(is_native),
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    for row in &existing {
        if !matched.contains(&row.0) && row.2 != "windows_native" && !row.3 {
            tx.execute(
                "DELETE FROM notification_channels WHERE id = ?1",
                params![row.0],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    Ok(())
}

pub(crate) fn apply_notification_routes_tx(
    tx: &Transaction<'_>,
    routes: &[ExportNotificationRoute],
    ts: &str,
) -> Result<(), ConfigError> {
    let channel_ids: HashMap<String, String> = {
        let mut stmt = tx
            .prepare(
                "SELECT id, name FROM notification_channels
                 ORDER BY built_in DESC, created_at, id",
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mut map = HashMap::new();
        for row in mapped {
            let (id, name) = row.map_err(|error| ConfigError::storage(error.to_string()))?;
            map.entry(name).or_insert(id);
        }
        map
    };
    let existing: Vec<(String, String, bool)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id, name, built_in FROM notification_routes
                 ORDER BY sort_order, created_at, id",
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)? != 0,
                ))
            })
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ConfigError::storage(error.to_string()))?
    };
    let mut matched = HashSet::new();
    for route in routes {
        let mut target_channel_ids = Vec::new();
        for name in &route.channel_names {
            let Some(id) = channel_ids.get(name) else {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "notification route `{}` references unknown channel `{name}`",
                        route.name
                    ),
                ));
            };
            if !target_channel_ids.iter().any(|existing| existing == id) {
                target_channel_ids.push(id.clone());
            }
        }
        let mut source_registration_ids = Vec::new();
        if route.source_scope == "registrations" {
            for manifest_id in &route.source_registration_manifest_ids {
                if let Some(id) = live_registration_id_tx(tx, manifest_id)? {
                    if !source_registration_ids.iter().any(|existing| existing == &id) {
                        source_registration_ids.push(id);
                    }
                }
            }
            if source_registration_ids.is_empty() {
                continue;
            }
        }
        let source_json = serde_json::to_string(&source_registration_ids)
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let target_json = serde_json::to_string(&target_channel_ids)
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let existing_row = existing
            .iter()
            .find(|row| row.1 == route.name && !matched.contains(&row.0));
        if let Some(row) = existing_row {
            matched.insert(row.0.clone());
            tx.execute(
                "UPDATE notification_routes
                 SET name = ?2, enabled = ?3, sort_order = ?4, source_scope = ?5,
                     source_registration_ids_json = ?6, min_level = ?7,
                     target_channel_ids_json = ?8, updated_at = ?9
                 WHERE id = ?1",
                params![
                    row.0,
                    route.name,
                    bool_i64(route.enabled),
                    route.sort_order,
                    route.source_scope,
                    source_json,
                    route.min_level,
                    target_json,
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        } else {
            tx.execute(
                "INSERT INTO notification_routes
                     (id, name, enabled, sort_order, source_scope,
                      source_registration_ids_json, min_level, target_channel_ids_json,
                      built_in, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, ?9)",
                params![
                    uuid::Uuid::now_v7().to_string(),
                    route.name,
                    bool_i64(route.enabled),
                    route.sort_order,
                    route.source_scope,
                    source_json,
                    route.min_level,
                    target_json,
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    for row in &existing {
        if !matched.contains(&row.0) && !row.2 {
            tx.execute("DELETE FROM notification_routes WHERE id = ?1", params![row.0])
                .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    Ok(())
}

/// Config-section codec for quiet hours, notification channels and routes.
pub(crate) struct NotificationsCodec;

impl ConfigSectionCodec for NotificationsCodec {
    fn section(&self) -> &'static str {
        "notifications"
    }

    fn keys(&self) -> &'static [&'static str] {
        &["quietHours", "notificationChannels", "notificationRoutes"]
    }

    fn export(&self, db: &Database) -> Result<Value, ConfigError> {
        let mut map = Map::new();
        map.insert(
            "quietHours".to_string(),
            serde_json::to_value(local_quiet_hours(db)?)
                .map_err(|error| ConfigError::storage(error.to_string()))?,
        );
        map.insert(
            "notificationChannels".to_string(),
            serde_json::to_value(export_notification_channels(db)?)
                .map_err(|error| ConfigError::storage(error.to_string()))?,
        );
        map.insert(
            "notificationRoutes".to_string(),
            serde_json::to_value(export_notification_routes(db)?)
                .map_err(|error| ConfigError::storage(error.to_string()))?,
        );
        Ok(Value::Object(map))
    }

    fn validate_and_diff(
        &self,
        db: &Database,
        incoming: &Value,
    ) -> Result<Vec<ConfigSettingChange>, ConfigError> {
        let mut changes = Vec::new();
        let Some(object) = incoming.as_object() else {
            return Err(ConfigError::validation(
                "invalid_export",
                "settings section must be an object",
            ));
        };
        if let Some(value) = object.get("quietHours").filter(|value| !value.is_null()) {
            let incoming_quiet: QuietHours = parse_module_value(value, "settings.quietHours")?;
            incoming_quiet.validate().map_err(|error| {
                ConfigError::validation(
                    "invalid_export",
                    format!("settings.quietHours is invalid: {error}"),
                )
            })?;
            let local = local_quiet_hours(db)?;
            push_setting_change(
                &mut changes,
                "quietHours",
                serde_json::to_value(&local)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
                Some(
                    serde_json::to_value(&incoming_quiet)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                ),
            );
        }
        if let Some(value) = object
            .get("notificationChannels")
            .filter(|value| !value.is_null())
        {
            let incoming_channels = parse_notification_channels(value)?;
            let local = export_notification_channels(db)?;
            push_setting_change(
                &mut changes,
                "notificationChannels",
                serde_json::to_value(&local)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
                Some(
                    serde_json::to_value(&incoming_channels)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                ),
            );
        }
        if let Some(value) = object
            .get("notificationRoutes")
            .filter(|value| !value.is_null())
        {
            let incoming_routes = parse_notification_routes(value)?;
            let local = export_notification_routes(db)?;
            push_setting_change(
                &mut changes,
                "notificationRoutes",
                serde_json::to_value(&local)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
                Some(
                    serde_json::to_value(&incoming_routes)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                ),
            );
        }
        Ok(changes)
    }

    fn apply(
        &self,
        tx: &Transaction<'_>,
        ctx: &SectionApplyContext<'_>,
    ) -> Result<(), ConfigError> {
        let Some(settings) = ctx.settings else {
            return Ok(());
        };
        if let Some(quiet) = &settings.quiet_hours {
            let encoded = serde_json::to_string(quiet)
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            upsert_setting_tx(tx, "quiet_hours", &encoded)?;
        }
        if let Some(channels) = &settings.notification_channels {
            apply_notification_channels_tx(tx, channels, ctx.ts)?;
        }
        if let Some(routes) = &settings.notification_routes {
            apply_notification_routes_tx(tx, routes, ctx.ts)?;
        }
        Ok(())
    }
}

