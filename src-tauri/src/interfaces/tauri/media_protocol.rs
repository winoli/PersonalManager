
use crate::application::plugins::PluginHostService;
use crate::infrastructure::db::Database;
use crate::protocol::manifest_loader::{parse_manifest_bytes, HostSupport};
use crate::protocol::path_resolver::{resolve_package_path, validate_local_drive_absolute_path};
use crate::runtime::media_token::{
    MediaFileIdentity, MediaKind, MediaTokenSpec, MediaTokenStore, MEDIA_PROBE_BYTES,
    MEDIA_TOKEN_HEX_LEN,
};
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::http::{header, Method, Request, Response, StatusCode};

pub const PM_PLUGIN_SCHEME: &str = "pm-plugin";
pub const PM_MEDIA_SCHEME: &str = "pm-media";
pub const PM_PLUGIN_HOST: &str = "pm-plugin.localhost";
pub const PM_MEDIA_HOST: &str = "pm-media.localhost";
#[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
pub const HOST_BRIDGE_PATH: &str = "/_host/pm-bridge.js";
pub const HOST_BRIDGE_JS: &str = include_str!("../../../resources/pm-bridge.js");

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct MediaResolution {
    pub url: String,
    pub mime_type: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaResolveErrorCode {
    InvalidArgument,
    Forbidden,
    NotFound,
    Internal,
}

impl MediaResolveErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidArgument => "invalid_argument",
            Self::Forbidden => "forbidden",
            Self::NotFound => "not_found",
            Self::Internal => "internal_error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaResolveError {
    pub code: MediaResolveErrorCode,
    pub message: String,
}

pub struct MediaProtocol {
    db: Arc<Database>,
    tokens: Arc<MediaTokenStore>,
}

impl MediaProtocol {
    pub fn new(db: Arc<Database>) -> Self {
        Self::with_tokens(db, Arc::new(MediaTokenStore::new()))
    }

    pub fn with_tokens(db: Arc<Database>, tokens: Arc<MediaTokenStore>) -> Self {
        Self { db, tokens }
    }

    pub fn tokens(&self) -> &Arc<MediaTokenStore> {
        &self.tokens
    }

    pub fn resolve_media(
        &self,
        registration_id: &str,
        local_path: &str,
    ) -> Result<MediaResolution, MediaResolveError> {
        if validate_local_drive_absolute_path(local_path).is_err() {
            return Err(media_error(
                MediaResolveErrorCode::InvalidArgument,
                "localPath must be a local drive absolute path",
            ));
        }
        let detail = PluginHostService::new(&self.db)
            .package_detail(registration_id)
            .map_err(|_| {
                media_error(
                    MediaResolveErrorCode::Forbidden,
                    "registration is not an available plugin",
                )
            })?;
        if detail.kind != "plugin"
            || !detail.trusted
            || !detail.available
            || !detail
                .permissions
                .iter()
                .any(|permission| permission == "media.read")
        {
            return Err(media_error(
                MediaResolveErrorCode::Forbidden,
                "media.read permission is required",
            ));
        }
        let package_root = std::fs::canonicalize(&detail.path).map_err(|_| {
            media_error(
                MediaResolveErrorCode::Forbidden,
                "plugin package root cannot be resolved",
            )
        })?;
        let allowed_roots = allowed_roots(&detail.allowed_media_roots);
        let raw_path = Path::new(local_path);
        let canonical = match std::fs::canonicalize(raw_path) {
            Ok(path) => {
                let inside_roots = is_within_any(&path, &package_root, &allowed_roots);
                let owned_artifact = if inside_roots {
                    true
                } else {
                    self.path_is_owned_artifact(registration_id, &path)?
                };
                if !owned_artifact {
                    return Err(media_error(
                        MediaResolveErrorCode::Forbidden,
                        "path is outside the allowed media roots",
                    ));
                }
                path
            }
            Err(_) => {
                if nearest_existing_ancestor_is_allowed(raw_path, &package_root, &allowed_roots) {
                    return Err(media_error(
                        MediaResolveErrorCode::NotFound,
                        "media file was not found",
                    ));
                }
                return Err(media_error(
                    MediaResolveErrorCode::Forbidden,
                    "path is outside the allowed media roots",
                ));
            }
        };
        self.issue_media_resolution(registration_id, &canonical)
    }

    /// `pm.host.revealPath` (doc/03 搂27.3): a local drive absolute path that
    /// exists and stays inside the package root, `allowedMediaRoots`, or an
    /// artifact produced by this registration's own runs. Requires `host.open`.
    pub fn validate_reveal_path(
        &self,
        registration_id: &str,
        local_path: &str,
    ) -> Result<PathBuf, MediaResolveError> {
        if validate_local_drive_absolute_path(local_path).is_err() {
            return Err(media_error(
                MediaResolveErrorCode::InvalidArgument,
                "localPath must be a local drive absolute path",
            ));
        }
        let detail = PluginHostService::new(&self.db)
            .package_detail(registration_id)
            .map_err(|_| {
                media_error(
                    MediaResolveErrorCode::Forbidden,
                    "registration is not an available plugin",
                )
            })?;
        if detail.kind != "plugin"
            || !detail.trusted
            || !detail.available
            || !detail
                .permissions
                .iter()
                .any(|permission| permission == "host.open")
        {
            return Err(media_error(
                MediaResolveErrorCode::Forbidden,
                "host.open permission is required",
            ));
        }
        let package_root = std::fs::canonicalize(&detail.path).map_err(|_| {
            media_error(
                MediaResolveErrorCode::Forbidden,
                "plugin package root cannot be resolved",
            )
        })?;
        let allowed_roots = allowed_roots(&detail.allowed_media_roots);
        let raw_path = Path::new(local_path);
        match std::fs::canonicalize(raw_path) {
            Ok(path) => {
                let inside_roots = is_within_any(&path, &package_root, &allowed_roots);
                let owned_artifact = if inside_roots {
                    true
                } else {
                    self.path_is_owned_artifact(registration_id, &path)?
                };
                if !owned_artifact {
                    return Err(media_error(
                        MediaResolveErrorCode::Forbidden,
                        "path is outside the allowed roots",
                    ));
                }
                Ok(path)
            }
            Err(_) => {
                if nearest_existing_ancestor_is_allowed(raw_path, &package_root, &allowed_roots) {
                    Err(media_error(
                        MediaResolveErrorCode::NotFound,
                        "path was not found",
                    ))
                } else {
                    Err(media_error(
                        MediaResolveErrorCode::Forbidden,
                        "path is outside the allowed roots",
                    ))
                }
            }
        }
    }

    /// `pm.media.resolveArtifact` (doc/03 搂28.4): only the last attempt's
    /// recorded single media file of an execution the caller may query, and
    /// only inside the caller's explicit `allowedMediaRoots`.
    pub fn resolve_artifact(
        &self,
        registration_id: &str,
        execution_id: &str,
        artifact_id: &str,
    ) -> Result<MediaResolution, MediaResolveError> {
        if execution_id.trim().is_empty() || artifact_id.trim().is_empty() {
            return Err(media_error(
                MediaResolveErrorCode::InvalidArgument,
                "executionId and artifactId must be non-empty",
            ));
        }
        let detail = PluginHostService::new(&self.db)
            .package_detail(registration_id)
            .map_err(|_| {
                media_error(
                    MediaResolveErrorCode::Forbidden,
                    "registration is not an available plugin",
                )
            })?;
        if detail.kind != "plugin" || !detail.trusted || !detail.available {
            return Err(media_error(
                MediaResolveErrorCode::Forbidden,
                "registration is not an available plugin",
            ));
        }
        if !detail
            .permissions
            .iter()
            .any(|permission| permission == "media.read")
        {
            return Err(media_error(
                MediaResolveErrorCode::Forbidden,
                "media.read permission is required",
            ));
        }
        if !detail
            .permissions
            .iter()
            .any(|permission| permission == "capabilities")
        {
            return Err(media_error(
                MediaResolveErrorCode::Forbidden,
                "capabilities permission is required",
            ));
        }
        if !self.plugin_has_bridge_preview(registration_id)? {
            return Err(media_error(
                MediaResolveErrorCode::Forbidden,
                "bridge.preview capability is required",
            ));
        }

        let execution_rows = self
            .db
            .read_json(
                "SELECT t.registration_id AS target_registration_id,
                        r.principal_type AS principal_type,
                        r.principal_id AS principal_id
                 FROM executions e
                 JOIN task_definitions t ON t.id = e.task_id
                 JOIN task_requests r ON r.id = e.request_id
                 WHERE e.id = ?1",
                &[&execution_id],
            )
            .map_err(|error| media_error(MediaResolveErrorCode::Internal, &error.to_string()))?;
        let Some(execution) = execution_rows.first() else {
            return Err(media_error(
                MediaResolveErrorCode::NotFound,
                "execution was not found",
            ));
        };
        let target_registration_id = row_str(execution, "target_registration_id");
        let principal_type = row_str(execution, "principal_type");
        let principal_id = row_str(execution, "principal_id");

        let grant_rows = self
            .db
            .read_json(
                "SELECT can_read, can_trigger
                 FROM caller_script_permissions
                 WHERE principal_type = 'plugin' AND principal_id = ?1
                   AND registration_id = ?2",
                &[&registration_id, &target_registration_id],
            )
            .map_err(|error| media_error(MediaResolveErrorCode::Internal, &error.to_string()))?;
        let (can_read, can_trigger) = grant_rows.first().map_or((false, false), |row| {
            (
                row.get("can_read").and_then(Value::as_i64).unwrap_or(0) != 0,
                row.get("can_trigger").and_then(Value::as_i64).unwrap_or(0) != 0,
            )
        });
        let own_run = principal_type == "plugin" && principal_id == registration_id;
        if !can_read && !(can_trigger && own_run) {
            return Err(media_error(
                MediaResolveErrorCode::Forbidden,
                "caller has no permission to query this execution",
            ));
        }

        let artifact_rows = self
            .db
            .read_json(
                "SELECT id, run_id, kind, path, available
                 FROM artifacts
                 WHERE id = ?1 AND execution_id = ?2",
                &[&artifact_id, &execution_id],
            )
            .map_err(|error| media_error(MediaResolveErrorCode::Internal, &error.to_string()))?;
        let Some(artifact) = artifact_rows.first() else {
            return Err(media_error(
                MediaResolveErrorCode::NotFound,
                "artifact was not found",
            ));
        };
        if row_str(artifact, "kind") != "file" {
            return Err(media_error(
                MediaResolveErrorCode::InvalidArgument,
                "artifact must reference a file",
            ));
        }
        if artifact.get("available").and_then(Value::as_i64).unwrap_or(0) == 0 {
            return Err(media_error(
                MediaResolveErrorCode::NotFound,
                "artifact file is not available",
            ));
        }
        let attempt_rows = self
            .db
            .read_json(
                "SELECT id FROM attempts
                 WHERE execution_id = ?1
                 ORDER BY attempt_no DESC, id DESC LIMIT 1",
                &[&execution_id],
            )
            .map_err(|error| media_error(MediaResolveErrorCode::Internal, &error.to_string()))?;
        let last_attempt_id = attempt_rows
            .first()
            .map(|row| row_str(row, "id"))
            .filter(|id| !id.is_empty());
        let run_id = artifact
            .get("run_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(run_id) = run_id {
            if last_attempt_id.as_deref() != Some(run_id.as_str()) {
                return Err(media_error(
                    MediaResolveErrorCode::NotFound,
                    "artifact is not recorded for the last attempt",
                ));
            }
        }

        let raw_path = row_str(artifact, "path");
        if validate_local_drive_absolute_path(&raw_path).is_err() {
            return Err(media_error(
                MediaResolveErrorCode::InvalidArgument,
                "artifact path must be a local drive absolute path",
            ));
        }
        let allowed = allowed_roots(&detail.allowed_media_roots);
        if allowed.is_empty() {
            return Err(media_error(
                MediaResolveErrorCode::Forbidden,
                "path is outside the allowed media roots",
            ));
        }
        let canonical = std::fs::canonicalize(&raw_path).map_err(|_| {
            media_error(MediaResolveErrorCode::NotFound, "media file was not found")
        })?;
        if !allowed
            .iter()
            .any(|root| path_is_within(root, &canonical))
        {
            return Err(media_error(
                MediaResolveErrorCode::Forbidden,
                "path is outside the allowed media roots",
            ));
        }
        self.issue_media_resolution(registration_id, &canonical)
    }

    fn issue_media_resolution(
        &self,
        registration_id: &str,
        canonical: &Path,
    ) -> Result<MediaResolution, MediaResolveError> {
        let metadata = std::fs::metadata(canonical).map_err(|_| {
            media_error(MediaResolveErrorCode::NotFound, "media file was not found")
        })?;
        if !metadata.is_file() {
            return Err(media_error(
                MediaResolveErrorCode::InvalidArgument,
                "media path must reference a file",
            ));
        }
        let kind = MediaKind::from_extension(canonical).ok_or_else(|| {
            media_error(
                MediaResolveErrorCode::InvalidArgument,
                "unsupported media extension",
            )
        })?;
        let probe = read_probe(canonical).map_err(|_| {
            media_error(MediaResolveErrorCode::NotFound, "media file cannot be read")
        })?;
        if !kind.matches_magic(&probe) {
            return Err(media_error(
                MediaResolveErrorCode::InvalidArgument,
                "file content does not match the media extension",
            ));
        }
        let size_bytes = metadata.len();
        let identity = MediaFileIdentity::from_metadata(&metadata);
        let issued = self.tokens.issue(MediaTokenSpec {
            registration_id: registration_id.to_string(),
            path: canonical.to_path_buf(),
            kind,
            size_bytes,
            identity,
        });
        Ok(MediaResolution {
            url: format!("http://{PM_MEDIA_HOST}/{}", issued.token),
            mime_type: kind.mime_type().to_string(),
            size_bytes,
        })
    }

    fn plugin_has_bridge_preview(&self, registration_id: &str) -> Result<bool, MediaResolveError> {
        let rows = self
            .db
            .read_json(
                "SELECT manifest_json FROM registered_scripts WHERE id = ?1 AND removed_at IS NULL",
                &[&registration_id],
            )
            .map_err(|error| media_error(MediaResolveErrorCode::Internal, &error.to_string()))?;
        let Some(raw) = rows
            .first()
            .and_then(|row| row.get("manifest_json"))
            .and_then(Value::as_str)
        else {
            return Ok(false);
        };
        let manifest = parse_manifest_bytes(raw.as_bytes()).map_err(|_| {
            media_error(MediaResolveErrorCode::Forbidden, "manifest snapshot is invalid")
        })?;
        let negotiated = manifest
            .negotiate(&HostSupport::v1_3_default())
            .map_err(|_| media_error(MediaResolveErrorCode::Forbidden, "manifest cannot be negotiated"))?;
        Ok(negotiated.capabilities.iter().any(|capability| {
            capability.name == "bridge.preview"
                && capability.version.major == 1
                && capability.version.minor >= 1
        }))
    }

    fn path_is_owned_artifact(
        &self,
        registration_id: &str,
        canonical: &Path,
    ) -> Result<bool, MediaResolveError> {
        let rows = self
            .db
            .read_json(
                "SELECT a.path AS path
                 FROM artifacts a
                 JOIN executions e ON e.id = a.execution_id
                 JOIN task_requests r ON r.id = e.request_id
                 WHERE a.kind = 'file' AND a.available = 1
                   AND r.principal_type = 'plugin' AND r.principal_id = ?1",
                &[&registration_id],
            )
            .map_err(|error| media_error(MediaResolveErrorCode::Internal, &error.to_string()))?;
        let target = path_components_lower(canonical);
        for row in rows {
            let Some(raw) = row.get("path").and_then(Value::as_str) else {
                continue;
            };
            if validate_local_drive_absolute_path(raw).is_err() {
                continue;
            }
            let Ok(candidate) = std::fs::canonicalize(raw) else {
                continue;
            };
            if path_components_lower(&candidate) == target {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn handle_plugin(&self, request: &Request<Vec<u8>>) -> Response<Vec<u8>> {
        if !host_matches(request, PM_PLUGIN_HOST) {
            return empty_response(StatusCode::FORBIDDEN);
        }
        let is_head = match *request.method() {
            Method::GET => false,
            Method::HEAD => true,
            _ => return empty_response(StatusCode::METHOD_NOT_ALLOWED),
        };
        let segments = match parse_path_segments(request.uri().path()) {
            Ok(segments) => segments,
            Err(status) => return empty_response(status),
        };
        let Some(first) = segments.first() else {
            return empty_response(StatusCode::NOT_FOUND);
        };
        if first == "_host" {
            if segments.len() == 2 && segments[1] == "pm-bridge.js" {
                return bridge_response(is_head);
            }
            return empty_response(StatusCode::NOT_FOUND);
        }
        if segments.len() < 2 {
            return empty_response(StatusCode::NOT_FOUND);
        }
        let registration_id = &segments[0];
        let detail = match PluginHostService::new(&self.db).package_detail(registration_id) {
            Ok(detail) => detail,
            Err(_) => return empty_response(StatusCode::NOT_FOUND),
        };
        if detail.kind != "plugin" || !detail.trusted || !detail.available {
            return empty_response(StatusCode::NOT_FOUND);
        }
        let ui_root_raw = detail.contributions.ui_root.as_deref().unwrap_or("ui");
        let ui_root = match resolve_package_path(Path::new(&detail.path), ui_root_raw, true) {
            Ok(path) if path.is_dir() => path,
            _ => return empty_response(StatusCode::NOT_FOUND),
        };
        let mut candidate = ui_root.clone();
        for segment in &segments[1..] {
            candidate.push(segment);
        }
        let canonical = match std::fs::canonicalize(&candidate) {
            Ok(path) => path,
            Err(_) => return empty_response(StatusCode::NOT_FOUND),
        };
        if !path_is_within(&ui_root, &canonical) {
            return empty_response(StatusCode::FORBIDDEN);
        }
        let metadata = match std::fs::metadata(&canonical) {
            Ok(metadata) => metadata,
            Err(_) => return empty_response(StatusCode::NOT_FOUND),
        };
        if !metadata.is_file() {
            return empty_response(StatusCode::NOT_FOUND);
        }
        let body = match std::fs::read(&canonical) {
            Ok(body) => body,
            Err(_) => return empty_response(StatusCode::NOT_FOUND),
        };
        let content_type = plugin_content_type(&canonical);
        let content_length = body.len();
        let response_body = if is_head { Vec::new() } else { body };
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::CONTENT_LENGTH, content_length.to_string())
            .header(header::CACHE_CONTROL, "no-store")
            .header("access-control-allow-origin", "*")
            .header("cross-origin-resource-policy", "cross-origin")
            .header("x-content-type-options", "nosniff")
            .header("content-security-policy", plugin_csp(registration_id))
            .body(response_body)
            .unwrap()
    }

    pub fn handle_media(&self, request: &Request<Vec<u8>>) -> Response<Vec<u8>> {
        self.handle_media_for(request, None)
    }

    pub fn handle_media_for(
        &self,
        request: &Request<Vec<u8>>,
        expected_registration_id: Option<&str>,
    ) -> Response<Vec<u8>> {
        if !host_matches(request, PM_MEDIA_HOST) {
            return empty_response(StatusCode::FORBIDDEN);
        }
        let is_head = match *request.method() {
            Method::GET => false,
            Method::HEAD => true,
            _ => return empty_response(StatusCode::METHOD_NOT_ALLOWED),
        };
        let token = match parse_media_token(request.uri().path()) {
            Ok(token) => token,
            Err(status) => return empty_response(status),
        };
        let entry = match self.tokens.resolve_for(token, expected_registration_id) {
            Ok(entry) => entry,
            Err(_) => return empty_response(StatusCode::FORBIDDEN),
        };
        let detail = match PluginHostService::new(&self.db).package_detail(&entry.registration_id)
        {
            Ok(detail) => detail,
            Err(_) => {
                self.tokens.revoke_token(token);
                return empty_response(StatusCode::FORBIDDEN);
            }
        };
        if detail.kind != "plugin"
            || !detail.trusted
            || !detail.available
            || !detail
                .permissions
                .iter()
                .any(|permission| permission == "media.read")
        {
            self.tokens.revoke_token(token);
            return empty_response(StatusCode::FORBIDDEN);
        }
        let package_root = match std::fs::canonicalize(&detail.path) {
            Ok(path) => path,
            Err(_) => {
                self.tokens.revoke_token(token);
                return empty_response(StatusCode::FORBIDDEN);
            }
        };
        let allowed = allowed_roots(&detail.allowed_media_roots);
        let canonical = match std::fs::canonicalize(&entry.path) {
            Ok(path) => path,
            Err(_) => {
                self.tokens.revoke_token(token);
                return empty_response(StatusCode::NOT_FOUND);
            }
        };
        let within_roots = is_within_any(&canonical, &package_root, &allowed);
        let owned_artifact = if within_roots {
            true
        } else {
            matches!(
                self.path_is_owned_artifact(&entry.registration_id, &canonical),
                Ok(true)
            )
        };
        if !within_roots && !owned_artifact {
            self.tokens.revoke_token(token);
            return empty_response(StatusCode::FORBIDDEN);
        }
        let metadata = match std::fs::metadata(&canonical) {
            Ok(metadata) => metadata,
            Err(_) => {
                self.tokens.revoke_token(token);
                return empty_response(StatusCode::NOT_FOUND);
            }
        };
        if !metadata.is_file() {
            self.tokens.revoke_token(token);
            return empty_response(StatusCode::FORBIDDEN);
        }
        let identity = MediaFileIdentity::from_metadata(&metadata);
        if metadata.len() != entry.size_bytes
            || identity != entry.identity
            || MediaKind::from_extension(&canonical) != Some(entry.kind)
        {
            self.tokens.revoke_token(token);
            return empty_response(StatusCode::FORBIDDEN);
        }
        let probe = match read_probe(&canonical) {
            Ok(probe) => probe,
            Err(_) => {
                self.tokens.revoke_token(token);
                return empty_response(StatusCode::NOT_FOUND);
            }
        };
        if !entry.kind.matches_magic(&probe) {
            self.tokens.revoke_token(token);
            return empty_response(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }

        let total = metadata.len();
        let range_header = request
            .headers()
            .get(header::RANGE)
            .and_then(|value| value.to_str().ok());
        match evaluate_range(range_header, total) {
            RangeOutcome::Full => {
                let body = if is_head {
                    Vec::new()
                } else {
                    match std::fs::read(&canonical) {
                        Ok(body) => body,
                        Err(_) => return empty_response(StatusCode::INTERNAL_SERVER_ERROR),
                    }
                };
                media_response(
                    StatusCode::OK,
                    entry.kind,
                    total,
                    None,
                    body,
                )
            }
            RangeOutcome::Partial(start, end) => {
                let length = end - start + 1;
                let body = if is_head {
                    Vec::new()
                } else {
                    match read_range(&canonical, start, length) {
                        Ok(body) => body,
                        Err(_) => return empty_response(StatusCode::INTERNAL_SERVER_ERROR),
                    }
                };
                media_response(
                    StatusCode::PARTIAL_CONTENT,
                    entry.kind,
                    length,
                    Some(format!("bytes {start}-{end}/{total}")),
                    body,
                )
            }
            RangeOutcome::Unsatisfiable => {
                Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{total}"))
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_LENGTH, "0")
                    .header(header::CACHE_CONTROL, "no-store")
                    .header("access-control-allow-origin", "*")
                    .header("cross-origin-resource-policy", "cross-origin")
                    .header("x-content-type-options", "nosniff")
                    .body(Vec::new())
                    .unwrap()
            }
        }
    }

    pub fn revoke_token(&self, token: &str) -> bool {
        self.tokens.revoke_token(token)
    }

    pub fn revoke_registration(&self, registration_id: &str) -> usize {
        self.tokens.revoke_registration(registration_id)
    }

    pub fn revoke_all(&self) -> usize {
        self.tokens.revoke_all()
    }
}

fn media_error(code: MediaResolveErrorCode, message: &str) -> MediaResolveError {
    MediaResolveError {
        code,
        message: message.to_string(),
    }
}

fn row_str(row: &crate::infrastructure::db::ReadRow, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn empty_response(status: StatusCode) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .body(Vec::new())
        .unwrap()
}

fn host_matches(request: &Request<Vec<u8>>, expected: &str) -> bool {
    request
        .uri()
        .host()
        .map(|host| host.eq_ignore_ascii_case(expected))
        .unwrap_or(false)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(raw: &str) -> Option<String> {
    if !raw.contains('%') {
        return Some(raw.to_string());
    }
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let high = hex_value(bytes[index + 1])?;
            let low = hex_value(bytes[index + 2])?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn is_reserved_device_name(name: &str) -> bool {
    let base = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end_matches([' ', '.'])
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "con" | "prn" | "aux" | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
}

fn parse_path_segments(path: &str) -> Result<Vec<String>, StatusCode> {
    let Some(rest) = path.strip_prefix('/') else {
        return Err(StatusCode::BAD_REQUEST);
    };
    if rest.is_empty() {
        return Ok(Vec::new());
    }
    let mut segments = Vec::new();
    for raw in rest.split('/') {
        if raw.is_empty() {
            return Err(StatusCode::BAD_REQUEST);
        }
        let decoded = percent_decode(raw).ok_or(StatusCode::BAD_REQUEST)?;
        if decoded.is_empty() || decoded == "." || decoded == ".." {
            return Err(StatusCode::BAD_REQUEST);
        }
        if decoded.chars().any(|character| {
            character.is_control()
                || matches!(character, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        }) {
            return Err(StatusCode::BAD_REQUEST);
        }
        if decoded.ends_with('.') || decoded.ends_with(' ') || is_reserved_device_name(&decoded) {
            return Err(StatusCode::BAD_REQUEST);
        }
        segments.push(decoded);
    }
    Ok(segments)
}

fn parse_media_token(path: &str) -> Result<&str, StatusCode> {
    let Some(token) = path.strip_prefix('/') else {
        return Err(StatusCode::BAD_REQUEST);
    };
    if token.len() != MEDIA_TOKEN_HEX_LEN
        || !token.bytes().all(|byte| byte.is_ascii_hexdigit())
        || token.contains('/')
        || token.contains('\\')
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(token)
}

fn plugin_csp(registration_id: &str) -> String {
    format!(
        "default-src 'none'; script-src http://pm-plugin.localhost/{id}/ http://pm-plugin.localhost/_host/pm-bridge.js; style-src http://pm-plugin.localhost/{id}/ 'unsafe-inline'; img-src http://pm-plugin.localhost/{id}/ http://pm-media.localhost data: blob:; media-src http://pm-media.localhost blob:; font-src http://pm-plugin.localhost/{id}/ data:; connect-src http://pm-plugin.localhost/{id}/ http://pm-media.localhost; object-src 'none'; base-uri 'none';",
        id = registration_id
    )
}

fn plugin_content_type(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("txt") => "text/plain; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        _ => "application/octet-stream",
    }
}

fn bridge_response(is_head: bool) -> Response<Vec<u8>> {
    let content_length = HOST_BRIDGE_JS.len();
    let body = if is_head {
        Vec::new()
    } else {
        HOST_BRIDGE_JS.as_bytes().to_vec()
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/javascript; charset=utf-8")
        .header(header::CONTENT_LENGTH, content_length.to_string())
        .header(header::CACHE_CONTROL, "no-store")
        .header("access-control-allow-origin", "*")
        .header("cross-origin-resource-policy", "cross-origin")
        .header("x-content-type-options", "nosniff")
        .body(body)
        .unwrap()
}

fn path_components_lower(path: &Path) -> Vec<String> {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

fn path_is_within(base: &Path, candidate: &Path) -> bool {
    let base_components = path_components_lower(base);
    let candidate_components = path_components_lower(candidate);
    candidate_components.len() >= base_components.len()
        && candidate_components[..base_components.len()] == base_components[..]
}

fn allowed_roots(raw_roots: &[String]) -> Vec<PathBuf> {
    raw_roots
        .iter()
        .filter_map(|raw| std::fs::canonicalize(raw).ok())
        .collect()
}

fn is_within_any(candidate: &Path, package_root: &Path, allowed: &[PathBuf]) -> bool {
    path_is_within(package_root, candidate)
        || allowed
            .iter()
            .any(|root| path_is_within(root, candidate))
}

fn nearest_existing_ancestor_is_allowed(
    raw_path: &Path,
    package_root: &Path,
    allowed: &[PathBuf],
) -> bool {
    let mut current = raw_path;
    while let Some(parent) = current.parent() {
        if let Ok(canonical) = std::fs::canonicalize(parent) {
            return is_within_any(&canonical, package_root, allowed);
        }
        current = parent;
    }
    false
}

fn read_probe(path: &Path) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut buffer = Vec::new();
    file.take(MEDIA_PROBE_BYTES as u64).read_to_end(&mut buffer)?;
    Ok(buffer)
}

fn read_range(path: &Path, start: u64, length: u64) -> std::io::Result<Vec<u8>> {
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut buffer = vec![0u8; length as usize];
    file.read_exact(&mut buffer)?;
    Ok(buffer)
}

enum RangeOutcome {
    Full,
    Partial(u64, u64),
    Unsatisfiable,
}

fn evaluate_range(raw: Option<&str>, total: u64) -> RangeOutcome {
    let Some(raw) = raw else {
        return RangeOutcome::Full;
    };
    let Some(rest) = raw.trim().strip_prefix("bytes=") else {
        return RangeOutcome::Full;
    };
    if rest.contains(',') {
        return RangeOutcome::Full;
    }
    let Some((start_raw, end_raw)) = rest.split_once('-') else {
        return RangeOutcome::Full;
    };
    let start_raw = start_raw.trim();
    let end_raw = end_raw.trim();
    if start_raw.is_empty() {
        let Ok(suffix) = end_raw.parse::<u64>() else {
            return RangeOutcome::Full;
        };
        if suffix == 0 || total == 0 {
            return RangeOutcome::Unsatisfiable;
        }
        let start = total.saturating_sub(suffix);
        return RangeOutcome::Partial(start, total - 1);
    }
    let Ok(start) = start_raw.parse::<u64>() else {
        return RangeOutcome::Full;
    };
    if end_raw.is_empty() {
        if start >= total {
            return RangeOutcome::Unsatisfiable;
        }
        return RangeOutcome::Partial(start, total - 1);
    }
    let Ok(end) = end_raw.parse::<u64>() else {
        return RangeOutcome::Full;
    };
    if start > end || start >= total {
        return RangeOutcome::Unsatisfiable;
    }
    let end = std::cmp::min(end, total - 1);
    RangeOutcome::Partial(start, end)
}

fn media_response(
    status: StatusCode,
    kind: MediaKind,
    content_length: u64,
    content_range: Option<String>,
    body: Vec<u8>,
) -> Response<Vec<u8>> {
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, kind.mime_type())
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, content_length.to_string())
        .header(header::CACHE_CONTROL, "no-store")
        .header("access-control-allow-origin", "*")
        .header("cross-origin-resource-policy", "cross-origin")
        .header("x-content-type-options", "nosniff");
    if let Some(content_range) = content_range {
        builder = builder.header(header::CONTENT_RANGE, content_range);
    }
    builder.body(body).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::plugins::PluginHostService;
    use crate::application::registration_service::{RegisterRequest, RegistrationService};
    use crate::application::task_service::Clock;
    use crate::runtime::media_token::{
        MediaFileIdentity, MediaKind, MediaTokenError, MediaTokenSpec, MEDIA_TOKEN_HEX_LEN,
    };
    use chrono::{DateTime, Duration, Utc};
    use serde_json::{json, Value};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use tauri::http::StatusCode;
    use uuid::Uuid;

    struct TempDir {
        root: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!("pm-media-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    struct TestClock {
        now: Mutex<DateTime<Utc>>,
    }

    impl TestClock {
        fn new() -> Self {
            Self {
                now: Mutex::new("2026-01-01T00:00:00Z".parse().unwrap()),
            }
        }

        fn advance(&self, seconds: i64) {
            let mut current = self.now.lock().unwrap();
            *current += Duration::seconds(seconds);
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> DateTime<Utc> {
            *self.now.lock().unwrap()
        }
    }

    fn write_file(root: &Path, relative: &str, contents: &[u8]) {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn png_bytes(payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(payload);
        bytes
    }

    fn jpeg_bytes(payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, b'J', b'F', b'I', b'F', 0];
        bytes.extend_from_slice(payload);
        bytes
    }

    fn gif_bytes(payload: &[u8]) -> Vec<u8> {
        let mut bytes = b"GIF89a\x01\x00\x01\x00".to_vec();
        bytes.extend_from_slice(payload);
        bytes
    }

    fn webp_bytes(payload: &[u8]) -> Vec<u8> {
        let mut bytes = b"RIFF\x10\x00\x00\x00WEBPVP8 ".to_vec();
        bytes.extend_from_slice(payload);
        bytes
    }

    fn mp4_bytes(payload: &[u8]) -> Vec<u8> {
        let mut bytes = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00".to_vec();
        bytes.extend_from_slice(payload);
        bytes
    }

    fn webm_bytes(payload: &[u8]) -> Vec<u8> {
        let mut bytes = b"\x1A\x45\xDF\xA3\x9F\x42\x86\x81\x01\x42\x82\x84webm\x42\x87".to_vec();
        bytes.extend_from_slice(payload);
        bytes
    }

    fn plugin_manifest(id: &str, permissions: &[&str]) -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.2",
            "id": id,
            "name": format!("Plugin {id}"),
            "version": "1.0.0",
            "kind": "plugin",
            "permissions": permissions,
            "contributions": {
                "uiRoot": "ui",
                "sidebarPages": [{
                    "id": "studio",
                    "title": "Studio",
                    "icon": "sparkles",
                    "renderer": "iframe",
                    "source": "package",
                    "entry": "index.html",
                    "order": 10
                }]
            }
        })
    }

    fn register_plugin(
        db: &Arc<Database>,
        label: &str,
        id: &str,
        permissions: &[&str],
    ) -> (TempDir, String) {
        let package = TempDir::new(label);
        write_file(
            &package.root,
            "ui/index.html",
            b"<!doctype html><html><body>fixture</body></html>",
        );
        let manifest = plugin_manifest(id, permissions);
        write_file(
            &package.root,
            "manifest.json",
            serde_json::to_string(&manifest).unwrap().as_bytes(),
        );
        let record = RegistrationService::new(db)
            .register(RegisterRequest::new(&package.root).with_trust_confirmed(true))
            .unwrap();
        (package, record.id)
    }

    struct Fixture {
        package: TempDir,
        allowed: TempDir,
        outside: TempDir,
        db: Arc<Database>,
        registration_id: String,
        clock: Arc<TestClock>,
        protocol: MediaProtocol,
    }

    impl Fixture {
        fn new() -> Self {
            let package = TempDir::new("pkg");
            let allowed = TempDir::new("allowed");
            let outside = TempDir::new("outside");
            write_file(
                &package.root,
                "ui/index.html",
                b"<!doctype html><html><body><script src=\"/_host/pm-bridge.js\"></script><script src=\"./app.js\"></script></body></html>",
            );
            write_file(&package.root, "ui/app.js", b"console.log('ok');");
            write_file(&package.root, "ui/sub/style.css", b"body { color: red; }");
            write_file(&package.root, "ui/logo.png", &png_bytes(b"logo"));
            let manifest = plugin_manifest("home.example.media-fixture", &["media.read"]);
            write_file(
                &package.root,
                "manifest.json",
                serde_json::to_string(&manifest).unwrap().as_bytes(),
            );
            let db = Arc::new(Database::open_in_memory().unwrap());
            let record = RegistrationService::new(&db)
                .register(RegisterRequest::new(&package.root).with_trust_confirmed(true))
                .unwrap();
            PluginHostService::new(&db)
                .set_allowed_media_roots(&record.id, &[allowed.root.to_string_lossy().into_owned()])
                .unwrap();
            let clock = Arc::new(TestClock::new());
            let tokens = Arc::new(MediaTokenStore::with_clock(clock.clone()));
            let protocol = MediaProtocol::with_tokens(db.clone(), tokens);
            Self {
                package,
                allowed,
                outside,
                db,
                registration_id: record.id,
                clock,
                protocol,
            }
        }

        fn plugin_request(&self, path: &str) -> Request<Vec<u8>> {
            request(
                "GET",
                &format!("http://{PM_PLUGIN_HOST}{path}"),
                &[],
            )
        }
    }

    fn request(method: &str, uri: &str, headers: &[(&str, &str)]) -> Request<Vec<u8>> {
        let mut builder = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Vec::new()).unwrap()
    }

    fn media_uri(token: &str) -> String {
        format!("http://{PM_MEDIA_HOST}/{token}")
    }

    fn media_request(token: &str) -> Request<Vec<u8>> {
        request("GET", &media_uri(token), &[])
    }

    fn range_request(token: &str, range: &str) -> Request<Vec<u8>> {
        request("GET", &media_uri(token), &[("range", range)])
    }

    fn token_from_url(url: &str) -> String {
        url.rsplit('/').next().unwrap().to_string()
    }

    fn header_str<'a>(response: &'a Response<Vec<u8>>, name: &str) -> &'a str {
        response
            .headers()
            .get(name)
            .unwrap_or_else(|| panic!("missing header {name}"))
            .to_str()
            .unwrap()
    }

    fn body_contains(response: &Response<Vec<u8>>, needle: &str) -> bool {
        String::from_utf8_lossy(response.body()).contains(needle)
    }

    #[test]
    fn plugin_protocol_serves_ui_assets_with_csp_and_cors_headers() {
        let fx = Fixture::new();
        let page_path = format!("/{}/index.html", fx.registration_id);
        let page = fx.protocol.handle_plugin(&fx.plugin_request(&page_path));
        assert_eq!(page.status(), StatusCode::OK);
        assert_eq!(header_str(&page, "content-type"), "text/html; charset=utf-8");
        assert_eq!(header_str(&page, "access-control-allow-origin"), "*");
        assert_eq!(header_str(&page, "cross-origin-resource-policy"), "cross-origin");
        assert_eq!(header_str(&page, "x-content-type-options"), "nosniff");
        let id = &fx.registration_id;
        let expected_csp = format!(
            "default-src 'none'; script-src http://pm-plugin.localhost/{id}/ http://pm-plugin.localhost/_host/pm-bridge.js; style-src http://pm-plugin.localhost/{id}/ 'unsafe-inline'; img-src http://pm-plugin.localhost/{id}/ http://pm-media.localhost data: blob:; media-src http://pm-media.localhost blob:; font-src http://pm-plugin.localhost/{id}/ data:; connect-src http://pm-plugin.localhost/{id}/ http://pm-media.localhost; object-src 'none'; base-uri 'none';"
        );
        assert_eq!(header_str(&page, "content-security-policy"), expected_csp);
        assert!(body_contains(&page, "pm-bridge.js"));

        let script_path = format!("/{}/app.js", id);
        let script = fx.protocol.handle_plugin(&fx.plugin_request(&script_path));
        assert_eq!(script.status(), StatusCode::OK);
        assert_eq!(header_str(&script, "content-type"), "text/javascript; charset=utf-8");
        assert_eq!(script.body().as_slice(), b"console.log('ok');");

        let css_path = format!("/{}/sub/style.css", id);
        let css = fx.protocol.handle_plugin(&fx.plugin_request(&css_path));
        assert_eq!(css.status(), StatusCode::OK);
        assert_eq!(header_str(&css, "content-type"), "text/css; charset=utf-8");
        assert_eq!(css.body().as_slice(), b"body { color: red; }");

        let logo_path = format!("/{}/logo.png", id);
        let logo = fx.protocol.handle_plugin(&fx.plugin_request(&logo_path));
        assert_eq!(logo.status(), StatusCode::OK);
        assert_eq!(header_str(&logo, "content-type"), "image/png");
        assert_eq!(logo.body().as_slice(), png_bytes(b"logo").as_slice());

        let head_path = format!("http://{PM_PLUGIN_HOST}/{id}/index.html");
        let head = fx
            .protocol
            .handle_plugin(&request("HEAD", &head_path, &[]));
        assert_eq!(head.status(), StatusCode::OK);
        assert!(head.body().is_empty());
        let declared: usize = header_str(&head, "content-length").parse().unwrap();
        assert_eq!(declared, page.body().len());
    }

    #[test]
    fn plugin_protocol_rejects_traversal_wrong_hosts_directories_and_mutations() {
        let fx = Fixture::new();
        write_file(
            &fx.package.root,
            "outside-secret.html",
            b"package-root-secret-not-ui-root",
        );
        write_file(&fx.outside.root, "secret.html", b"outside-secret-content");
        let id = &fx.registration_id;

        for bad_path in [
            format!("/{id}/../outside-secret.html"),
            format!("/{id}/%2e%2e/outside-secret.html"),
            format!("/{id}/sub/%2e%2e/%2e%2e/outside-secret.html"),
            format!("/{id}/..%5coutside-secret.html"),
            format!("/{id}/%2e%2e%5coutside-secret.html"),
        ] {
            let response = fx.protocol.handle_plugin(&fx.plugin_request(&bad_path));
            assert!(
                matches!(
                    response.status(),
                    StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
                ),
                "path={bad_path} status={}",
                response.status()
            );
            assert!(!body_contains(&response, "secret"), "path={bad_path}");
        }

        let wrong_host = request(
            "GET",
            &format!("http://evil.localhost/{id}/index.html"),
            &[],
        );
        assert_eq!(
            fx.protocol.handle_plugin(&wrong_host).status(),
            StatusCode::FORBIDDEN
        );

        let unknown = format!("/{}/index.html", Uuid::new_v4());
        assert_eq!(
            fx.protocol.handle_plugin(&fx.plugin_request(&unknown)).status(),
            StatusCode::NOT_FOUND
        );

        for dir_path in [
            format!("/{id}/"),
            format!("/{id}"),
            format!("/{id}/sub"),
            format!("/{id}/sub/"),
        ] {
            let response = fx.protocol.handle_plugin(&fx.plugin_request(&dir_path));
            assert!(
                matches!(
                    response.status(),
                    StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND
                ),
                "dir_path={dir_path} status={}",
                response.status()
            );
            assert!(!body_contains(&response, "index"));
        }

        let package_only = format!("/{id}/outside-secret.html");
        assert_eq!(
            fx.protocol.handle_plugin(&fx.plugin_request(&package_only)).status(),
            StatusCode::NOT_FOUND
        );

        let post_uri = format!("http://{PM_PLUGIN_HOST}/{id}/index.html");
        assert_eq!(
            fx.protocol
                .handle_plugin(&request("POST", &post_uri, &[]))
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        assert_eq!(
            fx.protocol.handle_plugin(&fx.plugin_request("/_host/other.js")).status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            fx.protocol
                .handle_plugin(&fx.plugin_request("/_host/../index.html"))
                .status(),
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn host_bridge_route_serves_real_offline_bridge_script_within_limit() {
        let fx = Fixture::new();
        let response = fx.protocol.handle_plugin(&fx.plugin_request(HOST_BRIDGE_PATH));
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            header_str(&response, "content-type"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(response.body().as_slice(), HOST_BRIDGE_JS.as_bytes());
        assert_eq!(header_str(&response, "access-control-allow-origin"), "*");
        assert_eq!(
            header_str(&response, "cross-origin-resource-policy"),
            "cross-origin"
        );
        assert!(HOST_BRIDGE_JS.len() <= 128 * 1024);
        assert!(!HOST_BRIDGE_JS.contains("placeholder"));
        for needle in [
            "window.pm",
            "pm:host:init",
            "pm:ready",
            "pm:theme",
            "pm:rpc",
            "pm:rpc:result",
            "pm:action.done",
            "pm:action.error",
            "PmBridgeError",
            "data-theme-id",
            "setProperty",
            "media.resolveArtifact",
        ] {
            assert!(
                HOST_BRIDGE_JS.contains(needle),
                "pm-bridge.js must implement `{needle}`"
            );
        }
        assert!(!HOST_BRIDGE_JS.contains("https://"));
        let head = fx.protocol.handle_plugin(&request(
            "HEAD",
            &format!("http://{PM_PLUGIN_HOST}{HOST_BRIDGE_PATH}"),
            &[],
        ));
        assert_eq!(head.status(), StatusCode::OK);
        assert!(head.body().is_empty());
        let declared: usize = header_str(&head, "content-length").parse().unwrap();
        assert_eq!(declared, HOST_BRIDGE_JS.len());
    }

    #[cfg(windows)]
    #[test]
    fn plugin_protocol_rejects_reparse_point_escape_from_ui_root() {
        let fx = Fixture::new();
        write_file(&fx.outside.root, "secret.html", b"<html>junction-secret</html>");
        let ui = fx.package.root.join("ui");
        let junction = ui.join("linked");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&fx.outside.root)
            .status()
            .unwrap();
        assert!(status.success(), "junction creation failed");
        let response = fx.protocol.handle_plugin(&fx.plugin_request(&format!(
            "/{}/linked/secret.html",
            fx.registration_id
        )));
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(!body_contains(&response, "junction-secret"));
        let _ = fs::remove_dir(&junction);
    }

    #[test]
    fn resolve_media_issues_read_only_urls_for_package_and_allowed_roots() {
        let fx = Fixture::new();
        let package_png = fx.package.root.join("ui").join("logo.png");
        let package_len = fs::metadata(&package_png).unwrap().len();
        let resolution = fx
            .protocol
            .resolve_media(&fx.registration_id, &package_png.to_string_lossy())
            .unwrap();
        assert!(resolution.url.starts_with("http://pm-media.localhost/"));
        assert_eq!(resolution.mime_type, "image/png");
        assert_eq!(resolution.size_bytes, package_len);
        let token = token_from_url(&resolution.url);
        assert_eq!(token.len(), MEDIA_TOKEN_HEX_LEN);
        let response = fx.protocol.handle_media(&media_request(&token));
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.body().as_slice(), png_bytes(b"logo").as_slice());

        write_file(&fx.package.root, "data/extra.png", &png_bytes(b"extra"));
        let extra = fx.package.root.join("data").join("extra.png");
        assert!(fx
            .protocol
            .resolve_media(&fx.registration_id, &extra.to_string_lossy())
            .is_ok());

        write_file(&fx.allowed.root, "movie.mp4", &mp4_bytes(b"video-data"));
        let movie = fx.allowed.root.join("movie.mp4");
        let video = fx
            .protocol
            .resolve_media(&fx.registration_id, &movie.to_string_lossy())
            .unwrap();
        assert_eq!(video.mime_type, "video/mp4");
        assert_eq!(video.size_bytes, fs::metadata(&movie).unwrap().len());
    }

    #[test]
    fn resolve_media_supports_the_media_whitelist() {
        let fx = Fixture::new();
        let cases: Vec<(&str, Vec<u8>, &str)> = vec![
            ("a.png", png_bytes(b"1"), "image/png"),
            ("a.jpg", jpeg_bytes(b"2"), "image/jpeg"),
            ("a.jpeg", jpeg_bytes(b"3"), "image/jpeg"),
            ("a.webp", webp_bytes(b"4"), "image/webp"),
            ("a.gif", gif_bytes(b"5"), "image/gif"),
            ("a.mp4", mp4_bytes(b"6"), "video/mp4"),
            ("a.webm", webm_bytes(b"7"), "video/webm"),
        ];
        for (name, contents, mime) in cases {
            write_file(&fx.allowed.root, name, &contents);
            let path = fx.allowed.root.join(name);
            let resolution = fx
                .protocol
                .resolve_media(&fx.registration_id, &path.to_string_lossy())
                .unwrap_or_else(|error| panic!("{name}: {error:?}"));
            assert_eq!(resolution.mime_type, mime, "name={name}");
            let token = token_from_url(&resolution.url);
            let response = fx.protocol.handle_media(&media_request(&token));
            assert_eq!(response.status(), StatusCode::OK, "name={name}");
            assert_eq!(header_str(&response, "content-type"), mime, "name={name}");
            assert_eq!(response.body().as_slice(), contents.as_slice(), "name={name}");
        }
    }

    #[test]
    fn resolve_media_enforces_roots_syntax_and_media_type() {
        let fx = Fixture::new();
        write_file(&fx.outside.root, "secret.png", &png_bytes(b"secret"));
        let secret = fx.outside.root.join("secret.png");
        assert_eq!(
            fx.protocol
                .resolve_media(&fx.registration_id, &secret.to_string_lossy())
                .unwrap_err()
                .code,
            MediaResolveErrorCode::Forbidden
        );

        let allowed_escape = format!(
            "{}\\..\\{}\\secret.png",
            fx.allowed.root.display(),
            fx.outside.root.file_name().unwrap().to_string_lossy()
        );
        assert_eq!(
            fx.protocol
                .resolve_media(&fx.registration_id, &allowed_escape)
                .unwrap_err()
                .code,
            MediaResolveErrorCode::Forbidden
        );

        for bad in [
            "ui/logo.png",
            "logo.png",
            r"\\server\share\a.png",
            r"\\.\pipe\x",
            r"\\?\C:\Windows\win.ini",
            "",
        ] {
            let error = fx.protocol.resolve_media(&fx.registration_id, bad).unwrap_err();
            assert_eq!(
                error.code,
                MediaResolveErrorCode::InvalidArgument,
                "bad={bad:?}"
            );
        }

        let missing = fx.allowed.root.join("missing.png");
        assert_eq!(
            fx.protocol
                .resolve_media(&fx.registration_id, &missing.to_string_lossy())
                .unwrap_err()
                .code,
            MediaResolveErrorCode::NotFound
        );

        assert_eq!(
            fx.protocol
                .resolve_media(
                    &fx.registration_id,
                    &fx.allowed.root.to_string_lossy()
                )
                .unwrap_err()
                .code,
            MediaResolveErrorCode::InvalidArgument
        );

        write_file(&fx.allowed.root, "note.txt", b"hello");
        assert_eq!(
            fx.protocol
                .resolve_media(
                    &fx.registration_id,
                    &fx.allowed.root.join("note.txt").to_string_lossy()
                )
                .unwrap_err()
                .code,
            MediaResolveErrorCode::InvalidArgument
        );

        write_file(&fx.allowed.root, "fake.png", &jpeg_bytes(b"not-png"));
        assert_eq!(
            fx.protocol
                .resolve_media(
                    &fx.registration_id,
                    &fx.allowed.root.join("fake.png").to_string_lossy()
                )
                .unwrap_err()
                .code,
            MediaResolveErrorCode::InvalidArgument
        );

        write_file(&fx.allowed.root, "empty.png", b"");
        assert_eq!(
            fx.protocol
                .resolve_media(
                    &fx.registration_id,
                    &fx.allowed.root.join("empty.png").to_string_lossy()
                )
                .unwrap_err()
                .code,
            MediaResolveErrorCode::InvalidArgument
        );
    }

    #[test]
    fn resolve_media_rejects_other_registration_and_missing_permission() {
        let fx = Fixture::new();
        write_file(&fx.allowed.root, "shared.png", &png_bytes(b"shared"));
        let shared = fx.allowed.root.join("shared.png");

        let (package_b, registration_b) = register_plugin(
            &fx.db,
            "pkg-b",
            "home.example.other-plugin",
            &["media.read"],
        );
        write_file(&package_b.root, "ui/b.png", &png_bytes(b"b"));
        assert_eq!(
            fx.protocol
                .resolve_media(&registration_b, &shared.to_string_lossy())
                .unwrap_err()
                .code,
            MediaResolveErrorCode::Forbidden
        );
        let own_b = package_b.root.join("ui").join("b.png");
        assert!(fx
            .protocol
            .resolve_media(&registration_b, &own_b.to_string_lossy())
            .is_ok());

        let (package_c, registration_c) =
            register_plugin(&fx.db, "pkg-c", "home.example.no-media", &[]);
        write_file(&package_c.root, "ui/c.png", &png_bytes(b"c"));
        let own_c = package_c.root.join("ui").join("c.png");
        assert_eq!(
            fx.protocol
                .resolve_media(&registration_c, &own_c.to_string_lossy())
                .unwrap_err()
                .code,
            MediaResolveErrorCode::Forbidden
        );
        assert_eq!(
            fx.protocol
                .resolve_media(&Uuid::new_v4().to_string(), &own_b.to_string_lossy())
                .unwrap_err()
                .code,
            MediaResolveErrorCode::Forbidden
        );

        let resolution = fx
            .protocol
            .resolve_media(&fx.registration_id, &shared.to_string_lossy())
            .unwrap();
        let token = token_from_url(&resolution.url);
        assert_eq!(
            fx.protocol
                .tokens()
                .lookup(&token, &registration_b)
                .unwrap_err(),
            MediaTokenError::WrongRegistration
        );
        assert_eq!(
            fx.protocol
                .handle_media_for(&media_request(&token), Some(&registration_b))
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            fx.protocol.handle_media(&media_request(&token)).status(),
            StatusCode::OK
        );
    }

    #[test]
    fn media_protocol_serves_full_and_byte_range_requests_with_security_headers() {
        let fx = Fixture::new();
        let data = mp4_bytes(b"0123456789abcdef");
        write_file(&fx.allowed.root, "clip.mp4", &data);
        let path = fx.allowed.root.join("clip.mp4");
        let resolution = fx
            .protocol
            .resolve_media(&fx.registration_id, &path.to_string_lossy())
            .unwrap();
        let token = token_from_url(&resolution.url);
        let total = data.len();
        assert_eq!(resolution.size_bytes as usize, total);

        let full = fx.protocol.handle_media(&media_request(&token));
        assert_eq!(full.status(), StatusCode::OK);
        assert_eq!(header_str(&full, "content-type"), "video/mp4");
        assert_eq!(header_str(&full, "accept-ranges"), "bytes");
        assert_eq!(header_str(&full, "x-content-type-options"), "nosniff");
        assert_eq!(header_str(&full, "access-control-allow-origin"), "*");
        assert_eq!(header_str(&full, "cross-origin-resource-policy"), "cross-origin");
        assert_eq!(header_str(&full, "content-length"), total.to_string());
        assert_eq!(header_str(&full, "cache-control"), "no-store");
        assert_eq!(full.body().as_slice(), data.as_slice());

        let partial = fx.protocol.handle_media(&range_request(&token, "bytes=0-9"));
        assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            header_str(&partial, "content-range"),
            format!("bytes 0-9/{total}")
        );
        assert_eq!(header_str(&partial, "content-length"), "10");
        assert_eq!(header_str(&partial, "content-type"), "video/mp4");
        assert_eq!(header_str(&partial, "accept-ranges"), "bytes");
        assert_eq!(header_str(&partial, "x-content-type-options"), "nosniff");
        assert_eq!(partial.body().as_slice(), &data[..10]);

        let open_ended = fx.protocol.handle_media(&range_request(&token, "bytes=20-"));
        assert_eq!(open_ended.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            header_str(&open_ended, "content-range"),
            format!("bytes 20-{}/{total}", total - 1)
        );
        assert_eq!(open_ended.body().as_slice(), &data[20..]);

        let suffix = fx.protocol.handle_media(&range_request(&token, "bytes=-4"));
        assert_eq!(suffix.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            header_str(&suffix, "content-range"),
            format!("bytes {}-{}/{total}", total - 4, total - 1)
        );
        assert_eq!(suffix.body().as_slice(), &data[total - 4..]);

        let clamped = fx.protocol.handle_media(&range_request(&token, "bytes=25-9999"));
        assert_eq!(clamped.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            header_str(&clamped, "content-range"),
            format!("bytes 25-{}/{total}", total - 1)
        );
        assert_eq!(clamped.body().as_slice(), &data[25..]);

        for unsatisfiable in ["bytes=999-", "bytes=-0", "bytes=999-1000"] {
            let response = fx.protocol.handle_media(&range_request(&token, unsatisfiable));
            assert_eq!(
                response.status(),
                StatusCode::RANGE_NOT_SATISFIABLE,
                "range={unsatisfiable}"
            );
            assert_eq!(header_str(&response, "content-range"), format!("bytes */{total}"));
            assert_eq!(header_str(&response, "accept-ranges"), "bytes");
            assert!(!body_contains(&response, "clip.mp4"));
        }

        let ignored = fx.protocol.handle_media(&range_request(&token, "bytes=abc"));
        assert_eq!(ignored.status(), StatusCode::OK);
        assert_eq!(ignored.body().as_slice(), data.as_slice());

        let head_uri = media_uri(&token);
        let head = fx
            .protocol
            .handle_media(&request("HEAD", &head_uri, &[]));
        assert_eq!(head.status(), StatusCode::OK);
        assert!(head.body().is_empty());
        assert_eq!(header_str(&head, "content-length"), total.to_string());

        assert_eq!(
            fx.protocol
                .handle_media(&request("POST", &head_uri, &[]))
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        let bad_host = request("GET", &format!("http://evil.localhost/{token}"), &[]);
        assert_eq!(
            fx.protocol.handle_media(&bad_host).status(),
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn media_protocol_rejects_invalid_expired_revoked_and_cross_registration_tokens() {
        let fx = Fixture::new();
        write_file(&fx.allowed.root, "pic.png", &png_bytes(b"pic"));
        let path = fx.allowed.root.join("pic.png");
        let resolution = fx
            .protocol
            .resolve_media(&fx.registration_id, &path.to_string_lossy())
            .unwrap();
        let token = token_from_url(&resolution.url);

        let bogus = "a".repeat(MEDIA_TOKEN_HEX_LEN);
        assert_eq!(
            fx.protocol.handle_media(&media_request(&bogus)).status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            fx.protocol
                .handle_media(&media_request("not-a-token"))
                .status(),
            StatusCode::BAD_REQUEST
        );
        let traversal = format!("{token}/../{token}");
        assert!(matches!(
            fx.protocol
                .handle_media(&media_request(&traversal))
                .status(),
            StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN
        ));
        assert_eq!(
            fx.protocol
                .handle_media_for(&media_request(&token), Some("other-registration"))
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            fx.protocol.handle_media(&media_request(&token)).status(),
            StatusCode::OK
        );

        assert!(fx.protocol.revoke_token(&token));
        assert_eq!(
            fx.protocol.handle_media(&media_request(&token)).status(),
            StatusCode::FORBIDDEN
        );

        let resolution = fx
            .protocol
            .resolve_media(&fx.registration_id, &path.to_string_lossy())
            .unwrap();
        let token = token_from_url(&resolution.url);
        assert_eq!(fx.protocol.revoke_registration(&fx.registration_id), 1);
        assert_eq!(
            fx.protocol.handle_media(&media_request(&token)).status(),
            StatusCode::FORBIDDEN
        );

        let resolution = fx
            .protocol
            .resolve_media(&fx.registration_id, &path.to_string_lossy())
            .unwrap();
        let token = token_from_url(&resolution.url);
        fx.clock.advance(29 * 60);
        assert_eq!(
            fx.protocol.handle_media(&media_request(&token)).status(),
            StatusCode::OK
        );
        fx.clock.advance(29 * 60);
        assert_eq!(
            fx.protocol.handle_media(&media_request(&token)).status(),
            StatusCode::OK
        );
        fx.clock.advance(30 * 60 + 1);
        assert_eq!(
            fx.protocol.handle_media(&media_request(&token)).status(),
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn media_read_revalidates_permission_roots_and_file_identity() {
        let fx = Fixture::new();
        write_file(&fx.allowed.root, "a.png", &png_bytes(b"alpha"));
        write_file(&fx.allowed.root, "b.png", &png_bytes(b"bravo"));
        let path_a = fx.allowed.root.join("a.png");
        let path_b = fx.allowed.root.join("b.png");

        let token_a = token_from_url(
            &fx.protocol
                .resolve_media(&fx.registration_id, &path_a.to_string_lossy())
                .unwrap()
                .url,
        );

        PluginHostService::new(&fx.db)
            .set_allowed_media_roots(&fx.registration_id, &[])
            .unwrap();
        assert_eq!(
            fx.protocol.handle_media(&media_request(&token_a)).status(),
            StatusCode::FORBIDDEN
        );
        assert!(fx
            .protocol
            .tokens()
            .lookup(&token_a, &fx.registration_id)
            .is_err());

        PluginHostService::new(&fx.db)
            .set_allowed_media_roots(
                &fx.registration_id,
                &[fx.allowed.root.to_string_lossy().into_owned()],
            )
            .unwrap();
        assert_eq!(
            fx.protocol.handle_media(&media_request(&token_a)).status(),
            StatusCode::FORBIDDEN
        );

        let token_b = token_from_url(
            &fx.protocol
                .resolve_media(&fx.registration_id, &path_b.to_string_lossy())
                .unwrap()
                .url,
        );
        let changed = png_bytes(b"changed-content-longer");
        write_file(&fx.allowed.root, "b.png", &changed);
        assert_eq!(
            fx.protocol.handle_media(&media_request(&token_b)).status(),
            StatusCode::FORBIDDEN
        );
        assert!(fx
            .protocol
            .tokens()
            .lookup(&token_b, &fx.registration_id)
            .is_err());

        let fresh_b = token_from_url(
            &fx.protocol
                .resolve_media(&fx.registration_id, &path_b.to_string_lossy())
                .unwrap()
                .url,
        );
        let served = fx.protocol.handle_media(&media_request(&fresh_b));
        assert_eq!(served.status(), StatusCode::OK);
        assert_eq!(served.body().as_slice(), changed.as_slice());

        fs::remove_file(&path_b).unwrap();
        assert_eq!(
            fx.protocol.handle_media(&media_request(&fresh_b)).status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            fx.protocol
                .resolve_media(&fx.registration_id, &path_b.to_string_lossy())
                .unwrap_err()
                .code,
            MediaResolveErrorCode::NotFound
        );

        let package_png = fx.package.root.join("ui").join("logo.png");
        let package_token = token_from_url(
            &fx.protocol
                .resolve_media(&fx.registration_id, &package_png.to_string_lossy())
                .unwrap()
                .url,
        );
        PluginHostService::new(&fx.db)
            .set_permissions(&fx.registration_id, &[], false)
            .unwrap();
        assert_eq!(
            fx.protocol
                .handle_media(&media_request(&package_token))
                .status(),
            StatusCode::FORBIDDEN
        );
        assert!(fx
            .protocol
            .tokens()
            .lookup(&package_token, &fx.registration_id)
            .is_err());
        PluginHostService::new(&fx.db)
            .set_permissions(
                &fx.registration_id,
                &["media.read".to_string()],
                true,
            )
            .unwrap();
        assert_eq!(
            fx.protocol
                .handle_media(&media_request(&package_token))
                .status(),
            StatusCode::FORBIDDEN
        );
        let refreshed = token_from_url(
            &fx.protocol
                .resolve_media(&fx.registration_id, &package_png.to_string_lossy())
                .unwrap()
                .url,
        );
        assert_eq!(
            fx.protocol
                .handle_media(&media_request(&refreshed))
                .status(),
            StatusCode::OK
        );
    }

    #[test]
    fn media_read_rejects_magic_mismatch_even_for_a_token_issued_by_the_store() {
        let fx = Fixture::new();
        write_file(&fx.allowed.root, "swap.png", b"not-a-png-but-long-enough-payload");
        let path = fx.allowed.root.join("swap.png");
        let canonical = fs::canonicalize(&path).unwrap();
        let text = canonical.to_string_lossy();
        let normalized = text
            .strip_prefix(r"\\?\")
            .map(PathBuf::from)
            .unwrap_or(canonical);
        let metadata = fs::metadata(&normalized).unwrap();
        let issued = fx.protocol.tokens().issue(MediaTokenSpec {
            registration_id: fx.registration_id.clone(),
            path: normalized,
            kind: MediaKind::Png,
            size_bytes: metadata.len(),
            identity: MediaFileIdentity::from_metadata(&metadata),
        });
        let response = fx
            .protocol
            .handle_media(&media_request(&issued.token));
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert!(fx
            .protocol
            .tokens()
            .lookup(&issued.token, &fx.registration_id)
            .is_err());
    }

    fn artifact_plugin_manifest(
        id: &str,
        permissions: &[&str],
        optional_capabilities: &[&str],
    ) -> Value {
        let mut manifest = json!({
            "manifestVersion": 2,
            "protocolVersion": "1.2",
            "id": id,
            "name": format!("Plugin {id}"),
            "version": "1.0.0",
            "kind": "plugin",
            "permissions": permissions,
            "contributions": {
                "uiRoot": "ui",
                "sidebarPages": [{
                    "id": "studio",
                    "title": "Studio",
                    "renderer": "iframe",
                    "source": "package",
                    "entry": "index.html"
                }]
            }
        });
        if !optional_capabilities.is_empty() {
            manifest["optionalCapabilities"] = json!(optional_capabilities);
        }
        manifest
    }

    fn register_plugin_manifest(
        db: &Arc<Database>,
        label: &str,
        manifest: Value,
    ) -> (TempDir, String) {
        let package = TempDir::new(label);
        write_file(
            &package.root,
            "ui/index.html",
            b"<!doctype html><html><body><script src=\"/_host/pm-bridge.js\"></script></body></html>",
        );
        write_file(
            &package.root,
            "manifest.json",
            serde_json::to_string(&manifest).unwrap().as_bytes(),
        );
        let record = RegistrationService::new(db)
            .register(RegisterRequest::new(&package.root).with_trust_confirmed(true))
            .unwrap();
        (package, record.id)
    }

    fn register_task_fixture(
        db: &Arc<Database>,
        label: &str,
        manifest_id: &str,
    ) -> (TempDir, String, String) {
        let package = TempDir::new(label);
        write_file(&package.root, "run.exe", b"");
        let manifest = json!({
            "manifestVersion": 1,
            "protocolVersion": "1.0",
            "id": manifest_id,
            "name": format!("Task {manifest_id}"),
            "version": "1.0.0",
            "kind": "task",
            "entry": {"executable": "./run.exe", "args": [], "workingDirectory": "."}
        });
        write_file(
            &package.root,
            "manifest.json",
            serde_json::to_string(&manifest).unwrap().as_bytes(),
        );
        let record = RegistrationService::new(db)
            .register(RegisterRequest::new(&package.root).with_trust_confirmed(true))
            .unwrap();
        (
            package,
            record.id,
            record.task_definition_id.expect("task definition id"),
        )
    }

    fn grant_plugin_read(db: &Arc<Database>, plugin_id: &str, target_id: &str) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO caller_script_permissions
                     (principal_type, principal_id, registration_id, can_read, can_trigger,
                      can_stop, created_at, updated_at)
                 VALUES ('plugin', ?1, ?2, 1, 0, 0,
                         '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
                rusqlite::params![plugin_id, target_id],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn seed_plugin_execution(
        db: &Arc<Database>,
        plugin_id: &str,
        target_registration_id: &str,
        task_definition_id: &str,
        execution_id: &str,
        attempts: &[(&str, i64)],
        artifacts: &[(&str, &str, Option<&str>, &str, bool)],
    ) {
        let request_id = format!("req-{execution_id}");
        let ts = "2026-01-01T00:00:00.000Z";
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO task_requests
                     (id, registration_id, trigger_type, principal_type, principal_id,
                      package_generation, inputs_digest, outcome, status, created_at, updated_at)
                 VALUES (?1, ?2, 'plugin', 'plugin', ?3, 0, '{}', 'started', 'started', ?4, ?4)",
                rusqlite::params![request_id, target_registration_id, plugin_id, ts],
            )?;
            tx.execute(
                "INSERT INTO executions
                     (id, task_id, request_id, state, attempt_count, started_at, finished_at,
                      created_at, updated_at)
                 VALUES (?1, ?2, ?3, 'succeeded', ?4, ?5, ?5, ?5, ?5)",
                rusqlite::params![execution_id, task_definition_id, request_id, attempts.len() as i64, ts],
            )?;
            for (attempt_id, attempt_no) in attempts {
                tx.execute(
                    "INSERT INTO attempts
                         (id, execution_id, attempt_no, state, started_at, finished_at,
                          created_at, updated_at)
                     VALUES (?1, ?2, ?3, 'succeeded', ?4, ?4, ?4, ?4)",
                    rusqlite::params![attempt_id, execution_id, attempt_no, ts],
                )?;
            }
            for (artifact_id, kind, run_id, path, available) in artifacts {
                tx.execute(
                    "INSERT INTO artifacts
                         (id, execution_id, run_id, kind, path, label, available, truncated, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'Output', ?6, 0, ?7)",
                    rusqlite::params![
                        artifact_id,
                        execution_id,
                        run_id,
                        kind,
                        path,
                        i64::from(*available),
                        ts
                    ],
                )?;
            }
            Ok(())
        })
        .unwrap();
    }

    struct ArtifactFixture {
        _package: TempDir,
        _task_package: TempDir,
        allowed: TempDir,
        outside: TempDir,
        db: Arc<Database>,
        protocol: MediaProtocol,
        plugin_id: String,
        target_id: String,
        task_definition_id: String,
        execution_id: String,
        artifact_path: PathBuf,
    }

    impl ArtifactFixture {
        fn new() -> Self {
            let allowed = TempDir::new("artifact-allowed");
            let outside = TempDir::new("artifact-outside");
            let db = Arc::new(Database::open_in_memory().unwrap());
            let (package, plugin_id) = register_plugin_manifest(
                &db,
                "artifact-plugin",
                artifact_plugin_manifest(
                    "home.example.artifact",
                    &["media.read", "capabilities"],
                    &["bridge.preview@1.1"],
                ),
            );
            PluginHostService::new(&db)
                .set_allowed_media_roots(&plugin_id, &[allowed.root.to_string_lossy().into_owned()])
                .unwrap();
            let (task_package, target_id, task_definition_id) =
                register_task_fixture(&db, "artifact-task", "home.example.artifact-task");
            grant_plugin_read(&db, &plugin_id, &target_id);
            write_file(&allowed.root, "preview.png", &png_bytes(b"preview"));
            let artifact_path = allowed.root.join("preview.png");
            let execution_id = "exec-artifact".to_string();
            seed_plugin_execution(
                &db,
                &plugin_id,
                &target_id,
                &task_definition_id,
                &execution_id,
                &[("run-artifact-1", 1)],
                &[(
                    "artifact-1",
                    "file",
                    Some("run-artifact-1"),
                    artifact_path.to_string_lossy().as_ref(),
                    true,
                )],
            );
            let protocol = MediaProtocol::new(db.clone());
            Self {
                _package: package,
                _task_package: task_package,
                allowed,
                outside,
                db,
                protocol,
                plugin_id,
                target_id,
                task_definition_id,
                execution_id,
                artifact_path,
            }
        }
    }

    #[test]
    fn resolve_artifact_issues_scoped_media_url_for_last_attempt_file() {
        let fx = ArtifactFixture::new();
        let resolution = fx
            .protocol
            .resolve_artifact(&fx.plugin_id, &fx.execution_id, "artifact-1")
            .unwrap();
        assert!(resolution.url.starts_with("http://pm-media.localhost/"));
        assert_eq!(resolution.mime_type, "image/png");
        assert_eq!(
            resolution.size_bytes,
            fs::metadata(&fx.artifact_path).unwrap().len()
        );
        let token = token_from_url(&resolution.url);
        let response = fx.protocol.handle_media(&media_request(&token));
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.body().as_slice(), png_bytes(b"preview").as_slice());
        assert_eq!(
            fx.protocol
                .tokens()
                .lookup(&token, &fx.plugin_id)
                .unwrap()
                .registration_id,
            fx.plugin_id
        );
    }

    #[test]
    fn resolve_artifact_enforces_preview_query_permission_and_allowed_roots() {
        let fx = ArtifactFixture::new();
        let none = |code: MediaResolveErrorCode, result: Result<MediaResolution, MediaResolveError>| {
            assert_eq!(result.unwrap_err().code, code);
        };

        // Artifact must belong to the execution and be the last attempt's file.
        none(
            MediaResolveErrorCode::NotFound,
            fx.protocol
                .resolve_artifact(&fx.plugin_id, &fx.execution_id, "missing"),
        );
        seed_plugin_execution(
            &fx.db,
            &fx.plugin_id,
            &fx.target_id,
            &fx.task_definition_id,
            "exec-old-attempt",
            &[("run-old-1", 1), ("run-old-2", 2)],
            &[(
                "old-artifact",
                "file",
                Some("run-old-1"),
                fx.artifact_path.to_string_lossy().as_ref(),
                true,
            )],
        );
        none(
            MediaResolveErrorCode::NotFound,
            fx.protocol
                .resolve_artifact(&fx.plugin_id, "exec-old-attempt", "old-artifact"),
        );

        // Directory artifacts and unavailable/missing files are rejected.
        write_file(&fx.allowed.root, "dir/inside.png", &png_bytes(b"inside"));
        seed_plugin_execution(
            &fx.db,
            &fx.plugin_id,
            &fx.target_id,
            &fx.task_definition_id,
            "exec-kinds",
            &[("run-kinds-1", 1)],
            &[
                (
                    "dir-artifact",
                    "directory",
                    Some("run-kinds-1"),
                    fx.allowed.root.join("dir").to_string_lossy().as_ref(),
                    true,
                ),
                (
                    "gone-artifact",
                    "file",
                    Some("run-kinds-1"),
                    fx.allowed.root.join("gone.png").to_string_lossy().as_ref(),
                    true,
                ),
                (
                    "unavailable-artifact",
                    "file",
                    Some("run-kinds-1"),
                    fx.artifact_path.to_string_lossy().as_ref(),
                    false,
                ),
            ],
        );
        none(
            MediaResolveErrorCode::InvalidArgument,
            fx.protocol
                .resolve_artifact(&fx.plugin_id, "exec-kinds", "dir-artifact"),
        );
        none(
            MediaResolveErrorCode::NotFound,
            fx.protocol
                .resolve_artifact(&fx.plugin_id, "exec-kinds", "gone-artifact"),
        );
        none(
            MediaResolveErrorCode::NotFound,
            fx.protocol
                .resolve_artifact(&fx.plugin_id, "exec-kinds", "unavailable-artifact"),
        );

        // Artifacts must live in the caller's explicit allowedMediaRoots only;
        // the package root and associated-less outside files are forbidden.
        write_file(&fx.outside.root, "outside.png", &png_bytes(b"outside"));
        seed_plugin_execution(
            &fx.db,
            &fx.plugin_id,
            &fx.target_id,
            &fx.task_definition_id,
            "exec-roots",
            &[("run-roots-1", 1)],
            &[(
                "outside-artifact",
                "file",
                Some("run-roots-1"),
                fx.outside.root.join("outside.png").to_string_lossy().as_ref(),
                true,
            )],
        );
        none(
            MediaResolveErrorCode::Forbidden,
            fx.protocol
                .resolve_artifact(&fx.plugin_id, "exec-roots", "outside-artifact"),
        );

        // Extension and magic validation reuse the media whitelist.
        write_file(&fx.allowed.root, "note.txt", b"not media");
        write_file(&fx.allowed.root, "fake.png", &jpeg_bytes(b"jpeg-in-png"));
        seed_plugin_execution(
            &fx.db,
            &fx.plugin_id,
            &fx.target_id,
            &fx.task_definition_id,
            "exec-bad-media",
            &[("run-bad-1", 1)],
            &[
                (
                    "note-artifact",
                    "file",
                    Some("run-bad-1"),
                    fx.allowed.root.join("note.txt").to_string_lossy().as_ref(),
                    true,
                ),
                (
                    "fake-artifact",
                    "file",
                    Some("run-bad-1"),
                    fx.allowed.root.join("fake.png").to_string_lossy().as_ref(),
                    true,
                ),
            ],
        );
        none(
            MediaResolveErrorCode::InvalidArgument,
            fx.protocol
                .resolve_artifact(&fx.plugin_id, "exec-bad-media", "note-artifact"),
        );
        none(
            MediaResolveErrorCode::InvalidArgument,
            fx.protocol
                .resolve_artifact(&fx.plugin_id, "exec-bad-media", "fake-artifact"),
        );

        // Cross-plugin ownership/ACL: another plugin cannot resolve this execution.
        let (_other_pkg, other_plugin) = register_plugin_manifest(
            &fx.db,
            "artifact-other",
            artifact_plugin_manifest(
                "home.example.artifact-other",
                &["media.read", "capabilities"],
                &["bridge.preview@1.1"],
            ),
        );
        PluginHostService::new(&fx.db)
            .set_allowed_media_roots(
                &other_plugin,
                &[fx.allowed.root.to_string_lossy().into_owned()],
            )
            .unwrap();
        none(
            MediaResolveErrorCode::Forbidden,
            fx.protocol
                .resolve_artifact(&other_plugin, &fx.execution_id, "artifact-1"),
        );
        none(
            MediaResolveErrorCode::NotFound,
            fx.protocol.resolve_artifact(
                &other_plugin,
                "exec-does-not-exist",
                "artifact-1",
            ),
        );

        // Missing capability/permission gates reject before any lookup.
        let (_no_preview_pkg, no_preview) = register_plugin_manifest(
            &fx.db,
            "artifact-no-preview",
            artifact_plugin_manifest(
                "home.example.artifact-no-preview",
                &["media.read", "capabilities"],
                &[],
            ),
        );
        none(
            MediaResolveErrorCode::Forbidden,
            fx.protocol
                .resolve_artifact(&no_preview, &fx.execution_id, "artifact-1"),
        );
        let (_no_media_pkg, no_media) = register_plugin_manifest(
            &fx.db,
            "artifact-no-media",
            artifact_plugin_manifest(
                "home.example.artifact-no-media",
                &["capabilities"],
                &["bridge.preview@1.1"],
            ),
        );
        none(
            MediaResolveErrorCode::Forbidden,
            fx.protocol
                .resolve_artifact(&no_media, &fx.execution_id, "artifact-1"),
        );
        let (_no_caps_pkg, no_caps) = register_plugin_manifest(
            &fx.db,
            "artifact-no-caps",
            artifact_plugin_manifest(
                "home.example.artifact-no-caps",
                &["media.read"],
                &["bridge.preview@1.1"],
            ),
        );
        none(
            MediaResolveErrorCode::Forbidden,
            fx.protocol
                .resolve_artifact(&no_caps, &fx.execution_id, "artifact-1"),
        );
    }

    #[test]
    fn resolve_media_allows_associated_artifact_of_callers_own_run_only() {
        let fx = ArtifactFixture::new();
        // An associated artifact produced by the plugin's own task request is
        // allowed even when it is outside the package/allowedMediaRoots.
        write_file(&fx.outside.root, "own-output.png", &png_bytes(b"own"));
        let own_path = fx.outside.root.join("own-output.png");
        seed_plugin_execution(
            &fx.db,
            &fx.plugin_id,
            &fx.target_id,
            &fx.task_definition_id,
            "exec-owned",
            &[("run-owned-1", 1)],
            &[(
                "owned-artifact",
                "file",
                Some("run-owned-1"),
                own_path.to_string_lossy().as_ref(),
                true,
            )],
        );
        let resolution = fx
            .protocol
            .resolve_media(&fx.plugin_id, &own_path.to_string_lossy())
            .unwrap();
        assert_eq!(resolution.mime_type, "image/png");
        let token = token_from_url(&resolution.url);
        assert_eq!(
            fx.protocol.handle_media(&media_request(&token)).status(),
            StatusCode::OK
        );

        // Another plugin without ownership cannot resolve the same file path.
        let (_other_pkg, other_plugin) = register_plugin_manifest(
            &fx.db,
            "media-other",
            artifact_plugin_manifest(
                "home.example.media-other",
                &["media.read"],
                &[],
            ),
        );
        assert_eq!(
            fx.protocol
                .resolve_media(&other_plugin, &own_path.to_string_lossy())
                .unwrap_err()
                .code,
            MediaResolveErrorCode::Forbidden
        );
    }
}
