use super::*;
impl<'a> ConfigService<'a> {
    pub(crate) fn build_preview(
        &self,
        content: &str,
        parsed: &ParsedConfig,
    ) -> Result<ConfigImportPreview, ConfigError> {
        let unsupported_modules = collect_unsupported_modules(parsed)?;
        let effective = effective_settings(&parsed.settings)?;
        let local = local_appearance(self.db)?;
        let mut settings_diff = Vec::new();
        push_setting_change(
            &mut settings_diff,
            "theme",
            Value::String(local.theme.clone()),
            effective.theme.clone().map(Value::String),
        );
        push_setting_change(
            &mut settings_diff,
            "preferredLightTheme",
            Value::String(local.preferred_light_theme.clone()),
            effective
                .preferred_light_theme
                .clone()
                .map(Value::String),
        );
        push_setting_change(
            &mut settings_diff,
            "preferredDarkTheme",
            Value::String(local.preferred_dark_theme.clone()),
            effective.preferred_dark_theme.clone().map(Value::String),
        );
        push_setting_change(
            &mut settings_diff,
            "density",
            Value::String(local.density.clone()),
            effective.density.clone().map(Value::String),
        );
        let (_, theme_fallbacks) = effective_settings_with_fallbacks(&parsed.settings)?;

        let local_channels = export_notification_channels(self.db)?;
        let local_providers = export_ai_providers(self.db)?;

        let mut incoming_modules = Map::new();
        if let Some(value) = &parsed.settings.quiet_hours {
            incoming_modules.insert(
                "quietHours".to_string(),
                serde_json::to_value(value)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
            );
        }
        if let Some(value) = &parsed.settings.gateway {
            incoming_modules.insert(
                "gateway".to_string(),
                serde_json::to_value(value)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
            );
        }
        if let Some(value) = &parsed.settings.notification_channels {
            incoming_modules.insert(
                "notificationChannels".to_string(),
                serde_json::to_value(value)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
            );
        }
        if let Some(value) = &parsed.settings.notification_routes {
            incoming_modules.insert(
                "notificationRoutes".to_string(),
                serde_json::to_value(value)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
            );
        }
        if let Some(value) = &parsed.settings.ai_providers {
            incoming_modules.insert(
                "aiProviders".to_string(),
                serde_json::to_value(value)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
            );
        }
        if let Some(value) = &parsed.settings.model_routes {
            incoming_modules.insert(
                "modelRoutes".to_string(),
                serde_json::to_value(value)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
            );
        }
        if let Some(value) = &parsed.settings.external_callers {
            incoming_modules.insert(
                "externalCallers".to_string(),
                serde_json::to_value(value)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
            );
        }
        let incoming_modules = Value::Object(incoming_modules);
        let mut module_changes = Vec::new();
        for codec in section_codecs() {
            if codec.keys().is_empty() {
                continue;
            }
            module_changes.extend(codec.validate_and_diff(self.db, &incoming_modules)?);
        }
        module_changes.sort_by_key(|change| {
            MODULE_SETTINGS_KEYS
                .iter()
                .position(|key| *key == change.field)
                .unwrap_or(usize::MAX)
        });
        settings_diff.extend(module_changes);

        // Semantic reference checks use the effective post-import collections.
        let effective_channel_names: HashSet<String> = match &parsed.settings.notification_channels {
            Some(channels) => channels.iter().map(|channel| channel.name.clone()).collect(),
            None => local_channels
                .iter()
                .map(|channel| channel.name.clone())
                .collect(),
        };
        if let Some(routes) = &parsed.settings.notification_routes {
            for route in routes {
                for channel_name in &route.channel_names {
                    if !effective_channel_names.contains(channel_name) {
                        return Err(ConfigError::validation(
                            "invalid_export",
                            format!(
                                "notification route `{}` references unknown channel `{channel_name}`",
                                route.name
                            ),
                        ));
                    }
                }
            }
        }
        let effective_provider_names: HashSet<String> = match &parsed.settings.ai_providers {
            Some(providers) => providers.iter().map(|provider| provider.name.clone()).collect(),
            None => local_providers
                .iter()
                .map(|provider| provider.name.clone())
                .collect(),
        };
        if let Some(routes) = &parsed.settings.model_routes {
            for route in routes {
                for target in &route.targets {
                    if !effective_provider_names.contains(&target.provider_name) {
                        return Err(ConfigError::validation(
                            "invalid_export",
                            format!(
                                "model route `{}` references unknown provider `{}`",
                                route.alias, target.provider_name
                            ),
                        ));
                    }
                }
            }
        }

        let mut items = Vec::with_capacity(parsed.registrations.len());
        for registration in &parsed.registrations {
            items.push(self.analyze_registration(registration)?);
        }
        let preview_token = preview_token_for(
            content,
            &settings_diff,
            &theme_fallbacks,
            &items,
            &unsupported_modules,
        )?;
        Ok(ConfigImportPreview {
            format_version: parsed.format_version,
            exported_at: parsed.exported_at.clone(),
            preview_token,
            settings_diff,
            theme_fallbacks,
            can_apply: unsupported_modules.is_empty(),
            registrations: items,
            unsupported_modules,
        })
    }

    pub(crate) fn analyze_registration(
        &self,
        registration: &ParsedRegistration,
    ) -> Result<ConfigImportPreviewItem, ConfigError> {
        let existing = self.live_registration(&registration.manifest_id)?;
        let existing_conflict = existing.as_ref().map(|record| ConfigConflictRef {
            registration_id: record.id.clone(),
            manifest_id: registration.manifest_id.clone(),
            path: record.path.clone(),
        });

        let mut directory_available = false;
        let mut directory_error = None;
        let mut canonical_path = None;
        let mut detected_manifest_id = None;
        let mut detected_kind = None;
        let mut detected_version = None;
        let mut package_fingerprint = None;
        let mut manifest_matches = false;
        let mut path_conflict = None;
        let mut incoming_manifest: Option<Manifest> = None;

        match RegistrationService::new(self.db).precheck(Path::new(&registration.directory)) {
            Ok(preview) => {
                directory_available = true;
                canonical_path = Some(preview.canonical_path.clone());
                detected_manifest_id = Some(preview.manifest_id.clone());
                detected_kind = Some(kind_str(preview.kind).to_string());
                detected_version = Some(preview.version.clone());
                package_fingerprint = Some(preview.package_fingerprint.clone());
                manifest_matches = preview.manifest_id == registration.manifest_id
                    && preview.kind == registration.kind;
                if manifest_matches {
                    incoming_manifest = parse_manifest_bytes(preview.manifest_json.as_bytes()).ok();
                }
                if let Some(conflict) = preview.path_conflict {
                    if conflict.manifest_id != registration.manifest_id {
                        path_conflict = Some(ConfigConflictRef {
                            registration_id: conflict.registration_id,
                            manifest_id: conflict.manifest_id,
                            path: conflict.path,
                        });
                    }
                }
            }
            Err(error) => {
                directory_error = Some(error.message);
            }
        }

        let mut existing_directory_available = false;
        let mut existing_package_fingerprint = None;
        let mut existing_manifest: Option<Manifest> = None;
        if let Some(record) = &existing {
            match RegistrationService::new(self.db).precheck(Path::new(&record.path)) {
                Ok(preview)
                    if preview.manifest_id == registration.manifest_id
                        && kind_str(preview.kind) == record.kind =>
                {
                    existing_directory_available = true;
                    existing_package_fingerprint = Some(preview.package_fingerprint.clone());
                    existing_manifest = parse_manifest_bytes(preview.manifest_json.as_bytes()).ok();
                }
                _ => {}
            }
        }

        if let Some(manifest) = incoming_manifest.as_ref().or(existing_manifest.as_ref()) {
            validate_registration_config(registration, manifest)?;
        }

        let has_existing = existing.is_some();
        let existing_ok_for_policy = has_existing
            && existing_directory_available
            && matches!(registration.kind, ScriptKind::Task | ScriptKind::Service);
        let can_add = !has_existing
            && directory_available
            && manifest_matches
            && path_conflict.is_none()
            && existing_conflict.is_none();
        let can_relocate = has_existing
            || !directory_available
            || !manifest_matches
            || path_conflict.is_some();
        let mut allowed_decisions = vec![ConfigImportAction::Skip];
        if can_add {
            allowed_decisions.push(ConfigImportAction::Add);
        }
        if existing_ok_for_policy {
            allowed_decisions.push(ConfigImportAction::UpdatePolicy);
        }
        if can_relocate {
            allowed_decisions.push(ConfigImportAction::Relocate);
        }

        let (has_schedule, enabled_schedule) = match &registration.schedule {
            Some((_, enabled)) => (true, Some(*enabled)),
            None => (false, None),
        };
        let auto_start_requested = registration.kind == ScriptKind::Service
            && registration
                .service_policy
                .as_ref()
                .is_some_and(|policy| policy.auto_start);
        let requires_trust_confirmation = !has_existing || !existing_directory_available;

        Ok(ConfigImportPreviewItem {
            index: registration.index,
            manifest_id: registration.manifest_id.clone(),
            directory: registration.directory.clone(),
            display_name: registration.display_name.clone(),
            kind: kind_str(registration.kind).to_string(),
            directory_available,
            directory_error,
            canonical_path,
            detected_manifest_id,
            detected_kind,
            detected_version,
            package_fingerprint,
            manifest_matches,
            manifest_id_conflict: existing_conflict,
            path_conflict,
            existing_registration_id: existing.as_ref().map(|record| record.id.clone()),
            existing_path: existing.as_ref().map(|record| record.path.clone()),
            existing_directory_available,
            existing_package_fingerprint,
            has_schedule,
            enabled_schedule,
            task_policy: registration.task_policy.clone(),
            service_policy: registration
                .service_policy
                .as_ref()
                .map(ConfigServicePolicy::from),
            scheduled_inputs: registration
                .scheduled_inputs
                .as_ref()
                .map(|inputs| Value::Object(inputs.clone())),
            ai_policy: registration
                .ai_policy
                .as_ref()
                .and_then(|policy| serde_json::to_value(policy).ok()),
            widget_order: registration.widget_order.clone(),
            enabled_slots: registration.enabled_slots.clone(),
            granted_permissions: registration.granted_permissions.clone(),
            authorized_targets: registration
                .authorized_targets
                .as_ref()
                .and_then(|targets| serde_json::to_value(targets).ok()),
            allowed_media_roots: registration.allowed_media_roots.clone(),
            grants: registration
                .grants
                .as_ref()
                .and_then(|grants| serde_json::to_value(grants).ok()),
            auto_start_requested,
            requires_trust_confirmation,
            allowed_decisions,
        })
    }

    pub(crate) fn validated_package(
        &self,
        directory: &Path,
        registration: &ParsedRegistration,
        expected_fingerprint: Option<&str>,
    ) -> Result<PackageData, ConfigError> {
        let preview = RegistrationService::new(self.db)
            .precheck(directory)
            .map_err(|error| registration_error_to_config(error, "invalid_package"))?;
        if preview.manifest_id != registration.manifest_id || preview.kind != registration.kind {
            return Err(ConfigError::validation(
                "manifest_mismatch",
                format!(
                    "package at `{}` is `{}` ({}), expected `{}` ({})",
                    directory.display(),
                    preview.manifest_id,
                    kind_str(preview.kind),
                    registration.manifest_id,
                    kind_str(registration.kind)
                ),
            ));
        }
        if let Some(expected) = expected_fingerprint {
            if preview.package_fingerprint != expected {
                return Err(ConfigError::conflict(
                    "preview_stale",
                    format!(
                        "package `{}` changed since preview; preview again",
                        registration.manifest_id
                    ),
                ));
            }
        }
        PackageData::from_preview(&preview)
    }

    pub(crate) fn live_registration(
        &self,
        manifest_id: &str,
    ) -> Result<Option<LocalRegistration>, ConfigError> {
        let rows = self.db.read_json(
            "SELECT id, path, kind, protocol_version, package_generation, trusted
             FROM registered_scripts
             WHERE manifest_id = ?1 AND removed_at IS NULL
             ORDER BY created_at, id LIMIT 1",
            &[&manifest_id],
        )?;
        Ok(rows.first().map(|row| LocalRegistration {
            id: row_text(row, "id"),
            path: row_text(row, "path"),
            kind: row_text(row, "kind"),
            protocol_version: row_i64(row, "protocol_version"),
            package_generation: row_i64(row, "package_generation").unwrap_or(0),
            trusted: row_flag(row, "trusted"),
        }))
    }

    pub(crate) fn active_run_count(&self, registration_id: &str) -> Result<i64, ConfigError> {
        let rows = self.db.read_json(
            "SELECT (
                 (SELECT COUNT(*) FROM executions e
                  JOIN task_definitions t ON t.id = e.task_id
                  WHERE t.registration_id = ?1
                    AND e.state IN ('starting', 'running', 'waiting_retry', 'stopping'))
               + (SELECT COUNT(*) FROM service_sessions s
                  JOIN service_definitions d ON d.id = s.service_id
                  WHERE d.registration_id = ?1
                    AND s.state IN ('starting', 'ready', 'running_not_ready', 'waiting_restart', 'stopping'))
             ) AS n",
            &[&registration_id],
        )?;
        Ok(rows.first().and_then(|row| row_i64(row, "n")).unwrap_or(0))
    }

    pub(crate) fn path_conflict(
        &self,
        canonical_path: &str,
        exclude_id: Option<&str>,
    ) -> Result<Option<LocalRegistration>, ConfigError> {
        let rows = self
            .db
            .read_json(
                "SELECT id, path, kind, protocol_version, package_generation, trusted
                 FROM registered_scripts
                 WHERE removed_at IS NULL AND path = ?1
                 ORDER BY created_at, id",
                &[&canonical_path],
            )?;
        Ok(rows
            .into_iter()
            .find(|row| Some(row_text(row, "id").as_str()) != exclude_id)
            .map(|row| LocalRegistration {
                id: row_text(&row, "id"),
                path: row_text(&row, "path"),
                kind: row_text(&row, "kind"),
                protocol_version: row_i64(&row, "protocol_version"),
                package_generation: row_i64(&row, "package_generation").unwrap_or(0),
                trusted: row_flag(&row, "trusted"),
            }))
    }
}
