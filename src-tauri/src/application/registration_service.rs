//! Script/plugin registration lifecycle (doc/01 §6.1, §6.14; doc/02 §6,
//! §13; doc/03 §23, §30).
//!
//! Registration validates a package through the protocol loader (manifest
//! schema + version/capability negotiation + package path containment),
//! canonicalizes the local directory, and atomically commits the
//! registration snapshot, explicit task/service policy, Activity row and
//! read-model revision through `Database::with_write_txn`.
//!
//! Plugin interactive hosting/actions/mounts/KV are phase 8; this service
//! only owns the registration lifecycle shared by all three kinds
//! (`task`, `service`, `plugin`).

use crate::domain::types::OverlapPolicy;
use crate::infrastructure::db::{Database, DbError, ReadRow};
use crate::protocol::event_parser::ScriptKind;
use crate::protocol::manifest_loader::{
    parse_manifest_bytes, prepare_manifest, HostSupport, Manifest, ManifestError,
    ManifestErrorCode,
};
use crate::protocol::path_resolver::validate_local_drive_absolute_path;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistrationErrorCode {
    InvalidDirectory,
    InvalidManifest,
    IncompatibleProtocol,
    MissingCapability,
    PackagePathInvalid,
    TrustRequired,
    PathConflict,
    ManifestIdConflict,
    RegistrationNotFound,
    RegistrationArchived,
    IdentityChanged,
    ActiveRuns,
    AuthorizationConfirmationRequired,
    InvalidPolicy,
    Storage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrationError {
    pub code: RegistrationErrorCode,
    pub message: String,
    pub conflicts_with: Option<String>,
    pub missing: Vec<String>,
}

impl RegistrationError {
    pub(crate) fn new(code: RegistrationErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            conflicts_with: None,
            missing: Vec::new(),
        }
    }

    pub(crate) fn storage(error: DbError) -> Self {
        Self::new(RegistrationErrorCode::Storage, error.to_string())
    }

    fn not_found(id: &str) -> Self {
        Self::new(
            RegistrationErrorCode::RegistrationNotFound,
            format!("registration `{id}` does not exist"),
        )
    }

    fn archived(id: &str) -> Self {
        Self::new(
            RegistrationErrorCode::RegistrationArchived,
            format!("registration `{id}` is archived"),
        )
    }

    fn manifest(error: ManifestError) -> Self {
        let code = match error.code {
            ManifestErrorCode::InvalidManifest => RegistrationErrorCode::InvalidManifest,
            ManifestErrorCode::IncompatibleProtocol => RegistrationErrorCode::IncompatibleProtocol,
            ManifestErrorCode::MissingCapability => RegistrationErrorCode::MissingCapability,
            ManifestErrorCode::PackagePathInvalid => RegistrationErrorCode::PackagePathInvalid,
        };
        Self {
            code,
            message: error.message,
            conflicts_with: None,
            missing: error.missing,
        }
    }
}

impl std::fmt::Display for RegistrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for RegistrationError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskPolicy {
    pub timeout_seconds: Option<u64>,
    pub max_retries: u32,
    pub retry_interval_seconds: u64,
    pub stop_grace_seconds: u64,
    pub overlap_policy: OverlapPolicy,
    pub max_parallel_executions: u32,
}

impl Default for TaskPolicy {
    fn default() -> Self {
        Self {
            timeout_seconds: None,
            max_retries: 0,
            retry_interval_seconds: 30,
            stop_grace_seconds: 10,
            overlap_policy: OverlapPolicy::Skip,
            max_parallel_executions: 4,
        }
    }
}

impl TaskPolicy {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(timeout) = self.timeout_seconds {
            if !(1..=604800).contains(&timeout) {
                return Err(format!(
                    "timeoutSeconds must be null or within 1..=604800, got {timeout}"
                ));
            }
        }
        if self.max_retries > 10 {
            return Err(format!(
                "maxRetries must be within 0..=10, got {}",
                self.max_retries
            ));
        }
        if !(1..=86400).contains(&self.retry_interval_seconds) {
            return Err(format!(
                "retryIntervalSeconds must be within 1..=86400, got {}",
                self.retry_interval_seconds
            ));
        }
        if !(1..=300).contains(&self.stop_grace_seconds) {
            return Err(format!(
                "stopGraceSeconds must be within 1..=300, got {}",
                self.stop_grace_seconds
            ));
        }
        if !(1..=16).contains(&self.max_parallel_executions) {
            return Err(format!(
                "maxParallelExecutions must be within 1..=16, got {}",
                self.max_parallel_executions
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct ServicePolicy {
    pub auto_start: bool,
    pub ready_timeout_seconds: u64,
    pub max_restarts: u32,
    pub restart_backoff_seconds: Vec<u64>,
    pub auto_restart_enabled: bool,
    pub stable_reset_seconds: u64,
    pub stop_grace_seconds: u64,
}

impl Default for ServicePolicy {
    fn default() -> Self {
        Self {
            auto_start: false,
            ready_timeout_seconds: 60,
            max_restarts: 3,
            restart_backoff_seconds: vec![5, 15, 30],
            auto_restart_enabled: false,
            stable_reset_seconds: 300,
            stop_grace_seconds: 10,
        }
    }
}

impl ServicePolicy {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=3600).contains(&self.ready_timeout_seconds) {
            return Err(format!(
                "readyTimeoutSeconds must be within 1..=3600, got {}",
                self.ready_timeout_seconds
            ));
        }
        if self.max_restarts > 10 {
            return Err(format!(
                "maxRestarts must be within 0..=10, got {}",
                self.max_restarts
            ));
        }
        if !(1..=10).contains(&self.restart_backoff_seconds.len()) {
            return Err(format!(
                "restartBackoffSeconds must contain 1..=10 items, got {}",
                self.restart_backoff_seconds.len()
            ));
        }
        for (index, secs) in self.restart_backoff_seconds.iter().enumerate() {
            if !(1..=3600).contains(secs) {
                return Err(format!(
                    "restartBackoffSeconds[{index}] must be within 1..=3600, got {secs}"
                ));
            }
        }
        if !(60..=86400).contains(&self.stable_reset_seconds) {
            return Err(format!(
                "stableResetSeconds must be within 60..=86400, got {}",
                self.stable_reset_seconds
            ));
        }
        if !(1..=300).contains(&self.stop_grace_seconds) {
            return Err(format!(
                "stopGraceSeconds must be within 1..=300, got {}",
                self.stop_grace_seconds
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RegisterRequest {
    pub directory: PathBuf,
    pub display_name: Option<String>,
    pub trust_confirmed: bool,
    pub task_policy: Option<TaskPolicy>,
    pub service_policy: Option<ServicePolicy>,
}

impl RegisterRequest {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            display_name: None,
            trust_confirmed: false,
            task_policy: None,
            service_policy: None,
        }
    }

    pub fn with_trust_confirmed(mut self, confirmed: bool) -> Self {
        self.trust_confirmed = confirmed;
        self
    }

    pub fn with_display_name(mut self, name: impl Into<String>) -> Self {
        self.display_name = Some(name.into());
        self
    }

    pub fn with_task_policy(mut self, policy: TaskPolicy) -> Self {
        self.task_policy = Some(policy);
        self
    }

    pub fn with_service_policy(mut self, policy: ServicePolicy) -> Self {
        self.service_policy = Some(policy);
        self
    }
}



#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictInfo {
    pub registration_id: String,
    pub manifest_id: String,
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct RegistrationPreview {
    pub canonical_path: String,
    pub manifest_id: String,
    pub name: String,
    pub version: String,
    pub kind: ScriptKind,
    pub protocol_version: String,
    pub negotiated_core: String,
    pub capabilities: Vec<String>,
    pub missing_optional: Vec<String>,
    pub package_fingerprint: String,
    pub manifest_json: String,
    pub requires_trust_confirmation: bool,
    pub path_conflict: Option<ConflictInfo>,
    pub manifest_id_conflict: Option<ConflictInfo>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RegistrationRecord {
    pub id: String,
    pub path: String,
    pub manifest_id: String,
    pub name: String,
    pub version: Option<String>,
    pub kind: ScriptKind,
    pub protocol_version: Option<i64>,
    pub manifest_json: Option<String>,
    pub trusted: bool,
    pub auto_start: bool,
    pub available: bool,
    pub package_generation: i64,
    pub package_fingerprint: Option<String>,
    pub negotiation_summary: Option<String>,
    pub authorization_revision: i64,
    pub kv_version: i64,
    pub removed_at: Option<String>,
    pub task_definition_id: Option<String>,
    pub service_definition_id: Option<String>,
}

pub(crate) struct PreparedPackage {
    pub(crate) canonical_path: String,
    pub(crate) manifest: Manifest,
    pub(crate) negotiated_core: String,
    pub(crate) capabilities: Vec<String>,
    pub(crate) missing_optional: Vec<String>,
    pub(crate) snapshot: String,
    pub(crate) fingerprint: String,
    pub(crate) negotiation_summary: String,
}

const RECORD_COLUMNS: &str = "r.id, r.path, r.manifest_id, r.name, r.version, r.kind,
    r.protocol_version, r.manifest_json, r.trusted, r.auto_start, r.available,
    r.package_generation, r.package_fingerprint, r.negotiation_summary,
    r.authorization_revision, r.kv_version, r.removed_at,
    (SELECT t.id FROM task_definitions t WHERE t.registration_id = r.id LIMIT 1)
        AS task_definition_id,
    (SELECT s.id FROM service_definitions s WHERE s.registration_id = r.id LIMIT 1)
        AS service_definition_id";

pub struct RegistrationService<'a> {
    db: &'a Database,
    host: HostSupport,
}

impl<'a> RegistrationService<'a> {
    pub fn new(db: &'a Database) -> Self {
        Self {
            db,
            host: HostSupport::v1_3_default(),
        }
    }

    pub fn with_host(db: &'a Database, host: HostSupport) -> Self {
        Self { db, host }
    }

    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub(crate) fn db(&self) -> &'a Database {
        self.db
    }

    pub(crate) fn prepare_candidate(
        &self,
        directory: &Path,
    ) -> Result<PreparedPackage, RegistrationError> {
        prepare_package(directory, &self.host)
    }

    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub(crate) fn host(&self) -> &HostSupport {
        &self.host
    }

    /// Validate a candidate directory without writing anything: manifest
    /// schema/semantics, package path containment, protocol/capability
    /// negotiation, canonical path and both independent conflicts.
    pub fn precheck(&self, directory: &Path) -> Result<RegistrationPreview, RegistrationError> {
        let prepared = prepare_package(directory, &self.host)?;
        let path_conflict = self.read_conflict_by_path(&prepared.canonical_path, None)?;
        let manifest_id_conflict = self
            .read_conflict_by_manifest_id(&prepared.manifest.id, None)?;
        Ok(RegistrationPreview {
            canonical_path: prepared.canonical_path,
            manifest_id: prepared.manifest.id.clone(),
            name: prepared.manifest.name.clone(),
            version: prepared.manifest.version.clone(),
            kind: prepared.manifest.kind,
            protocol_version: prepared.manifest.protocol_version_raw.clone(),
            negotiated_core: prepared.negotiated_core,
            capabilities: prepared.capabilities,
            missing_optional: prepared.missing_optional,
            package_fingerprint: prepared.fingerprint,
            manifest_json: prepared.snapshot,
            requires_trust_confirmation: true,
            path_conflict,
            manifest_id_conflict,
        })
    }

    /// Register a validated package after explicit trust confirmation.
    /// Registration snapshot, explicit policy rows, Activity and revision
    /// commit in a single transaction.
    pub fn register(
        &self,
        request: RegisterRequest,
    ) -> Result<RegistrationRecord, RegistrationError> {
        let prepared = prepare_package(&request.directory, &self.host)?;
        if !request.trust_confirmed {
            return Err(RegistrationError::new(
                RegistrationErrorCode::TrustRequired,
                "new script/plugin code trust must be explicitly confirmed before registration",
            ));
        }
        let manifest = &prepared.manifest;
        if let Some(name) = &request.display_name {
            if name.trim().is_empty() || name.chars().count() > 100 {
                return Err(RegistrationError::new(
                    RegistrationErrorCode::InvalidPolicy,
                    "displayName must contain 1..=100 characters",
                ));
            }
        }
        let task_policy = match manifest.kind {
            ScriptKind::Task => {
                if request.service_policy.is_some() {
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::InvalidPolicy,
                        "servicePolicy is only valid for kind: service",
                    ));
                }
                let policy = request.task_policy.unwrap_or_default();
                policy.validate().map_err(|message| {
                    RegistrationError::new(RegistrationErrorCode::InvalidPolicy, message)
                })?;
                Some(policy)
            }
            ScriptKind::Service => {
                if request.task_policy.is_some() {
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::InvalidPolicy,
                        "taskPolicy is only valid for kind: task",
                    ));
                }
                None
            }
            ScriptKind::Plugin => {
                if request.task_policy.is_some() || request.service_policy.is_some() {
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::InvalidPolicy,
                        "plugin registrations do not accept taskPolicy or servicePolicy",
                    ));
                }
                None
            }
        };
        let service_policy = match manifest.kind {
            ScriptKind::Service => {
                let policy = request.service_policy.unwrap_or_default();
                policy.validate().map_err(|message| {
                    RegistrationError::new(RegistrationErrorCode::InvalidPolicy, message)
                })?;
                Some(policy)
            }
            _ => None,
        };
        let display_name = request
            .display_name
            .clone()
            .unwrap_or_else(|| manifest.name.clone());
        let plugin_columns = crate::application::plugins::initial_plugin_columns(manifest);

        self.write_txn(|tx| {
            if let Some(conflict) =
                conflict_by_path_tx(tx, &prepared.canonical_path, "").map_err(RegistrationError::storage)?
            {
                let mut err = RegistrationError::new(
                    RegistrationErrorCode::PathConflict,
                    format!(
                        "canonical directory `{}` is already registered as `{}`",
                        prepared.canonical_path, conflict.registration_id
                    ),
                );
                err.conflicts_with = Some(conflict.registration_id);
                return Err(err);
            }
            if let Some(conflict) =
                conflict_by_manifest_id_tx(tx, &manifest.id, "").map_err(RegistrationError::storage)?
            {
                let mut err = RegistrationError::new(
                    RegistrationErrorCode::ManifestIdConflict,
                    format!(
                        "manifest ID `{}` is already registered at `{}`",
                        manifest.id, conflict.path
                    ),
                );
                err.conflicts_with = Some(conflict.registration_id);
                return Err(err);
            }

            let ts = now_rfc3339();
            let id = uuid::Uuid::now_v7().to_string();
            let auto_start = service_policy.as_ref().is_some_and(|p| p.auto_start);
            tx.execute(
                "INSERT INTO registered_scripts
                     (id, path, manifest_id, name, version, kind, protocol_version,
                      manifest_json, trusted, auto_start, available, package_generation,
                      package_fingerprint, negotiation_summary, authorization_revision,
                      kv_version, contributions_json, permissions_json, enabled_slots_json,
                      widget_order_json, authorized_targets_json, allowed_media_roots_json,
                      dev_ui_url, action_concurrency_limit, removed_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, 1, 1, ?10, ?11, 0, ?12,
                         ?13, ?14, ?15, ?16, ?17, ?18, ?19, NULL, NULL, ?20, ?20)",
                params![
                    id,
                    prepared.canonical_path,
                    manifest.id,
                    display_name,
                    manifest.version,
                    kind_str(manifest.kind),
                    manifest.protocol_version.major as i64,
                    prepared.snapshot,
                    bool_to_i64(auto_start),
                    prepared.fingerprint,
                    prepared.negotiation_summary,
                    plugin_columns.kv_version,
                    plugin_columns.contributions_json,
                    plugin_columns.permissions_json,
                    plugin_columns.enabled_slots_json,
                    plugin_columns.widget_order_json,
                    plugin_columns.authorized_targets_json,
                    plugin_columns.allowed_media_roots_json,
                    plugin_columns.dev_ui_url,
                    ts,
                ],
            )
            .map_err(|e| RegistrationError::storage(DbError::from(e)))?;

            if let Some(policy) = &task_policy {
                let definition_id = uuid::Uuid::now_v7().to_string();
                tx.execute(
                    "INSERT INTO task_definitions
                         (id, registration_id, display_name, timeout_seconds, max_retries,
                          retry_interval_seconds, stop_grace_seconds, overlap_policy,
                          max_parallel_executions, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                    params![
                        definition_id,
                        id,
                        display_name,
                        policy.timeout_seconds.map(|v| v as i64),
                        policy.max_retries as i64,
                        policy.retry_interval_seconds as i64,
                        policy.stop_grace_seconds as i64,
                        overlap_policy_str(policy.overlap_policy),
                        policy.max_parallel_executions as i64,
                        ts,
                    ],
                )
                .map_err(|e| RegistrationError::storage(DbError::from(e)))?;
            } else if let Some(policy) = &service_policy {
                let definition_id = uuid::Uuid::now_v7().to_string();
                let backoff = serde_json::to_string(&policy.restart_backoff_seconds)
                    .unwrap_or_else(|_| "[]".to_string());
                tx.execute(
                    "INSERT INTO service_definitions
                         (id, registration_id, display_name, ready_timeout_seconds,
                          max_restarts, auto_restart_enabled, restart_backoff_seconds_json,
                          stable_reset_seconds, stop_grace_seconds, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                    params![
                        definition_id,
                        id,
                        display_name,
                        policy.ready_timeout_seconds as i64,
                        policy.max_restarts as i64,
                        bool_to_i64(policy.auto_restart_enabled),
                        backoff,
                        policy.stable_reset_seconds as i64,
                        policy.stop_grace_seconds as i64,
                        ts,
                    ],
                )
                .map_err(|e| RegistrationError::storage(DbError::from(e)))?;
            }

            let payload = json!({
                "manifestId": manifest.id,
                "version": manifest.version,
                "kind": kind_str(manifest.kind),
                "trusted": true,
            });
            insert_activity(
                tx,
                kind_str(manifest.kind),
                &id,
                "registration_created",
                &format!("Registered {} package `{}`", kind_str(manifest.kind), manifest.id),
                Some(&payload),
                &ts,
            )
            .map_err(RegistrationError::storage)?;

            load_record_conn(tx, &id)
                .map_err(RegistrationError::storage)?
                .ok_or_else(|| RegistrationError::not_found(&id))
        })
    }

    /// Re-read and revalidate the live registration package (explicit
    /// reload / pre-run verification). Lost directories and invalid
    /// manifests mark the row unavailable while preserving the last good
    /// snapshot; command or path changes withdraw trust until explicitly
    /// re-confirmed.
    pub fn reload(
        &self,
        registration_id: &str,
        trust_confirmed: bool,
    ) -> Result<RegistrationRecord, RegistrationError> {
        let record = self
            .get(registration_id)?
            .ok_or_else(|| RegistrationError::not_found(registration_id))?;
        if record.removed_at.is_some() {
            return Err(RegistrationError::archived(registration_id));
        }
        let has_contributions = record
            .manifest_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .is_some_and(|value| value.get("contributions").is_some());
        if record.kind == ScriptKind::Plugin || has_contributions {
            let host = crate::application::plugins::PluginHostService::new(self.db);
            host.reload_plugin(&crate::application::plugins::PluginReloadRequest {
                registration_id: registration_id.to_string(),
                trust_confirmed,
                approve_authorization_changes: false,
                clear_kv_on_downgrade: false,
            })
            .map_err(crate::application::plugins::registration_error_from_plugin)?;
            return self
                .get(registration_id)?
                .ok_or_else(|| RegistrationError::not_found(registration_id));
        }

        let prepared = match prepare_package(Path::new(&record.path), &self.host) {
            Ok(prepared) => prepared,
            Err(err) => {
                if record.available {
                    let activity_kind = if err.code == RegistrationErrorCode::InvalidDirectory {
                        "registration_unavailable"
                    } else {
                        "registration_validation_failed"
                    };
                    self.update_status_with_activity(
                        registration_id,
                        false,
                        None,
                        activity_kind,
                        &format!("Registration validation failed: {}", err.message),
                        json!({
                            "manifestId": record.manifest_id,
                            "errorCode": format!("{:?}", err.code),
                            "message": err.message,
                        }),
                    )?;
                }
                return Err(err);
            }
        };

        let manifest = &prepared.manifest;
        let old_major = record.protocol_version;
        let identity_changed = manifest.id != record.manifest_id
            || manifest.kind != record.kind
            || old_major.is_some_and(|major| major != manifest.protocol_version.major as i64);
        if identity_changed {
            if record.available || record.trusted {
                self.update_status_with_activity(
                    registration_id,
                    false,
                    Some(false),
                    "registration_identity_changed",
                    "Package identity/kind/major protocol changed; in-place upgrade is forbidden",
                    json!({
                        "manifestId": record.manifest_id,
                        "candidateManifestId": manifest.id,
                        "kind": kind_str(record.kind),
                        "candidateKind": kind_str(manifest.kind),
                    }),
                )?;
            }
            return Err(RegistrationError::new(
                RegistrationErrorCode::IdentityChanged,
                format!(
                    "package identity changed from `{}` ({}) to `{}` ({})",
                    record.manifest_id,
                    kind_str(record.kind),
                    manifest.id,
                    kind_str(manifest.kind)
                ),
            ));
        }

        let old_command = record
            .manifest_json
            .as_deref()
            .and_then(command_signature_from_snapshot);
        let new_command = command_signature(manifest);
        let command_changed = old_command.as_deref() != Some(new_command.as_str());
        let path_changed = prepared.canonical_path != record.path;
        let trust_required = command_changed || path_changed || old_command.is_none();
        if trust_required && !trust_confirmed {
            if record.trusted || record.available {
                self.update_status_with_activity(
                    registration_id,
                    false,
                    Some(false),
                    "registration_trust_required",
                    "Package entry/action command or location changed; trust confirmation required",
                    json!({
                        "manifestId": record.manifest_id,
                        "commandChanged": command_changed,
                        "pathChanged": path_changed,
                    }),
                )?;
            }
            return Err(RegistrationError::new(
                RegistrationErrorCode::TrustRequired,
                "package entry/action command or location changed; re-confirm code trust",
            ));
        }

        let content_changed = record.manifest_json.as_deref() != Some(prepared.snapshot.as_str())
            || record.package_fingerprint.as_deref() != Some(prepared.fingerprint.as_str());
        let metadata_changed = content_changed
            || record.negotiation_summary.as_deref() != Some(prepared.negotiation_summary.as_str())
            || record.protocol_version != Some(manifest.protocol_version.major as i64)
            || record.version.as_deref() != Some(manifest.version.as_str())
            || record.path != prepared.canonical_path;
        let trusted = if trust_confirmed {
            true
        } else {
            record.trusted
        };
        let trust_changed = trusted != record.trusted;
        let availability_changed = !record.available;
        if !metadata_changed && !trust_changed && !availability_changed {
            return Ok(record);
        }

        let prepared_snapshot = prepared.snapshot;
        let prepared_fingerprint = prepared.fingerprint;
        let prepared_negotiation = prepared.negotiation_summary;
        let prepared_path = prepared.canonical_path;
        let manifest_id = manifest.id.clone();
        let version = manifest.version.clone();
        let protocol_major = manifest.protocol_version.major as i64;
        self.write_txn(|tx| {
            let current = load_record_conn(tx, registration_id)
                .map_err(RegistrationError::storage)?
                .ok_or_else(|| RegistrationError::not_found(registration_id))?;
            if current.removed_at.is_some() {
                return Err(RegistrationError::archived(registration_id));
            }
            let ts = now_rfc3339();
            let generation = current.package_generation + if content_changed { 1 } else { 0 };
            let activity_kind = if content_changed {
                "registration_package_updated"
            } else if trust_changed {
                "registration_trust_confirmed"
            } else {
                "registration_available"
            };
            tx.execute(
                "UPDATE registered_scripts
                 SET path = ?1, version = ?2, protocol_version = ?3, manifest_json = ?4,
                     trusted = ?5, available = 1, package_generation = ?6,
                     package_fingerprint = ?7, negotiation_summary = ?8, updated_at = ?9
                 WHERE id = ?10 AND removed_at IS NULL",
                params![
                    prepared_path,
                    version,
                    protocol_major,
                    prepared_snapshot,
                    bool_to_i64(trusted),
                    generation,
                    prepared_fingerprint,
                    prepared_negotiation,
                    ts,
                    registration_id,
                ],
            )
            .map_err(|e| RegistrationError::storage(DbError::from(e)))?;
            let payload = json!({
                "manifestId": manifest_id,
                "version": version,
                "generation": generation,
                "trustConfirmed": trust_confirmed,
            });
            insert_activity(
                tx,
                kind_str(current.kind),
                registration_id,
                activity_kind,
                &format!("Registration reloaded: {}", manifest_id),
                Some(&payload),
                &ts,
            )
            .map_err(RegistrationError::storage)?;
            load_record_conn(tx, registration_id)
                .map_err(RegistrationError::storage)?
                .ok_or_else(|| RegistrationError::not_found(registration_id))
        })
    }

    /// Move a registration to a new package directory. The new manifest must
    /// keep the same ID/kind/major protocol and the move must be explicitly
    /// trust-confirmed (doc/01 §6.14, doc/03 §30.2).
    pub fn relocate(
        &self,
        registration_id: &str,
        new_directory: &Path,
        trust_confirmed: bool,
    ) -> Result<RegistrationRecord, RegistrationError> {
        let record = self
            .get(registration_id)?
            .ok_or_else(|| RegistrationError::not_found(registration_id))?;
        if record.removed_at.is_some() {
            return Err(RegistrationError::archived(registration_id));
        }
        let prepared = prepare_package(new_directory, &self.host)?;
        let manifest = &prepared.manifest;
        let old_major = record.protocol_version;
        let identity_changed = manifest.id != record.manifest_id
            || manifest.kind != record.kind
            || old_major.is_some_and(|major| major != manifest.protocol_version.major as i64);
        if identity_changed {
            return Err(RegistrationError::new(
                RegistrationErrorCode::IdentityChanged,
                format!(
                    "relocation target identity `{}` ({}) does not match `{}` ({})",
                    manifest.id,
                    kind_str(manifest.kind),
                    record.manifest_id,
                    kind_str(record.kind)
                ),
            ));
        }
        if !trust_confirmed {
            return Err(RegistrationError::new(
                RegistrationErrorCode::TrustRequired,
                "relocation changes the code location; re-confirm code trust",
            ));
        }

        let prepared_path = prepared.canonical_path;
        let prepared_snapshot = prepared.snapshot;
        let prepared_fingerprint = prepared.fingerprint;
        let prepared_negotiation = prepared.negotiation_summary;
        let manifest_id = manifest.id.clone();
        let version = manifest.version.clone();
        let protocol_major = manifest.protocol_version.major as i64;

        self.write_txn(|tx| {
            let current = load_record_conn(tx, registration_id)
                .map_err(RegistrationError::storage)?
                .ok_or_else(|| RegistrationError::not_found(registration_id))?;
            if current.removed_at.is_some() {
                return Err(RegistrationError::archived(registration_id));
            }
            if let Some(conflict) = conflict_by_path_tx(tx, &prepared_path, registration_id)
                .map_err(RegistrationError::storage)?
            {
                let mut err = RegistrationError::new(
                    RegistrationErrorCode::PathConflict,
                    format!(
                        "canonical directory `{}` is already registered as `{}`",
                        prepared_path, conflict.registration_id
                    ),
                );
                err.conflicts_with = Some(conflict.registration_id);
                return Err(err);
            }
            if let Some(conflict) =
                conflict_by_manifest_id_tx(tx, &manifest_id, registration_id)
                    .map_err(RegistrationError::storage)?
            {
                let mut err = RegistrationError::new(
                    RegistrationErrorCode::ManifestIdConflict,
                    format!(
                        "manifest ID `{}` is already registered at `{}`",
                        manifest_id, conflict.path
                    ),
                );
                err.conflicts_with = Some(conflict.registration_id);
                return Err(err);
            }
            let ts = now_rfc3339();
            let generation = current.package_generation + 1;
            let old_path = current.path.clone();
            tx.execute(
                "UPDATE registered_scripts
                 SET path = ?1, version = ?2, protocol_version = ?3, manifest_json = ?4,
                     trusted = 1, available = 1, package_generation = ?5,
                     package_fingerprint = ?6, negotiation_summary = ?7, updated_at = ?8
                 WHERE id = ?9 AND removed_at IS NULL",
                params![
                    prepared_path,
                    version,
                    protocol_major,
                    prepared_snapshot,
                    generation,
                    prepared_fingerprint,
                    prepared_negotiation,
                    ts,
                    registration_id,
                ],
            )
            .map_err(|e| RegistrationError::storage(DbError::from(e)))?;
            let payload = json!({
                "manifestId": manifest_id,
                "version": version,
                "oldPath": old_path,
                "newPath": prepared_path,
                "generation": generation,
            });
            insert_activity(
                tx,
                kind_str(current.kind),
                registration_id,
                "registration_relocated",
                &format!("Registration relocated: {}", manifest_id),
                Some(&payload),
                &ts,
            )
            .map_err(RegistrationError::storage)?;
            load_record_conn(tx, registration_id)
                .map_err(RegistrationError::storage)?
                .ok_or_else(|| RegistrationError::not_found(registration_id))
        })
    }

    /// Soft-delete (archive) a registration. Active task executions and
    /// running services block removal; history/definitions stay in place and
    /// the same path/manifest ID can be registered again with a fresh UUID.
    pub fn archive(&self, registration_id: &str) -> Result<(), RegistrationError> {
        self.archive_with_options(registration_id, false)
    }

    /// Soft-delete a registration. Active task executions, running services
    /// and active `PluginActionRun` rows block removal. Archiving unbinds
    /// service_bindings in both directions and deletes associated
    /// caller_script_permissions (plugin as principal and as target).
    /// `clear_kv` optionally removes the registration's `plugin_kv_storage`
    /// rows in the same transaction; without it KV rows are retained.
    pub fn archive_with_options(
        &self,
        registration_id: &str,
        clear_kv: bool,
    ) -> Result<(), RegistrationError> {
        self.write_txn(|tx| {
            let current = load_record_conn(tx, registration_id)
                .map_err(RegistrationError::storage)?
                .ok_or_else(|| RegistrationError::not_found(registration_id))?;
            if current.removed_at.is_some() {
                return Err(RegistrationError::archived(registration_id));
            }
            let active = match current.kind {
                ScriptKind::Task => active_task_executions(tx, registration_id)
                    .map_err(RegistrationError::storage)?,
                ScriptKind::Service => active_service_sessions(tx, registration_id)
                    .map_err(RegistrationError::storage)?,
                ScriptKind::Plugin => active_plugin_action_runs(tx, registration_id)
                    .map_err(RegistrationError::storage)?,
            };
            if active > 0 {
                return Err(RegistrationError::new(
                    RegistrationErrorCode::ActiveRuns,
                    format!(
                        "registration `{registration_id}` still has {active} active run(s)"
                    ),
                ));
            }
            let ts = now_rfc3339();
            tx.execute(
                "UPDATE registered_scripts
                 SET removed_at = ?1, updated_at = ?1
                 WHERE id = ?2 AND removed_at IS NULL",
                params![ts, registration_id],
            )
            .map_err(|e| RegistrationError::storage(DbError::from(e)))?;
            // Remove slot mount state so an archived plugin contributes nothing.
            tx.execute(
                "UPDATE registered_scripts
                 SET enabled_slots_json = '{}',
                     widget_order_json = '[]',
                     authorized_targets_json = '[]'
                 WHERE id = ?1",
                params![registration_id],
            )
            .map_err(|e| RegistrationError::storage(DbError::from(e)))?;
            // Bidirectional unbind: the archived row may be plugin or service.
            tx.execute(
                "DELETE FROM service_bindings
                 WHERE plugin_registration_id = ?1 OR service_registration_id = ?1",
                params![registration_id],
            )
            .map_err(|e| RegistrationError::storage(DbError::from(e)))?;
            // Entity id is a plugin principal UUID for plugin registrations and
            // a target registration UUID otherwise; clear both directions for
            // plugins and the target side for every registration.
            if current.kind == ScriptKind::Plugin {
                tx.execute(
                    "DELETE FROM caller_script_permissions
                     WHERE (principal_type = 'plugin' AND principal_id = ?1)
                        OR registration_id = ?1",
                    params![registration_id],
                )
                .map_err(|e| RegistrationError::storage(DbError::from(e)))?;
            } else {
                tx.execute(
                    "DELETE FROM caller_script_permissions WHERE registration_id = ?1",
                    params![registration_id],
                )
                .map_err(|e| RegistrationError::storage(DbError::from(e)))?;
            }
            if clear_kv {
                tx.execute(
                    "DELETE FROM plugin_kv_storage WHERE registration_id = ?1",
                    params![registration_id],
                )
                .map_err(|e| RegistrationError::storage(DbError::from(e)))?;
            }
            let payload = json!({
                "manifestId": current.manifest_id,
                "kind": kind_str(current.kind),
                "name": current.name,
                "clearKv": clear_kv,
            });
            insert_activity(
                tx,
                kind_str(current.kind),
                registration_id,
                "registration_archived",
                &format!("Archived {} registration `{}`", kind_str(current.kind), current.manifest_id),
                Some(&payload),
                &ts,
            )
            .map_err(RegistrationError::storage)?;
            Ok(())
        })
    }

    pub fn get(&self, registration_id: &str) -> Result<Option<RegistrationRecord>, RegistrationError> {
        let sql = format!("SELECT {RECORD_COLUMNS} FROM registered_scripts r WHERE r.id = ?1");
        let params: [&dyn rusqlite::ToSql; 1] = [&registration_id];
        let rows = self
            .db
            .read_json(&sql, &params)
            .map_err(RegistrationError::storage)?;
        match rows.into_iter().next() {
            Some(row) => Ok(Some(record_from_read_row(&row)?)),
            None => Ok(None),
        }
    }

    fn update_status_with_activity(
        &self,
        registration_id: &str,
        available: bool,
        trusted: Option<bool>,
        activity_kind: &str,
        message: &str,
        payload: Value,
    ) -> Result<RegistrationRecord, RegistrationError> {
        self.write_txn(|tx| {
            let current = load_record_conn(tx, registration_id)
                .map_err(RegistrationError::storage)?
                .ok_or_else(|| RegistrationError::not_found(registration_id))?;
            if current.removed_at.is_some() {
                return Err(RegistrationError::archived(registration_id));
            }
            let ts = now_rfc3339();
            let new_trusted = trusted.unwrap_or(current.trusted);
            tx.execute(
                "UPDATE registered_scripts
                 SET available = ?1, trusted = ?2, updated_at = ?3
                 WHERE id = ?4 AND removed_at IS NULL",
                params![
                    bool_to_i64(available),
                    bool_to_i64(new_trusted),
                    ts,
                    registration_id,
                ],
            )
            .map_err(|e| RegistrationError::storage(DbError::from(e)))?;
            insert_activity(
                tx,
                kind_str(current.kind),
                registration_id,
                activity_kind,
                message,
                Some(&payload),
                &ts,
            )
            .map_err(RegistrationError::storage)?;
            load_record_conn(tx, registration_id)
                .map_err(RegistrationError::storage)?
                .ok_or_else(|| RegistrationError::not_found(registration_id))
        })
    }

    fn read_conflict_by_path(
        &self,
        path: &str,
        exclude_id: Option<&str>,
    ) -> Result<Option<ConflictInfo>, RegistrationError> {
        let exclude = exclude_id.unwrap_or("");
        let params: [&dyn rusqlite::ToSql; 2] = [&path, &exclude];
        let rows = self
            .db
            .read_json(
                "SELECT id, manifest_id, path FROM registered_scripts
                 WHERE removed_at IS NULL
                   AND path COLLATE NOCASE = ?1 COLLATE NOCASE
                   AND id <> ?2
                 LIMIT 1",
                &params,
            )
            .map_err(RegistrationError::storage)?;
        Ok(rows.first().map(conflict_from_read_row))
    }

    fn read_conflict_by_manifest_id(
        &self,
        manifest_id: &str,
        exclude_id: Option<&str>,
    ) -> Result<Option<ConflictInfo>, RegistrationError> {
        let exclude = exclude_id.unwrap_or("");
        let params: [&dyn rusqlite::ToSql; 2] = [&manifest_id, &exclude];
        let rows = self
            .db
            .read_json(
                "SELECT id, manifest_id, path FROM registered_scripts
                 WHERE removed_at IS NULL AND manifest_id = ?1 AND id <> ?2
                 LIMIT 1",
                &params,
            )
            .map_err(RegistrationError::storage)?;
        Ok(rows.first().map(conflict_from_read_row))
    }

    pub(crate) fn write_txn<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, RegistrationError>,
    ) -> Result<T, RegistrationError> {
        let mut captured: Option<RegistrationError> = None;
        let result = self.db.with_write_txn(|tx| match f(tx) {
            Ok(value) => Ok(value),
            Err(error) => {
                captured = Some(error);
                Err(DbError::Msg("application operation rejected".to_string()))
            }
        });
        match result {
            Ok(value) => Ok(value),
            Err(error) => match captured {
                Some(error) => Err(error),
                None => Err(RegistrationError::storage(error)),
            },
        }
    }
}

fn prepare_package(
    directory: &Path,
    host: &HostSupport,
) -> Result<PreparedPackage, RegistrationError> {
    let raw = directory.to_str().ok_or_else(|| {
        RegistrationError::new(
            RegistrationErrorCode::InvalidDirectory,
            "package directory path must be valid UTF-8",
        )
    })?;
    validate_local_drive_absolute_path(raw).map_err(|error| {
        RegistrationError::new(
            RegistrationErrorCode::InvalidDirectory,
            format!("invalid package directory `{raw}`: {error}"),
        )
    })?;
    let canonical = std::fs::canonicalize(directory).map_err(|error| {
        RegistrationError::new(
            RegistrationErrorCode::InvalidDirectory,
            format!("cannot resolve package directory `{raw}`: {error}"),
        )
    })?;
    if !canonical.is_dir() {
        return Err(RegistrationError::new(
            RegistrationErrorCode::InvalidDirectory,
            format!("package path is not a directory: `{raw}`"),
        ));
    }
    let canonical = normalize_canonical_path(canonical);
    let prepared = prepare_manifest(&canonical, host).map_err(RegistrationError::manifest)?;
    crate::application::plugins::validate_manifest_extensions(
        &prepared.manifest,
        Path::new(&canonical),
    )
    .map_err(|message| RegistrationError::new(RegistrationErrorCode::InvalidManifest, message))?;
    let snapshot = serde_json::to_string(&prepared.manifest.raw).map_err(|error| {
        RegistrationError::new(
            RegistrationErrorCode::InvalidManifest,
            format!("cannot serialize manifest snapshot: {error}"),
        )
    })?;
    let fingerprint = format!("sha256:{}", sha256_hex(snapshot.as_bytes()));
    let negotiation_summary = serde_json::to_string(&json!({
        "core": prepared.negotiated.core_string(),
        "capabilities": prepared.negotiated.capability_strings(),
        "missingOptional": prepared.negotiated.missing_optional,
    }))
    .unwrap_or_else(|_| "{}".to_string());
    let manifest = prepared.manifest;
    Ok(PreparedPackage {
        canonical_path: canonical.to_string_lossy().to_string(),
        negotiated_core: prepared.negotiated.core_string(),
        capabilities: prepared.negotiated.capability_strings(),
        missing_optional: prepared.negotiated.missing_optional,
        manifest,
        snapshot,
        fingerprint,
        negotiation_summary,
    })
}

fn normalize_canonical_path(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 3 && bytes[1] == b':' && (bytes[2] == b'\\' || bytes[2] == b'/') {
            return PathBuf::from(rest);
        }
    }
    path
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}

fn command_signature(manifest: &Manifest) -> String {
    let entry = manifest.entry.as_ref().map(|entry| {
        json!({
            "executable": entry.executable,
            "args": entry.args,
            "workingDirectory": entry.working_directory,
        })
    });
    let actions: Vec<Value> = manifest
        .actions
        .iter()
        .map(|action| {
            json!({
                "id": action.id,
                "executable": action.executable,
                "args": action.args,
                "workingDirectory": action.working_directory,
            })
        })
        .collect();
    serde_json::to_string(&json!({
        "kind": kind_str(manifest.kind),
        "entry": entry,
        "actions": actions,
    }))
    .unwrap_or_default()
}

fn command_signature_from_snapshot(snapshot: &str) -> Option<String> {
    parse_manifest_bytes(snapshot.as_bytes())
        .ok()
        .map(|manifest| command_signature(&manifest))
}

pub(crate) fn kind_str(kind: ScriptKind) -> &'static str {
    match kind {
        ScriptKind::Task => "task",
        ScriptKind::Service => "service",
        ScriptKind::Plugin => "plugin",
    }
}

fn kind_from_str(raw: &str) -> Option<ScriptKind> {
    match raw {
        "task" => Some(ScriptKind::Task),
        "service" => Some(ScriptKind::Service),
        "plugin" => Some(ScriptKind::Plugin),
        _ => None,
    }
}

fn overlap_policy_str(policy: OverlapPolicy) -> &'static str {
    match policy {
        OverlapPolicy::Skip => "skip",
        OverlapPolicy::QueueOne => "queue_one",
        OverlapPolicy::Parallel => "parallel",
    }
}

fn bool_to_i64(value: bool) -> i64 {
    if value {
        1
    } else {
        0
    }
}

pub(crate) fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub(crate) fn insert_activity(
    conn: &Connection,
    entity_type: &str,
    entity_id: &str,
    kind: &str,
    message: &str,
    payload: Option<&Value>,
    created_at: &str,
) -> Result<(), DbError> {
    let payload_json = payload.map(Value::to_string);
    conn.execute(
        "INSERT INTO activities
             (entity_type, entity_id, kind, message, payload_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![entity_type, entity_id, kind, message, payload_json, created_at],
    )?;
    Ok(())
}

fn conflict_by_path_tx(
    tx: &Transaction<'_>,
    path: &str,
    exclude_id: &str,
) -> Result<Option<ConflictInfo>, DbError> {
    tx.query_row(
        "SELECT id, manifest_id, path FROM registered_scripts
         WHERE removed_at IS NULL
           AND path COLLATE NOCASE = ?1 COLLATE NOCASE
           AND id <> ?2
         LIMIT 1",
        params![path, exclude_id],
        |row| {
            Ok(ConflictInfo {
                registration_id: row.get(0)?,
                manifest_id: row.get(1)?,
                path: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(DbError::from)
}

fn conflict_by_manifest_id_tx(
    tx: &Transaction<'_>,
    manifest_id: &str,
    exclude_id: &str,
) -> Result<Option<ConflictInfo>, DbError> {
    tx.query_row(
        "SELECT id, manifest_id, path FROM registered_scripts
         WHERE removed_at IS NULL AND manifest_id = ?1 AND id <> ?2
         LIMIT 1",
        params![manifest_id, exclude_id],
        |row| {
            Ok(ConflictInfo {
                registration_id: row.get(0)?,
                manifest_id: row.get(1)?,
                path: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(DbError::from)
}

fn conflict_from_read_row(row: &ReadRow) -> ConflictInfo {
    ConflictInfo {
        registration_id: row
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        manifest_id: row
            .get("manifest_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        path: row
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    }
}

fn active_task_executions(
    tx: &Transaction<'_>,
    registration_id: &str,
) -> Result<i64, DbError> {
    tx.query_row(
        "SELECT COUNT(*) FROM executions e
         JOIN task_definitions t ON t.id = e.task_id
         WHERE t.registration_id = ?1
           AND e.state IN ('starting', 'running', 'waiting_retry', 'stopping')",
        params![registration_id],
        |row| row.get(0),
    )
    .map_err(DbError::from)
}

fn active_plugin_action_runs(
    tx: &Transaction<'_>,
    registration_id: &str,
) -> Result<i64, DbError> {
    tx.query_row(
        "SELECT COUNT(*) FROM plugin_action_runs
         WHERE registration_id = ?1 AND state = 'running'",
        params![registration_id],
        |row| row.get(0),
    )
    .map_err(DbError::from)
}

fn active_service_sessions(
    tx: &Transaction<'_>,
    registration_id: &str,
) -> Result<i64, DbError> {
    tx.query_row(
        "SELECT COUNT(*) FROM service_sessions s
         JOIN service_definitions d ON d.id = s.service_id
         WHERE d.registration_id = ?1
           AND s.state IN ('starting', 'ready', 'running_not_ready', 'waiting_restart', 'stopping')",
        params![registration_id],
        |row| row.get(0),
    )
    .map_err(DbError::from)
}

pub(crate) fn load_record_conn(
    conn: &Connection,
    registration_id: &str,
) -> Result<Option<RegistrationRecord>, DbError> {
    let sql = format!("SELECT {RECORD_COLUMNS} FROM registered_scripts r WHERE r.id = ?1");
    conn.query_row(&sql, params![registration_id], |row| {
        let kind_raw: String = row.get(5)?;
        let kind = kind_from_str(&kind_raw).ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                5,
                rusqlite::types::Type::Text,
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("unknown registration kind `{kind_raw}`"),
                )),
            )
        })?;
        Ok(RegistrationRecord {
            id: row.get(0)?,
            path: row.get(1)?,
            manifest_id: row.get(2)?,
            name: row.get(3)?,
            version: row.get(4)?,
            kind,
            protocol_version: row.get(6)?,
            manifest_json: row.get(7)?,
            trusted: row.get::<_, i64>(8)? != 0,
            auto_start: row.get::<_, i64>(9)? != 0,
            available: row.get::<_, i64>(10)? != 0,
            package_generation: row.get(11)?,
            package_fingerprint: row.get(12)?,
            negotiation_summary: row.get(13)?,
            authorization_revision: row.get(14)?,
            kv_version: row.get(15)?,
            removed_at: row.get(16)?,
            task_definition_id: row.get(17)?,
            service_definition_id: row.get(18)?,
        })
    })
    .optional()
    .map_err(DbError::from)
}

fn record_from_read_row(row: &ReadRow) -> Result<RegistrationRecord, RegistrationError> {
    let required_str = |key: &str| -> Result<String, RegistrationError> {
        row.get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                RegistrationError::new(
                    RegistrationErrorCode::Storage,
                    format!("registration row is missing column `{key}`"),
                )
            })
    };
    let optional_str = |key: &str| -> Option<String> {
        row.get(key).and_then(Value::as_str).map(str::to_owned)
    };
    let optional_i64 = |key: &str| -> Option<i64> { row.get(key).and_then(Value::as_i64) };
    let required_i64 = |key: &str| -> Result<i64, RegistrationError> {
        optional_i64(key).ok_or_else(|| {
            RegistrationError::new(
                RegistrationErrorCode::Storage,
                format!("registration row is missing integer column `{key}`"),
            )
        })
    };
    let kind_raw = required_str("kind")?;
    let kind = kind_from_str(&kind_raw).ok_or_else(|| {
        RegistrationError::new(
            RegistrationErrorCode::Storage,
            format!("unknown registration kind `{kind_raw}`"),
        )
    })?;
    Ok(RegistrationRecord {
        id: required_str("id")?,
        path: required_str("path")?,
        manifest_id: required_str("manifest_id")?,
        name: required_str("name")?,
        version: optional_str("version"),
        kind,
        protocol_version: optional_i64("protocol_version"),
        manifest_json: optional_str("manifest_json"),
        trusted: required_i64("trusted")? != 0,
        auto_start: required_i64("auto_start")? != 0,
        available: required_i64("available")? != 0,
        package_generation: required_i64("package_generation")?,
        package_fingerprint: optional_str("package_fingerprint"),
        negotiation_summary: optional_str("negotiation_summary"),
        authorization_revision: required_i64("authorization_revision")?,
        kv_version: required_i64("kv_version")?,
        removed_at: optional_str("removed_at"),
        task_definition_id: optional_str("task_definition_id"),
        service_definition_id: optional_str("service_definition_id"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::db::ReadRow;
    use rusqlite::params;
    use serde_json::{json, Value};
    use std::fs;
    use std::process::Command;
    use uuid::Uuid;

    struct TempPackage {
        root: PathBuf,
    }

    impl TempPackage {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "pm-registration-{label}-{}",
                Uuid::new_v4()
            ));
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn write_file(&self, rel: &str, content: &str) {
            let path = self.root.join(rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, content).unwrap();
        }

        fn write_manifest(&self, manifest: &Value) {
            self.write_file("manifest.json", &manifest.to_string());
        }

        fn remove(&self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl Drop for TempPackage {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn task_manifest(id: &str, version: &str) -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.0",
            "id": id,
            "name": format!("Task {id}"),
            "version": version,
            "kind": "task",
            "entry": {
                "executable": "./run.exe",
                "args": ["--one"],
                "workingDirectory": "."
            }
        })
    }

    fn service_manifest(id: &str, version: &str) -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.0",
            "id": id,
            "name": format!("Service {id}"),
            "version": version,
            "kind": "service",
            "entry": {
                "executable": "./run.exe",
                "args": ["serve"],
                "workingDirectory": "."
            }
        })
    }

    fn theme_plugin_manifest(id: &str, version: &str) -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.2",
            "id": id,
            "name": format!("Plugin {id}"),
            "version": version,
            "kind": "plugin",
            "contributions": {
                "themes": [{
                    "id": "neon",
                    "name": "Neon",
                    "appearance": "dark",
                    "extends": "cyberpunk-2077",
                    "file": "themes/neon.json"
                }]
            }
        })
    }

    fn action_plugin_manifest(id: &str, version: &str, action_args: Value) -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.2",
            "id": id,
            "name": format!("Plugin {id}"),
            "version": version,
            "kind": "plugin",
            "permissions": ["actions"],
            "actions": [{
                "id": "act",
                "label": "Act",
                "executable": "./run.exe",
                "args": action_args,
                "workingDirectory": "."
            }],
            "contributions": {
                "sidebarPages": [{
                    "id": "main",
                    "title": "Main",
                    "renderer": "declarative",
                    "actionId": "act"
                }]
            }
        })
    }

    fn task_package(id: &str, version: &str) -> TempPackage {
        let pkg = TempPackage::new("task");
        pkg.write_manifest(&task_manifest(id, version));
        pkg.write_file("run.exe", "");
        pkg
    }

    fn service_package(id: &str, version: &str) -> TempPackage {
        let pkg = TempPackage::new("service");
        pkg.write_manifest(&service_manifest(id, version));
        pkg.write_file("run.exe", "");
        pkg
    }

    fn theme_plugin_package(id: &str, version: &str) -> TempPackage {
        let pkg = TempPackage::new("plugin");
        pkg.write_manifest(&theme_plugin_manifest(id, version));
        pkg.write_file(
            "themes/neon.json",
            r##"{"schemaVersion":1,"name":"Neon","appearance":"dark","extends":"cyberpunk-2077","colors":{"bg.canvas":"#0d0e17","text.primary":"#e6f1ff"}}"##,
        );
        pkg
    }

    fn action_plugin_package(id: &str, version: &str, action_args: Value) -> TempPackage {
        let pkg = TempPackage::new("plugin-action");
        pkg.write_manifest(&action_plugin_manifest(id, version, action_args));
        pkg.write_file("run.exe", "");
        pkg
    }

    fn service(db: &Database) -> RegistrationService<'_> {
        RegistrationService::new(db)
    }

    fn register_ok(service: &RegistrationService<'_>, dir: &Path) -> RegistrationRecord {
        service
            .register(RegisterRequest::new(dir).with_trust_confirmed(true))
            .unwrap_or_else(|e| panic!("registration must succeed: {e}"))
    }

    fn count(db: &Database, table: &str) -> i64 {
        let rows = db
            .read_json(&format!("SELECT COUNT(*) AS n FROM {table}"), &[])
            .unwrap();
        rows[0]["n"].as_i64().unwrap()
    }

    fn activities(db: &Database) -> Vec<ReadRow> {
        db.read_json(
            "SELECT entity_type, entity_id, kind, message, payload_json
             FROM activities ORDER BY id",
            &[],
        )
        .unwrap()
    }

    fn latest_activity_kind(db: &Database) -> String {
        let rows = activities(db);
        rows.last()
            .and_then(|r| r.get("kind"))
            .and_then(Value::as_str)
            .expect("activity row")
            .to_string()
    }

    fn task_definition_row(db: &Database, registration_id: &str) -> ReadRow {
        let reg: &dyn rusqlite::ToSql = &registration_id;
        db.read_json(
            "SELECT timeout_seconds, max_retries, retry_interval_seconds,
                    stop_grace_seconds, overlap_policy, max_parallel_executions
             FROM task_definitions WHERE registration_id = ?1",
            &[reg],
        )
        .unwrap()
        .into_iter()
        .next()
        .expect("task definition row")
    }

    fn service_definition_row(db: &Database, registration_id: &str) -> ReadRow {
        let reg: &dyn rusqlite::ToSql = &registration_id;
        db.read_json(
            "SELECT ready_timeout_seconds, max_restarts, auto_restart_enabled,
                    restart_backoff_seconds_json, stable_reset_seconds,
                    stop_grace_seconds
             FROM service_definitions WHERE registration_id = ?1",
            &[reg],
        )
        .unwrap()
        .into_iter()
        .next()
        .expect("service definition row")
    }

    fn add_failing_activity_trigger(db: &Database) {
        db.with_write_txn(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER fail_activity BEFORE INSERT ON activities
                 BEGIN SELECT RAISE(ABORT, 'activity failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn drop_failing_activity_trigger(db: &Database) {
        db.with_write_txn(|tx| {
            tx.execute_batch("DROP TRIGGER fail_activity;")?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn precheck_validates_package_and_trust_is_required_before_any_write() {
        let db = Database::open_in_memory().unwrap();
        let svc = service(&db);
        let pkg = task_package("home.example.backup", "1.0.0");

        let preview = svc.precheck(&pkg.root).unwrap();
        assert_eq!(preview.manifest_id, "home.example.backup");
        assert_eq!(preview.kind, ScriptKind::Task);
        assert_eq!(preview.version, "1.0.0");
        assert_eq!(preview.protocol_version, "1.0");
        assert_eq!(preview.negotiated_core, "1.0");
        assert!(preview.requires_trust_confirmation);
        assert!(preview.path_conflict.is_none());
        assert!(preview.manifest_id_conflict.is_none());
        assert!(!preview.canonical_path.starts_with(r"\\?\"));
        assert!(preview.package_fingerprint.starts_with("sha256:"));
        assert!(preview.manifest_json.contains("home.example.backup"));
        assert_eq!(db.current_revision().unwrap(), 0);
        assert_eq!(count(&db, "registered_scripts"), 0);

        let err = svc
            .register(RegisterRequest::new(&pkg.root).with_trust_confirmed(false))
            .unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::TrustRequired);
        assert_eq!(count(&db, "registered_scripts"), 0);
        assert_eq!(count(&db, "task_definitions"), 0);
        assert_eq!(count(&db, "activities"), 0);
        assert_eq!(db.current_revision().unwrap(), 0);

        let missing = std::env::temp_dir().join(format!("pm-missing-{}", Uuid::new_v4()));
        assert_eq!(
            svc.precheck(&missing).unwrap_err().code,
            RegistrationErrorCode::InvalidDirectory
        );
    }

    #[test]
    fn precheck_rejects_incompatible_protocol_and_missing_capabilities_without_writes() {
        let db = Database::open_in_memory().unwrap();
        let svc = service(&db);

        let incompatible = TempPackage::new("incompatible");
        let mut manifest = task_manifest("home.example.incompatible", "1.0.0");
        manifest["protocolVersion"] = json!("2.0");
        incompatible.write_manifest(&manifest);
        incompatible.write_file("run.exe", "");
        assert_eq!(
            svc.precheck(&incompatible.root).unwrap_err().code,
            RegistrationErrorCode::IncompatibleProtocol
        );

        let missing_cap = TempPackage::new("missing-cap");
        let mut manifest = task_manifest("home.example.cap", "1.0.0");
        manifest["manifestVersion"] = json!(2);
        manifest["protocolVersion"] = json!("1.3");
        manifest["requiredCapabilities"] = json!(["does.notexist@1.0"]);
        missing_cap.write_manifest(&manifest);
        missing_cap.write_file("run.exe", "");
        let err = svc.precheck(&missing_cap.root).unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::MissingCapability);
        assert!(err.missing.iter().any(|m| m.contains("does.notexist@1.0")));
        assert_eq!(count(&db, "registered_scripts"), 0);
        assert_eq!(db.current_revision().unwrap(), 0);
    }

    #[test]
    fn canonical_path_and_manifest_id_conflicts_are_independent() {
        let db = Database::open_in_memory().unwrap();
        let svc = service(&db);
        let pkg = task_package("home.example.backup", "1.0.0");
        let first = register_ok(&svc, &pkg.root);
        let baseline_rev = db.current_revision().unwrap();
        assert_eq!(baseline_rev, 1);

        // Same canonical path, different manifest ID → path conflict only.
        pkg.write_manifest(&task_manifest("home.example.other", "1.0.0"));
        let preview = svc.precheck(&pkg.root).unwrap();
        assert!(preview.path_conflict.is_some());
        assert!(preview.manifest_id_conflict.is_none());
        let err = svc
            .register(RegisterRequest::new(&pkg.root).with_trust_confirmed(true))
            .unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::PathConflict);
        assert_eq!(err.conflicts_with.as_deref(), Some(first.id.as_str()));
        assert_eq!(count(&db, "registered_scripts"), 1);
        assert_eq!(db.current_revision().unwrap(), baseline_rev);

        // Different canonical path, same manifest ID → manifest ID conflict only.
        pkg.write_manifest(&task_manifest("home.example.backup", "1.0.0"));
        let other_dir = task_package("home.example.backup", "1.0.0");
        let preview = svc.precheck(&other_dir.root).unwrap();
        assert!(preview.path_conflict.is_none());
        assert!(preview.manifest_id_conflict.is_some());
        let err = svc
            .register(RegisterRequest::new(&other_dir.root).with_trust_confirmed(true))
            .unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::ManifestIdConflict);
        assert_eq!(err.conflicts_with.as_deref(), Some(first.id.as_str()));
        assert_eq!(count(&db, "registered_scripts"), 1);
        assert_eq!(db.current_revision().unwrap(), baseline_rev);
    }

    #[test]
    fn missing_directory_marks_registration_unavailable_and_preserves_row() {
        let db = Database::open_in_memory().unwrap();
        let svc = service(&db);
        let pkg = task_package("home.example.backup", "1.0.0");
        let record = register_ok(&svc, &pkg.root);
        let generation = record.package_generation;

        pkg.remove();
        let rev_before = db.current_revision().unwrap();
        let err = svc.reload(&record.id, false).unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::InvalidDirectory);
        let after = svc.get(&record.id).unwrap().unwrap();
        assert!(!after.available, "lost directory must mark available = 0");
        assert_eq!(after.path, record.path);
        assert_eq!(after.manifest_id, record.manifest_id);
        assert_eq!(after.manifest_json, record.manifest_json);
        assert_eq!(after.package_generation, generation);
        assert_eq!(db.current_revision().unwrap(), rev_before + 1);
        assert_eq!(latest_activity_kind(&db), "registration_unavailable");

        // Restoring the same package makes it available again.
        pkg.write_manifest(&task_manifest("home.example.backup", "1.0.0"));
        pkg.write_file("run.exe", "");
        let restored = svc.reload(&record.id, false).unwrap();
        assert!(restored.available);
        assert_eq!(restored.package_generation, generation);
        assert_eq!(latest_activity_kind(&db), "registration_available");
    }

    #[test]
    fn relocate_rechecks_identity_and_requires_trust_reconfirmation() {
        let db = Database::open_in_memory().unwrap();
        let svc = service(&db);
        let original = task_package("home.example.backup", "1.0.0");
        let record = register_ok(&svc, &original.root);
        let old_generation = record.package_generation;
        let old_rev = db.current_revision().unwrap();

        // Different manifest ID in the new directory is rejected in place.
        let wrong_id = task_package("home.example.other", "1.0.0");
        let err = svc.relocate(&record.id, &wrong_id.root, true).unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::IdentityChanged);
        assert_eq!(svc.get(&record.id).unwrap().unwrap().path, record.path);
        assert_eq!(db.current_revision().unwrap(), old_rev);

        // Same ID but different kind is also incompatible in place.
        let wrong_kind = service_package("home.example.backup", "1.0.0");
        let err = svc.relocate(&record.id, &wrong_kind.root, true).unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::IdentityChanged);
        assert_eq!(svc.get(&record.id).unwrap().unwrap().path, record.path);

        // Same identity relocated without trust confirmation is refused.
        let moved = task_package("home.example.backup", "1.1.0");
        let err = svc.relocate(&record.id, &moved.root, false).unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::TrustRequired);
        assert_eq!(svc.get(&record.id).unwrap().unwrap().path, record.path);

        let relocated = svc.relocate(&record.id, &moved.root, true).unwrap();
        assert_eq!(
            relocated.path,
            fs::canonicalize(&moved.root)
                .unwrap()
                .to_string_lossy()
                .trim_start_matches(r"\\?\")
        );
        assert_eq!(relocated.version.as_deref(), Some("1.1.0"));
        assert!(relocated.trusted);
        assert!(relocated.available);
        assert_eq!(relocated.package_generation, old_generation + 1);
        assert!(relocated.manifest_json.as_deref().unwrap().contains("1.1.0"));
        assert_eq!(latest_activity_kind(&db), "registration_relocated");
        assert_eq!(db.current_revision().unwrap(), old_rev + 1);
    }

    #[test]
    fn archive_is_soft_delete_and_reregistration_gets_new_uuid() {
        let db = Database::open_in_memory().unwrap();
        let svc = service(&db);
        let pkg = task_package("home.example.backup", "1.0.0");
        let first = register_ok(&svc, &pkg.root);
        let old_definition = first.task_definition_id.clone().unwrap();
        let rev_before = db.current_revision().unwrap();

        svc.archive(&first.id).unwrap();
        let archived = svc.get(&first.id).unwrap().unwrap();
        assert!(archived.removed_at.is_some());
        assert_eq!(archived.name, first.name);
        assert_eq!(archived.kind, ScriptKind::Task);
        assert_eq!(latest_activity_kind(&db), "registration_archived");
        assert_eq!(db.current_revision().unwrap(), rev_before + 1);
        assert_eq!(count(&db, "registered_scripts"), 1, "archive keeps history");

        // Same path and manifest ID may be registered again with a new UUID.
        let second = register_ok(&svc, &pkg.root);
        assert_ne!(second.id, first.id);
        assert!(second.removed_at.is_none());
        assert_ne!(
            second.task_definition_id.as_deref(),
            Some(old_definition.as_str()),
            "re-registration creates fresh task definition"
        );
        assert_eq!(count(&db, "registered_scripts"), 2);
        let old = svc.get(&first.id).unwrap().unwrap();
        assert!(old.removed_at.is_some());
        assert_eq!(old.name, first.name);
        assert_eq!(old.kind, ScriptKind::Task);
    }

    #[test]
    fn archive_rejects_active_task_execution_and_running_service() {
        let db = Database::open_in_memory().unwrap();
        let svc = service(&db);
        let ts = "2026-01-01T00:00:00.000Z";

        let task_pkg = task_package("home.example.backup", "1.0.0");
        let task = register_ok(&svc, &task_pkg.root);
        let task_def = task.task_definition_id.clone().unwrap();
        let task_id = task.id.clone();
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO task_requests
                     (id, registration_id, trigger_type, principal_type, principal_id,
                      package_generation, outcome, status, created_at, updated_at)
                 VALUES ('r1', ?1, 'manual', 'user', 'local-user', 1, 'started', 'started', ?2, ?2)",
                params![task_id, ts],
            )?;
            tx.execute(
                "INSERT INTO executions
                     (id, task_id, request_id, state, created_at, updated_at)
                 VALUES ('ex1', ?1, 'r1', 'running', ?2, ?2)",
                params![task_def, ts],
            )?;
            tx.execute(
                "UPDATE task_requests SET execution_id = 'ex1' WHERE id = 'r1'",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        let err = svc.archive(&task.id).unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::ActiveRuns);
        assert!(svc.get(&task.id).unwrap().unwrap().removed_at.is_none());

        db.with_write_txn(|tx| {
            tx.execute("UPDATE executions SET state = 'succeeded' WHERE id = 'ex1'", [])?;
            Ok(())
        })
        .unwrap();
        svc.archive(&task.id).unwrap();
        assert!(svc.get(&task.id).unwrap().unwrap().removed_at.is_some());

        // Running service session also blocks removal until stopped.
        let service_pkg = service_package("home.example.web", "1.0.0");
        let svc_rec = register_ok(&svc, &service_pkg.root);
        let service_def = svc_rec.service_definition_id.clone().unwrap();
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO service_sessions
                     (id, service_id, trigger_type, state, created_at, updated_at)
                 VALUES ('sess1', ?1, 'manual', 'ready', ?2, ?2)",
                params![service_def, ts],
            )?;
            Ok(())
        })
        .unwrap();
        let err = svc.archive(&svc_rec.id).unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::ActiveRuns);
        assert!(svc.get(&svc_rec.id).unwrap().unwrap().removed_at.is_none());

        db.with_write_txn(|tx| {
            tx.execute("UPDATE service_sessions SET state = 'stopped' WHERE id = 'sess1'", [])?;
            Ok(())
        })
        .unwrap();
        svc.archive(&svc_rec.id).unwrap();
        assert!(svc.get(&svc_rec.id).unwrap().unwrap().removed_at.is_some());
    }

    #[test]
    fn package_change_re_evaluates_trust_and_keeps_last_snapshot_until_confirmed() {
        let db = Database::open_in_memory().unwrap();
        let svc = service(&db);
        let pkg = task_package("home.example.backup", "1.0.0");
        let record = register_ok(&svc, &pkg.root);
        let generation = record.package_generation;
        let old_snapshot = record.manifest_json.clone().unwrap();
        let old_fp = record.package_fingerprint.clone().unwrap();

        // Entry/action command change requires fresh trust confirmation.
        let mut changed = task_manifest("home.example.backup", "1.1.0");
        changed["entry"]["args"] = json!(["--two"]);
        pkg.write_manifest(&changed);
        let rev_before = db.current_revision().unwrap();

        let err = svc.reload(&record.id, false).unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::TrustRequired);
        let pending = svc.get(&record.id).unwrap().unwrap();
        assert!(!pending.trusted, "changed command withdraws trust");
        assert!(!pending.available, "changed package disables new admission");
        assert_eq!(pending.manifest_json.as_deref(), Some(old_snapshot.as_str()));
        assert_eq!(pending.package_fingerprint.as_deref(), Some(old_fp.as_str()));
        assert_eq!(pending.package_generation, generation);
        assert_eq!(latest_activity_kind(&db), "registration_trust_required");
        assert_eq!(db.current_revision().unwrap(), rev_before + 1);

        let updated = svc.reload(&record.id, true).unwrap();
        assert!(updated.trusted);
        assert!(updated.available);
        assert_eq!(updated.version.as_deref(), Some("1.1.0"));
        assert!(updated.manifest_json.as_deref().unwrap().contains("--two"));
        assert_ne!(updated.package_fingerprint.as_deref(), Some(old_fp.as_str()));
        assert_eq!(updated.package_generation, generation + 1);
        assert_eq!(latest_activity_kind(&db), "registration_package_updated");

        // A non-command metadata change reloads without re-confirming trust.
        let mut metadata_only = task_manifest("home.example.backup", "1.2.0");
        metadata_only["entry"]["args"] = json!(["--two"]);
        pkg.write_manifest(&metadata_only);
        let rev_before = db.current_revision().unwrap();
        let reloaded = svc.reload(&record.id, false).unwrap();
        assert!(reloaded.trusted);
        assert_eq!(reloaded.version.as_deref(), Some("1.2.0"));
        assert_eq!(reloaded.package_generation, generation + 2);
        assert_eq!(db.current_revision().unwrap(), rev_before + 1);

        // Manifest ID change is not an in-place upgrade: disable the item.
        let mut changed_id = task_manifest("home.example.renamed", "1.2.0");
        changed_id["entry"]["args"] = json!(["--two"]);
        pkg.write_manifest(&changed_id);
        let err = svc.reload(&record.id, true).unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::IdentityChanged);
        let disabled = svc.get(&record.id).unwrap().unwrap();
        assert!(!disabled.available);
        assert!(!disabled.trusted);
        assert!(disabled
            .manifest_json
            .as_deref()
            .unwrap()
            .contains("home.example.backup"));
        assert_eq!(latest_activity_kind(&db), "registration_identity_changed");
    }

    #[test]
    fn registration_copies_explicit_policies_and_manifest_snapshot() {
        let db = Database::open_in_memory().unwrap();
        let svc = service(&db);
        let task_pkg = task_package("home.example.backup", "1.0.0");
        let task = register_ok(&svc, &task_pkg.root);

        let task_def = task_definition_row(&db, &task.id);
        assert!(task_def["timeout_seconds"].is_null());
        assert_eq!(task_def["max_retries"].as_i64(), Some(0));
        assert_eq!(task_def["retry_interval_seconds"].as_i64(), Some(30));
        assert_eq!(task_def["stop_grace_seconds"].as_i64(), Some(10));
        assert_eq!(task_def["overlap_policy"].as_str(), Some("skip"));
        assert_eq!(task_def["max_parallel_executions"].as_i64(), Some(4));
        assert_eq!(count(&db, "service_definitions"), 0);
        assert_eq!(task.package_generation, 1);
        assert!(task.manifest_json.as_deref().unwrap().contains("\"kind\":\"task\""));
        let negotiation: Value =
            serde_json::from_str(task.negotiation_summary.as_deref().unwrap()).unwrap();
        assert_eq!(negotiation["core"], "1.0");
        assert!(negotiation["capabilities"].is_array());
        assert!(negotiation["missingOptional"].is_array());

        let service_pkg = service_package("home.example.web", "2.0.0");
        let policy = ServicePolicy {
            auto_start: true,
            ready_timeout_seconds: 45,
            max_restarts: 2,
            restart_backoff_seconds: vec![3, 7],
            auto_restart_enabled: true,
            stable_reset_seconds: 120,
            stop_grace_seconds: 20,
        };
        let service_rec = svc
            .register(
                RegisterRequest::new(&service_pkg.root)
                    .with_trust_confirmed(true)
                    .with_display_name("Web Server")
                    .with_service_policy(policy),
            )
            .unwrap();
        assert_eq!(service_rec.name, "Web Server");
        assert!(service_rec.auto_start);
        assert_eq!(count(&db, "task_definitions"), 1);
        let svc_def = service_definition_row(&db, &service_rec.id);
        assert_eq!(svc_def["ready_timeout_seconds"].as_i64(), Some(45));
        assert_eq!(svc_def["max_restarts"].as_i64(), Some(2));
        assert_eq!(svc_def["auto_restart_enabled"].as_i64(), Some(1));
        assert_eq!(
            svc_def["restart_backoff_seconds_json"].as_str(),
            Some("[3,7]")
        );
        assert_eq!(svc_def["stable_reset_seconds"].as_i64(), Some(120));
        assert_eq!(svc_def["stop_grace_seconds"].as_i64(), Some(20));

        // Wrong-kind policy is refused without writes.
        let err = svc
            .register(
                RegisterRequest::new(&task_pkg.root)
                    .with_trust_confirmed(true)
                    .with_service_policy(ServicePolicy::default()),
            )
            .unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::InvalidPolicy);
        let bad_task_policy = TaskPolicy {
            max_parallel_executions: 17,
            ..TaskPolicy::default()
        };
        let other = task_package("home.example.invalid-policy", "1.0.0");
        let err = svc
            .register(
                RegisterRequest::new(&other.root)
                    .with_trust_confirmed(true)
                    .with_task_policy(bad_task_policy),
            )
            .unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::InvalidPolicy);
        assert_eq!(count(&db, "registered_scripts"), 2);
    }

    #[test]
    fn plugins_register_without_process_definitions_and_action_changes_recheck_trust() {
        let db = Database::open_in_memory().unwrap();
        let svc = service(&db);
        let theme_pkg = theme_plugin_package("home.example.theme", "1.0.0");
        let theme = register_ok(&svc, &theme_pkg.root);
        assert_eq!(theme.kind, ScriptKind::Plugin);
        assert!(theme.trusted);
        assert!(theme.available);
        assert!(theme.task_definition_id.is_none());
        assert!(theme.service_definition_id.is_none());
        assert!(theme.manifest_json.as_deref().unwrap().contains("themes"));
        assert_eq!(count(&db, "task_definitions"), 0);
        assert_eq!(count(&db, "service_definitions"), 0);

        // Plugin action command changes also require re-confirmed trust.
        let action_pkg = action_plugin_package("home.example.action", "1.0.0", json!(["--a"]));
        let action = register_ok(&svc, &action_pkg.root);
        assert_eq!(action.kind, ScriptKind::Plugin);
        let generation = action.package_generation;
        action_pkg.write_manifest(&action_plugin_manifest(
            "home.example.action",
            "1.0.0",
            json!(["--b"]),
        ));
        let err = svc.reload(&action.id, false).unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::TrustRequired);
        let confirmed = svc.reload(&action.id, true).unwrap();
        assert!(confirmed.trusted);
        assert!(confirmed.available);
        assert_eq!(confirmed.package_generation, generation + 1);

        // Plugins must not declare a process entry.
        let bad_plugin = TempPackage::new("bad-plugin");
        let mut manifest = theme_plugin_manifest("home.example.bad", "1.0.0");
        manifest["entry"] = json!({
            "executable": "./run.exe",
            "args": [],
            "workingDirectory": "."
        });
        bad_plugin.write_manifest(&manifest);
        bad_plugin.write_file("run.exe", "");
        bad_plugin.write_file(
            "themes/neon.json",
            r##"{"schemaVersion":1,"name":"Neon","appearance":"dark","extends":"cyberpunk-2077","colors":{}}"##,
        );
        assert_eq!(
            svc.precheck(&bad_plugin.root).unwrap_err().code,
            RegistrationErrorCode::InvalidManifest
        );

        // Archived plugin re-registration gets a new UUID and keeps old history.
        svc.archive(&theme.id).unwrap();
        let reregistered = register_ok(&svc, &theme_pkg.root);
        assert_ne!(reregistered.id, theme.id);
        assert!(svc.get(&theme.id).unwrap().unwrap().removed_at.is_some());
    }

    #[test]
    fn activity_and_revision_commit_atomically_and_roll_back_on_failure() {
        let db = Database::open_in_memory().unwrap();
        let svc = service(&db);
        let first_pkg = task_package("home.example.first", "1.0.0");
        let first = register_ok(&svc, &first_pkg.root);
        assert_eq!(db.current_revision().unwrap(), 1);
        assert_eq!(count(&db, "activities"), 1);
        let activity = &activities(&db)[0];
        assert_eq!(activity["entity_type"].as_str(), Some("task"));
        assert_eq!(activity["entity_id"].as_str(), Some(first.id.as_str()));
        assert_eq!(activity["kind"].as_str(), Some("registration_created"));

        // Any failure in the transaction rolls back registration, policy,
        // definition, Activity and the revision bump together.
        add_failing_activity_trigger(&db);
        let rev_before = db.current_revision().unwrap();
        let second_pkg = task_package("home.example.second", "1.0.0");
        let err = svc
            .register(RegisterRequest::new(&second_pkg.root).with_trust_confirmed(true))
            .unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::Storage);
        assert_eq!(count(&db, "registered_scripts"), 1);
        assert_eq!(count(&db, "task_definitions"), 1);
        assert_eq!(count(&db, "activities"), 1);
        assert_eq!(db.current_revision().unwrap(), rev_before);

        drop_failing_activity_trigger(&db);
        let second = register_ok(&svc, &second_pkg.root);
        assert_eq!(count(&db, "registered_scripts"), 2);
        assert_eq!(count(&db, "activities"), 2);
        let rev_after_second = db.current_revision().unwrap();
        assert!(rev_after_second > rev_before);

        // Failed archive also rolls back its soft delete, Activity and revision.
        add_failing_activity_trigger(&db);
        let rev_before_archive = db.current_revision().unwrap();
        let err = svc.archive(&second.id).unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::Storage);
        assert!(svc.get(&second.id).unwrap().unwrap().removed_at.is_none());
        assert_eq!(count(&db, "activities"), 2);
        assert_eq!(db.current_revision().unwrap(), rev_before_archive);

        drop_failing_activity_trigger(&db);
        let rev_before_successful_archive = db.current_revision().unwrap();
        svc.archive(&second.id).unwrap();
        assert!(svc.get(&second.id).unwrap().unwrap().removed_at.is_some());
        assert_eq!(count(&db, "activities"), 3);
        assert_eq!(
            db.current_revision().unwrap(),
            rev_before_successful_archive + 1,
            "a single transaction bumps revision exactly once"
        );
        // sanity: setup helper writes are not counted as part of archive
        assert!(svc.get(&first.id).unwrap().unwrap().removed_at.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn real_windows_junction_resolves_to_canonical_target_path() {
        struct JunctionFixture {
            root: PathBuf,
            real: PathBuf,
            link: PathBuf,
            created: bool,
        }
        impl Drop for JunctionFixture {
            fn drop(&mut self) {
                // Remove the junction itself first — never traverse into the
                // target through it — then remove the private fixture root.
                if self.created && self.link.exists() {
                    let _ = fs::remove_dir(&self.link);
                }
                let _ = fs::remove_dir_all(&self.root);
            }
        }

        let root = std::env::temp_dir().join(format!(
            "pm-registration-junction-{}",
            Uuid::new_v4()
        ));
        let real = root.join("real-package");
        let link = root.join("junction-package");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("manifest.json"), task_manifest("home.example.junction", "1.0.0").to_string()).unwrap();
        fs::write(real.join("run.exe"), "").unwrap();

        let output = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&real)
            .output();
        let output = match output {
            Ok(output) => output,
            Err(err) => {
                eprintln!("junction fixture creation unsupported: {err}");
                let _ = fs::remove_dir_all(&root);
                return;
            }
        };
        if !output.status.success() {
            eprintln!(
                "junction fixture creation unsupported (status {:?}): {}{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let _ = fs::remove_dir_all(&root);
            return;
        }
        let fixture = JunctionFixture {
            root,
            real: real.clone(),
            link: link.clone(),
            created: true,
        };

        let canonical_real = fs::canonicalize(&fixture.real).unwrap();
        let canonical_link = fs::canonicalize(&fixture.link).unwrap();
        assert_eq!(
            canonical_real, canonical_link,
            "real Windows junction must canonicalize to its target fixture"
        );

        let db = Database::open_in_memory().unwrap();
        let svc = service(&db);
        let record = register_ok(&svc, &fixture.link);
        let expected = canonical_real
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_string();
        assert_eq!(
            record.path, expected,
            "registration must persist the canonical target, not the junction path"
        );
        assert_ne!(
            record.path,
            fixture.link.to_string_lossy().to_string(),
            "stored path must not be the junction alias"
        );

        // Looking at the same package through the real path reports the
        // canonical path conflict as well as the duplicate manifest ID.
        let preview = svc.precheck(&fixture.real).unwrap();
        let path_conflict = preview.path_conflict.expect("canonical path conflict");
        assert_eq!(path_conflict.registration_id, record.id);
        assert!(preview.manifest_id_conflict.is_some());
    }
}
