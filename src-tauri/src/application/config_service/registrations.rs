use super::*;
#[derive(Debug, Clone)]
pub(crate) struct ParsedRegistration {
    pub(crate) index: usize,
    pub(crate) manifest_id: String,
    pub(crate) directory: String,
    pub(crate) display_name: String,
    pub(crate) kind: ScriptKind,
    pub(crate) schedule: Option<(ScheduleSpec, bool)>,
    pub(crate) scheduled_inputs: Option<Map<String, Value>>,
    pub(crate) task_policy: Option<TaskPolicy>,
    pub(crate) service_policy: Option<ServicePolicy>,
    pub(crate) ai_policy: Option<ExportAiPolicy>,
    pub(crate) widget_order: Option<Vec<String>>,
    pub(crate) enabled_slots: Option<Vec<String>>,
    pub(crate) granted_permissions: Option<Vec<String>>,
    pub(crate) authorized_targets: Option<Vec<ExportAuthorizedTarget>>,
    pub(crate) allowed_media_roots: Option<Vec<String>>,
    pub(crate) grants: Option<Vec<ExportGrant>>,
}

#[derive(Debug, Clone)]
pub(crate) struct LocalRegistration {
    pub(crate) id: String,
    pub(crate) path: String,
    pub(crate) kind: String,
    pub(crate) protocol_version: Option<i64>,
    pub(crate) package_generation: i64,
    pub(crate) trusted: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct PackageData {
    pub(crate) canonical_path: String,
    pub(crate) version: String,
    pub(crate) kind: ScriptKind,
    pub(crate) protocol_major: i64,
    pub(crate) manifest_json: String,
    pub(crate) manifest: Manifest,
    pub(crate) package_fingerprint: String,
    pub(crate) negotiation_summary: String,
}

impl PackageData {
    pub(crate) fn from_preview(preview: &RegistrationPreview) -> Result<Self, ConfigError> {
        let protocol_major = preview
            .protocol_version
            .split('.')
            .next()
            .and_then(|value| value.parse::<i64>().ok())
            .ok_or_else(|| {
                ConfigError::validation(
                    "invalid_package",
                    format!("invalid protocol version `{}`", preview.protocol_version),
                )
            })?;
        let negotiation_summary = json!({
            "core": preview.negotiated_core,
            "capabilities": preview.capabilities,
            "missingOptional": preview.missing_optional,
        })
        .to_string();
        let manifest = parse_manifest_bytes(preview.manifest_json.as_bytes()).map_err(|error| {
            ConfigError::storage(format!("invalid package manifest snapshot: {}", error.message))
        })?;
        Ok(Self {
            canonical_path: preview.canonical_path.clone(),
            version: preview.version.clone(),
            kind: preview.kind,
            protocol_major,
            manifest_json: preview.manifest_json.clone(),
            manifest,
            package_fingerprint: preview.package_fingerprint.clone(),
            negotiation_summary,
        })
    }
}


pub(crate) enum PlannedWrite {
    Skip,
    Add {
        package: PackageData,
        registration: ParsedRegistration,
        auto_start: bool,
    },
    UpdatePolicy {
        registration_id: String,
        manifest_json: String,
        registration: ParsedRegistration,
        auto_start: bool,
    },
    RelocateExisting {
        registration_id: String,
        package_generation: i64,
        package: PackageData,
        registration: ParsedRegistration,
        auto_start: bool,
    },
    RelocateNew {
        package: PackageData,
        registration: ParsedRegistration,
        auto_start: bool,
    },
}

pub(crate) fn parse_registrations(
    normalized: &Value,
    version: i64,
) -> Result<Vec<ParsedRegistration>, ConfigError> {
    let Some(entries) = normalized.get("registrations").and_then(Value::as_array) else {
        return Err(ConfigError::validation(
            "invalid_export",
            "registrations must be an array",
        ));
    };
    let mut seen_manifest_ids = HashSet::new();
    let mut parsed = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let item = parse_registration(index, entry, version)?;
        if !seen_manifest_ids.insert(item.manifest_id.clone()) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "duplicate manifestId `{}` in registrations",
                    item.manifest_id
                ),
            ));
        }
        parsed.push(item);
    }
    Ok(parsed)
}


pub(crate) fn parse_registration(
    index: usize,
    entry: &Value,
    version: i64,
) -> Result<ParsedRegistration, ConfigError> {
    let field = |name: &str| -> Result<String, ConfigError> {
        entry
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}].{name} must be a string"),
                )
            })
    };
    let manifest_id = field("manifestId")?;
    let directory = field("directory")?;
    let display_name = field("displayName")?;
    let kind_raw = field("kind")?;
    let kind = match kind_raw.as_str() {
        "task" => ScriptKind::Task,
        "service" => ScriptKind::Service,
        "plugin" => ScriptKind::Plugin,
        _ => {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("registrations[{index}].kind `{kind_raw}` is invalid"),
            ))
        }
    };
    if version == 2 && kind == ScriptKind::Plugin {
        return Err(ConfigError::validation(
            "invalid_export",
            format!("registrations[{index}].kind `plugin` requires formatVersion 3"),
        ));
    }
    validate_local_drive_absolute_path(&directory).map_err(|error| {
        ConfigError::validation(
            "invalid_directory",
            format!("registrations[{index}].directory is invalid: {error}"),
        )
    })?;

    let task_policy = match entry.get("taskPolicy") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            serde_json::from_value::<TaskPolicy>(value.clone()).map_err(|error| {
                ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}].taskPolicy is invalid: {error}"),
                )
            })?,
        ),
    };
    let service_policy = match entry.get("servicePolicy") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let raw = serde_json::from_value::<ConfigServicePolicy>(value.clone()).map_err(|error| {
                ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}].servicePolicy is invalid: {error}"),
                )
            })?;
            Some(raw.to_policy())
        }
    };
    let enabled_schedule = match entry.get("enabledSchedule") {
        Some(Value::Bool(value)) => Some(*value),
        None | Some(Value::Null) => None,
        Some(_) => {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("registrations[{index}].enabledSchedule must be a boolean"),
            ))
        }
    };
    let schedule_spec = match entry.get("schedule") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_schedule(index, value)?),
    };
    let scheduled_inputs = match entry.get("scheduledInputs") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => {
            for (key, value) in map {
                if key.is_empty() {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!("registrations[{index}].scheduledInputs keys must not be empty"),
                    ));
                }
                if !matches!(
                    value,
                    Value::String(_) | Value::Number(_) | Value::Bool(_)
                ) {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!(
                            "registrations[{index}].scheduledInputs.{key} must be a string, number or boolean"
                        ),
                    ));
                }
            }
            Some(map.clone())
        }
        Some(_) => {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("registrations[{index}].scheduledInputs must be an object"),
            ))
        }
    };
    let ai_policy = match entry.get("aiPolicy") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let mut policy: ExportAiPolicy =
                parse_module_value(value, &format!("registrations[{index}].aiPolicy"))?;
            validate_ai_policy(&mut policy, &format!("registrations[{index}].aiPolicy"))?;
            Some(policy)
        }
    };
    let widget_order = match entry.get("widgetOrder") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_module_value::<Vec<String>>(
            value,
            &format!("registrations[{index}].widgetOrder"),
        )?),
    };
    let enabled_slots = match entry.get("enabledSlots") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_module_value::<Vec<String>>(
            value,
            &format!("registrations[{index}].enabledSlots"),
        )?),
    };
    let granted_permissions = match entry.get("grantedPermissions") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_module_value::<Vec<String>>(
            value,
            &format!("registrations[{index}].grantedPermissions"),
        )?),
    };
    let authorized_targets = match entry.get("authorizedTargets") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let targets: Vec<ExportAuthorizedTarget> = parse_module_value(
                value,
                &format!("registrations[{index}].authorizedTargets"),
            )?;
            for target in &targets {
                if !matches!(target.slot_type.as_str(), "detailTab" | "detailAction") {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!(
                            "registrations[{index}].authorizedTargets slotType `{}` is invalid",
                            target.slot_type
                        ),
                    ));
                }
                let manifest_ids = target.target.manifest_ids.as_deref().unwrap_or(&[]);
                let kinds = target.target.kinds.as_deref().unwrap_or(&[]);
                if manifest_ids.is_empty() && kinds.is_empty() {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!(
                            "registrations[{index}].authorizedTargets target for `{}` must not be empty",
                            target.slot_id
                        ),
                    ));
                }
            }
            Some(targets)
        }
    };
    let allowed_media_roots = match entry.get("allowedMediaRoots") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let raw_roots: Vec<String> = parse_module_value(
                value,
                &format!("registrations[{index}].allowedMediaRoots"),
            )?;
            let mut roots: Vec<String> = Vec::new();
            for raw in raw_roots {
                let trimmed = raw.trim().to_string();
                validate_local_drive_absolute_path(&trimmed).map_err(|error| {
                    ConfigError::validation(
                        "invalid_export",
                        format!(
                            "registrations[{index}].allowedMediaRoots entry `{trimmed}` is invalid: {error}"
                        ),
                    )
                })?;
                if !roots.iter().any(|existing| existing == &trimmed) {
                    roots.push(trimmed);
                }
            }
            Some(roots)
        }
    };
    let grants = match entry.get("grants") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let grants: Vec<ExportGrant> =
                parse_module_value(value, &format!("registrations[{index}].grants"))?;
            let mut seen = HashSet::new();
            for grant in &grants {
                let key = match grant.principal_type.as_str() {
                    "external_caller" => {
                        let Some(name) = grant
                            .external_caller_name
                            .as_deref()
                            .map(str::trim)
                            .filter(|name| !name.is_empty())
                        else {
                            return Err(ConfigError::validation(
                                "invalid_export",
                                format!(
                                    "registrations[{index}].grants external_caller requires externalCallerName"
                                ),
                            ));
                        };
                        if grant.principal_manifest_id.is_some() {
                            return Err(ConfigError::validation(
                                "invalid_export",
                                format!(
                                    "registrations[{index}].grants external_caller must not carry principalManifestId"
                                ),
                            ));
                        }
                        ("external_caller".to_string(), name.to_string())
                    }
                    "plugin" => {
                        let Some(manifest_id) = grant.principal_manifest_id.as_deref() else {
                            return Err(ConfigError::validation(
                                "invalid_export",
                                format!(
                                    "registrations[{index}].grants plugin requires principalManifestId"
                                ),
                            ));
                        };
                        if !is_valid_manifest_id_text(manifest_id) {
                            return Err(ConfigError::validation(
                                "invalid_export",
                                format!(
                                    "registrations[{index}].grants principalManifestId `{manifest_id}` is invalid"
                                ),
                            ));
                        }
                        if grant.external_caller_name.is_some() {
                            return Err(ConfigError::validation(
                                "invalid_export",
                                format!(
                                    "registrations[{index}].grants plugin must not carry externalCallerName"
                                ),
                            ));
                        }
                        ("plugin".to_string(), manifest_id.to_string())
                    }
                    other => {
                        return Err(ConfigError::validation(
                            "invalid_export",
                            format!(
                                "registrations[{index}].grants principalType `{other}` is invalid"
                            ),
                        ))
                    }
                };
                if !seen.insert(key) {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!("registrations[{index}].grants contains duplicate principal"),
                    ));
                }
            }
            Some(grants)
        }
    };

    let (task_policy, service_policy) = match kind {
        ScriptKind::Task => {
            if service_policy.is_some() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}] task must not carry servicePolicy"),
                ));
            }
            if scheduled_inputs.is_some() && schedule_spec.is_none() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "registrations[{index}] scheduledInputs requires a schedule"
                    ),
                ));
            }
            let policy = task_policy.unwrap_or_default();
            policy.validate().map_err(|message| {
                ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}].taskPolicy is invalid: {message}"),
                )
            })?;
            (Some(policy), None)
        }
        ScriptKind::Service => {
            if task_policy.is_some() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}] service must not carry taskPolicy"),
                ));
            }
            if schedule_spec.is_some() || enabled_schedule.is_some() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}] service must not carry a schedule"),
                ));
            }
            if scheduled_inputs.is_some() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}] service must not carry scheduledInputs"),
                ));
            }
            let policy = service_policy.unwrap_or_default();
            policy.validate().map_err(|message| {
                ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}].servicePolicy is invalid: {message}"),
                )
            })?;
            (None, Some(policy))
        }
        ScriptKind::Plugin => {
            if task_policy.is_some() || service_policy.is_some() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}] plugin must not carry task/service policies"),
                ));
            }
            if schedule_spec.is_some() || enabled_schedule.is_some() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}] plugin must not carry a schedule"),
                ));
            }
            if scheduled_inputs.is_some() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}] plugin must not carry scheduledInputs"),
                ));
            }
            (None, None)
        }
    };

    Ok(ParsedRegistration {
        index,
        manifest_id,
        directory,
        display_name,
        kind,
        schedule: schedule_spec.map(|spec| (spec, enabled_schedule.unwrap_or(true))),
        scheduled_inputs,
        task_policy,
        service_policy,
        ai_policy,
        widget_order,
        enabled_slots,
        granted_permissions,
        authorized_targets,
        allowed_media_roots,
        grants,
    })
}


pub(crate) fn parse_schedule(index: usize, value: &Value) -> Result<ScheduleSpec, ConfigError> {
    let schedule_error =
        |message: String| ConfigError::validation("invalid_export", format!("registrations[{index}].schedule: {message}"));
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| schedule_error("type is required".to_string()))?;
    let parse_time = |key: &str| -> Result<NaiveTime, ConfigError> {
        let raw = value
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| schedule_error(format!("{key} is required")))?;
        NaiveTime::parse_from_str(raw, "%H:%M")
            .or_else(|_| NaiveTime::parse_from_str(raw, "%H:%M:%S"))
            .map_err(|_| schedule_error(format!("{key} must be HH:MM")))
    };
    let time_zone = || -> Result<String, ConfigError> {
        value
            .get("timeZone")
            .and_then(Value::as_str)
            .filter(|zone| !zone.trim().is_empty())
            .map(str::to_string)
            .ok_or_else(|| schedule_error("timeZone is required".to_string()))
    };
    let spec = match kind {
        "daily" => ScheduleSpec::Daily {
            local_time: parse_time("time")?,
            time_zone: time_zone()?,
        },
        "weekly" => {
            let day = value
                .get("dayOfWeek")
                .and_then(Value::as_u64)
                .filter(|day| *day <= 7)
                .ok_or_else(|| schedule_error("dayOfWeek must be 0..=7".to_string()))?;
            let weekday = match day {
                0 | 7 => Weekday::Sun,
                1 => Weekday::Mon,
                2 => Weekday::Tue,
                3 => Weekday::Wed,
                4 => Weekday::Thu,
                5 => Weekday::Fri,
                6 => Weekday::Sat,
                _ => unreachable!(),
            };
            ScheduleSpec::Weekly {
                local_time: parse_time("time")?,
                weekday,
                time_zone: time_zone()?,
            }
        }
        "interval" => {
            let anchor_at = value
                .get("anchorAt")
                .and_then(Value::as_str)
                .ok_or_else(|| schedule_error("anchorAt is required".to_string()))?;
            let anchor = DateTime::parse_from_rfc3339(anchor_at)
                .map_err(|_| schedule_error("anchorAt must be RFC 3339".to_string()))?
                .with_timezone(&Utc);
            let period_secs = value
                .get("intervalSeconds")
                .and_then(Value::as_u64)
                .ok_or_else(|| schedule_error("intervalSeconds is required".to_string()))?;
            ScheduleSpec::Interval {
                anchor_at: anchor,
                period_secs,
            }
        }
        "cron" => ScheduleSpec::Cron {
            expression: value
                .get("expression")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| schedule_error("expression is required".to_string()))?,
            time_zone: time_zone()?,
        },
        other => return Err(schedule_error(format!("unsupported type `{other}`"))),
    };
    spec.validate().map_err(schedule_error)?;
    Ok(spec)
}

pub(crate) fn export_schedule(spec: &ScheduleSpec) -> Result<Value, ConfigError> {
    match spec {
        ScheduleSpec::Daily {
            local_time,
            time_zone,
        } => Ok(json!({
            "type": "daily",
            "timeZone": time_zone,
            "time": local_time.format("%H:%M").to_string(),
        })),
        ScheduleSpec::Weekly {
            local_time,
            weekday,
            time_zone,
        } => Ok(json!({
            "type": "weekly",
            "timeZone": time_zone,
            "time": local_time.format("%H:%M").to_string(),
            "dayOfWeek": weekday.num_days_from_sunday(),
        })),
        ScheduleSpec::Interval {
            anchor_at,
            period_secs,
        } => Ok(json!({
            "type": "interval",
            "anchorAt": anchor_at.to_rfc3339_opts(SecondsFormat::Millis, true),
            "intervalSeconds": period_secs,
        })),
        ScheduleSpec::Cron {
            expression,
            time_zone,
        } => Ok(json!({
            "type": "cron",
            "expression": expression,
            "timeZone": time_zone,
        })),
    }
}


pub(crate) fn validate_registration_config(
    registration: &ParsedRegistration,
    manifest: &Manifest,
) -> Result<(), ConfigError> {
    if let Some(inputs) = &registration.scheduled_inputs {
        let violations = preset_violations(manifest, inputs);
        if !violations.is_empty() {
            return Err(ConfigError::validation(
                "invalid_scheduled_inputs",
                violations.join("; "),
            ));
        }
    }
    if let Some(permissions) = &registration.granted_permissions {
        for permission in permissions {
            if !manifest.permissions.iter().any(|entry| entry == permission) {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "registrations[{}] grantedPermissions entry `{permission}` is not declared by the manifest",
                        registration.index
                    ),
                ));
            }
        }
    }
    let contributions = ContributionsView::from_manifest(manifest);
    if let Some(slots) = &registration.enabled_slots {
        for raw in slots {
            let Some((slot_kind, id)) = parse_slot_reference(raw) else {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "registrations[{}] enabledSlots entry `{raw}` is invalid",
                        registration.index
                    ),
                ));
            };
            if !contribution_declared_ids(&contributions, slot_kind).contains(&id) {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "registrations[{}] enabledSlots entry `{raw}` is not declared by the manifest",
                        registration.index
                    ),
                ));
            }
        }
    }
    if let Some(order) = &registration.widget_order {
        let declared: Vec<String> = contributions
            .dashboard_widgets
            .iter()
            .map(|slot| slot.id.clone())
            .collect();
        let unique: HashSet<&String> = order.iter().collect();
        if order.len() != declared.len()
            || unique.len() != order.len()
            || !declared.iter().all(|id| unique.contains(id))
        {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "registrations[{}] widgetOrder must be a permutation of the declared dashboardWidgets ids",
                    registration.index
                ),
            ));
        }
    }
    if let Some(targets) = &registration.authorized_targets {
        for target in targets {
            let slot = match target.slot_type.as_str() {
                "detailTab" => contributions
                    .detail_tabs
                    .iter()
                    .find(|slot| slot.id == target.slot_id),
                "detailAction" => contributions
                    .detail_actions
                    .iter()
                    .find(|slot| slot.id == target.slot_id),
                _ => None,
            }
            .ok_or_else(|| {
                ConfigError::validation(
                    "invalid_export",
                    format!(
                        "registrations[{}] authorizedTargets slot `{}` ({}) is not declared by the manifest",
                        registration.index, target.slot_id, target.slot_type
                    ),
                )
            })?;
            let declared = slot
                .target
                .as_ref()
                .filter(|declared| {
                    !declared.manifest_ids.is_empty() || !declared.kinds.is_empty()
                })
                .ok_or_else(|| {
                    ConfigError::validation(
                        "invalid_export",
                        format!(
                            "registrations[{}] authorizedTargets slot `{}` has no declared target",
                            registration.index, target.slot_id
                        ),
                    )
                })?;
            let manifest_ids = target.target.manifest_ids.as_deref().unwrap_or(&[]);
            let kinds = target.target.kinds.as_deref().unwrap_or(&[]);
            if manifest_ids.is_empty() && kinds.is_empty() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "registrations[{}] authorizedTargets target for `{}` must not be empty",
                        registration.index, target.slot_id
                    ),
                ));
            }
            for manifest_id in manifest_ids {
                if !declared.manifest_ids.contains(manifest_id) {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!(
                            "registrations[{}] authorizedTargets manifestId `{manifest_id}` exceeds the declared target for `{}`",
                            registration.index, target.slot_id
                        ),
                    ));
                }
            }
            for kind in kinds {
                if !declared.kinds.contains(kind) {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!(
                            "registrations[{}] authorizedTargets kind `{kind}` exceeds the declared target for `{}`",
                            registration.index, target.slot_id
                        ),
                    ));
                }
            }
        }
    }
    if let Some(roots) = &registration.allowed_media_roots {
        for root in roots {
            validate_local_drive_absolute_path(root).map_err(|error| {
                ConfigError::validation(
                    "invalid_export",
                    format!(
                        "registrations[{}] allowedMediaRoots entry `{root}` is invalid: {error}",
                        registration.index
                    ),
                )
            })?;
        }
    }
    Ok(())
}

/// Config-section codec for registration entries, schedules, task/service
/// policies and scheduled inputs.
pub(crate) struct RegistrationsCodec;

impl ConfigSectionCodec for RegistrationsCodec {
    fn section(&self) -> &'static str {
        "registrations"
    }

    fn keys(&self) -> &'static [&'static str] {
        &[]
    }

    fn export(&self, db: &Database) -> Result<Value, ConfigError> {
        Ok(Value::Array(export_registrations(db)?))
    }

    fn validate_and_diff(
        &self,
        _db: &Database,
        _incoming: &Value,
    ) -> Result<Vec<ConfigSettingChange>, ConfigError> {
        // Registration changes are previewed per item (`analyze_registration`)
        // and never contribute a settings-level diff.
        Ok(Vec::new())
    }

    fn apply(
        &self,
        tx: &Transaction<'_>,
        ctx: &SectionApplyContext<'_>,
    ) -> Result<(), ConfigError> {
        for write in ctx.planned {
            match write {
                PlannedWrite::Skip => {}
                PlannedWrite::Add {
                    package,
                    registration,
                    auto_start,
                }
                | PlannedWrite::RelocateNew {
                    package,
                    registration,
                    auto_start,
                } => {
                    insert_registration_tx(tx, package, registration, *auto_start, ctx.ts)?;
                }
                PlannedWrite::UpdatePolicy {
                    registration_id,
                    manifest_json,
                    registration,
                    auto_start,
                } => {
                    apply_policy_update_tx(
                        tx,
                        registration_id,
                        manifest_json,
                        registration,
                        *auto_start,
                        ctx.ts,
                    )?;
                }
                PlannedWrite::RelocateExisting {
                    registration_id,
                    package_generation,
                    package,
                    registration,
                    auto_start,
                } => {
                    relocate_existing_tx(
                        tx,
                        registration_id,
                        *package_generation,
                        package,
                        registration,
                        *auto_start,
                        ctx.ts,
                    )?;
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn export_registrations(db: &Database) -> Result<Vec<Value>, ConfigError> {
    let plugin_fields = match PluginsCodec.export(db)? {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let mut registrations = Vec::new();
    for row in db.read_json(
        "SELECT id, path, manifest_id, name, kind, auto_start, manifest_json,
                contributions_json, permissions_json, enabled_slots_json,
                widget_order_json, authorized_targets_json, allowed_media_roots_json
         FROM registered_scripts
         WHERE removed_at IS NULL
         ORDER BY created_at, id",
        &[],
    )? {
        let id = row_text(&row, "id");
        let kind = row_text(&row, "kind");
        let mut entry = Map::new();
        entry.insert(
            "manifestId".to_string(),
            Value::String(row_text(&row, "manifest_id")),
        );
        entry.insert(
            "directory".to_string(),
            Value::String(row_text(&row, "path")),
        );
        entry.insert(
            "displayName".to_string(),
            Value::String(row_text(&row, "name")),
        );
        entry.insert("kind".to_string(), Value::String(kind.clone()));

        if kind == "task" {
            let definitions = db.read_json(
                "SELECT id, timeout_seconds, max_retries, retry_interval_seconds,
                        stop_grace_seconds, overlap_policy, max_parallel_executions
                 FROM task_definitions
                 WHERE registration_id = ?1
                 ORDER BY created_at DESC, rowid DESC LIMIT 1",
                &[&id],
            )?;
            if let Some(definition) = definitions.first() {
                let task_id = row_text(definition, "id");
                entry.insert(
                    "taskPolicy".to_string(),
                    json!({
                        "timeoutSeconds": row_i64(definition, "timeout_seconds"),
                        "maxRetries": row_i64(definition, "max_retries").unwrap_or(0),
                        "retryIntervalSeconds": row_i64(definition, "retry_interval_seconds").unwrap_or(30),
                        "stopGraceSeconds": row_i64(definition, "stop_grace_seconds").unwrap_or(10),
                        "overlapPolicy": row_text(definition, "overlap_policy"),
                        "maxParallelExecutions": row_i64(definition, "max_parallel_executions").unwrap_or(4),
                    }),
                );
                let schedules = db.read_json(
                    "SELECT spec_json, enabled, scheduled_inputs_json
                     FROM schedules WHERE task_id = ?1 LIMIT 1",
                    &[&task_id],
                )?;
                if let Some(schedule) = schedules.first() {
                    let spec: ScheduleSpec =
                        serde_json::from_str(&row_text(schedule, "spec_json")).map_err(
                            |error| ConfigError::storage(format!("bad schedule spec: {error}")),
                        )?;
                    entry.insert(
                        "enabledSchedule".to_string(),
                        Value::Bool(row_flag(schedule, "enabled")),
                    );
                    entry.insert("schedule".to_string(), export_schedule(&spec)?);
                    if let Some(raw) = schedule
                        .get("scheduled_inputs_json")
                        .and_then(Value::as_str)
                        .filter(|raw| !raw.is_empty())
                    {
                        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) {
                            entry.insert(
                                "scheduledInputs".to_string(),
                                Value::Object(sanitize_scheduled_inputs(&map)),
                            );
                        }
                    }
                }
            }
        } else if kind == "service" {
            let definitions = db.read_json(
                "SELECT ready_timeout_seconds, max_restarts, auto_restart_enabled,
                        restart_backoff_seconds_json, stable_reset_seconds, stop_grace_seconds
                 FROM service_definitions
                 WHERE registration_id = ?1
                 ORDER BY created_at DESC, rowid DESC LIMIT 1",
                &[&id],
            )?;
            if let Some(definition) = definitions.first() {
                let backoff = serde_json::from_str::<Value>(&row_text(
                    definition,
                    "restart_backoff_seconds_json",
                ))
                .unwrap_or_else(|_| json!([5, 15, 30]));
                entry.insert(
                    "servicePolicy".to_string(),
                    json!({
                        "autoStart": row_flag(&row, "auto_start"),
                        "readyTimeoutSeconds": row_i64(definition, "ready_timeout_seconds").unwrap_or(60),
                        "maxRestarts": row_i64(definition, "max_restarts").unwrap_or(3),
                        "restartBackoffSeconds": backoff,
                        "stableResetSeconds": row_i64(definition, "stable_reset_seconds").unwrap_or(300),
                        "stopGraceSeconds": row_i64(definition, "stop_grace_seconds").unwrap_or(10),
                        "autoRestart": row_flag(definition, "auto_restart_enabled"),
                    }),
                );
            }
        }
        if let Some(Value::Object(fields)) = plugin_fields.get(&id) {
            for (key, value) in fields {
                entry.insert(key.clone(), value.clone());
            }
        }
        registrations.push(Value::Object(entry));
    }
    Ok(registrations)
}
