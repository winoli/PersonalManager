//! PMSP stdout structured event parsing and validation (doc/03 §10–17, §21,
//! §23, §26).
//!
//! Parsing is pure: invalid, unknown, or out-of-scope lines become bounded
//! diagnostics/warnings with no side effects, and never stop later lines from
//! being parsed. The offline event JSON Schemas under
//! `schemas/pmsp/v1/events/` are embedded at compile time and reused for
//! structural validation; cross-field and applicability rules that JSON Schema
//! cannot express are enforced here in Rust.
//!
//! Out of scope (enforced by the host later): filesystem/media/artifact
//! authorization, execution of `ui.blocks` actions or forms, permissions such
//! as `actions`/`capabilities`/`host.open`/`media.read`, per-view block
//! aggregation (100-block cap across events), and actual UI rendering.
#![allow(dead_code)]

use crate::protocol::framer::{
    FramedLine, Stream, EVENT_PREFIX, MAX_EVENT_BYTES, MAX_LINE_BYTES,
};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::sync::OnceLock;

/// Parsed `major.minor` protocol version. Components are compared numerically
/// (so `1.10` is newer than `1.2`, doc/03 §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProtocolVersion {
    pub major: u32,
    pub minor: u32,
}

impl ProtocolVersion {
    pub const fn new(major: u32, minor: u32) -> Self {
        Self { major, minor }
    }

    /// Strictly parse `主版本.次版本` as two non-negative decimal integers.
    pub fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.split('.');
        let major = parts.next()?;
        let minor = parts.next()?;
        if parts.next().is_some() || major.is_empty() || minor.is_empty() {
            return None;
        }
        if !major.bytes().all(|b| b.is_ascii_digit())
            || !minor.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        Some(Self {
            major: major.parse().ok()?,
            minor: minor.parse().ok()?,
        })
    }

    /// Same-major ordering; a higher major always wins.
    pub const fn at_least(&self, other: Self) -> bool {
        self.major > other.major || (self.major == other.major && self.minor >= other.minor)
    }

    pub const fn supports_ui_blocks(&self) -> bool {
        self.at_least(Self::new(1, 2))
    }
}

/// Script/package kind from the manifest (doc/03 §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScriptKind {
    Task,
    Service,
    Plugin,
}

/// Negotiated context needed for event applicability checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EventContext {
    pub protocol_version: ProtocolVersion,
    pub script_kind: ScriptKind,
}

impl EventContext {
    pub const fn new(protocol_version: ProtocolVersion, script_kind: ScriptKind) -> Self {
        Self {
            protocol_version,
            script_kind,
        }
    }

    pub fn parse(protocol_version: &str, script_kind: ScriptKind) -> Option<Self> {
        ProtocolVersion::parse(protocol_version).map(|v| Self::new(v, script_kind))
    }
}

/// Warning/diagnostic categories for doc/03 §21 and framing limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WarningCode {
    InvalidUtf8Log,
    LogTruncated,
    InvalidUtf8Event,
    EventTooLarge,
    InvalidJson,
    MissingType,
    InvalidType,
    UnknownEventType,
    SchemaViolation,
    UnsupportedProtocolVersion,
    UnsupportedScriptKind,
    ProgressOutOfRange,
    InvalidUrl,
    InvalidArtifactPath,
    InvalidUiBlocks,
    ForbiddenAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolWarning {
    pub code: WarningCode,
    pub message: String,
    /// Original bounded payload/line retained for diagnostics only.
    pub raw: String,
    /// Zero-based origin index for per-block `ui.blocks` warnings; `None`
    /// for line-level warnings.
    pub position: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EventDiagnostic {
    pub code: WarningCode,
    pub event_type: Option<String>,
    pub detail: String,
    pub raw_line: String,
    pub raw_payload: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LogLine {
    pub stream: Stream,
    pub text: String,
    pub truncated: bool,
    pub invalid_utf8: bool,
    pub content_bytes: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PmEvent {
    pub event_id: Option<String>,
    /// Original JSON object, preserving unknown optional fields.
    pub raw: Value,
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EventKind {
    Status(StatusEvent),
    Progress(ProgressEvent),
    Result(ResultEvent),
    Link(LinkEvent),
    Artifact(ArtifactEvent),
    Notify(NotifyEvent),
    ServiceReady(ServiceReadyEvent),
    UiBlocks(UiBlocksEvent),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusEvent {
    pub message: String,
    pub phase: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProgressEvent {
    pub current: f64,
    pub total: f64,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ScalarValue {
    String(String),
    Number(serde_json::Number),
    Bool(bool),
    Null,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResultItem {
    pub label: String,
    pub value: ScalarValue,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResultEvent {
    pub title: Option<String>,
    pub items: Vec<ResultItem>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkEvent {
    pub label: String,
    pub url: String,
    pub description: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArtifactKind {
    File,
    Directory,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactEvent {
    pub kind: ArtifactKind,
    pub label: String,
    pub path: String,
    pub description: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NotifyLevel {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyEvent {
    pub level: NotifyLevel,
    pub title: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceLink {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceReadyEvent {
    pub url: String,
    pub message: Option<String>,
    pub links: Vec<ServiceLink>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UiBlocksMode {
    Append,
    Replace,
}

/// One positional block entry in a `ui.blocks` event. Valid blocks keep their
/// schema- and semantics-validated JSON in original order; rejected blocks are
/// replaced by a safe placeholder that never carries the rejected payload.
#[derive(Debug, Clone, PartialEq)]
pub enum UiBlockSlot {
    Valid(Value),
    Placeholder(UiBlockPlaceholder),
}

impl UiBlockSlot {
    pub fn is_valid(&self) -> bool {
        matches!(self, UiBlockSlot::Valid(_))
    }

    pub fn as_valid(&self) -> Option<&Value> {
        match self {
            UiBlockSlot::Valid(value) => Some(value),
            UiBlockSlot::Placeholder(_) => None,
        }
    }

    pub fn as_placeholder(&self) -> Option<&UiBlockPlaceholder> {
        match self {
            UiBlockSlot::Valid(_) => None,
            UiBlockSlot::Placeholder(placeholder) => Some(placeholder),
        }
    }
}

/// Host-recognizable safe placeholder for a rejected block at its original
/// index. Raw rejected JSON is kept only in the matching [`ProtocolWarning`]
/// diagnostics (`raw`), never in this placeholder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiBlockPlaceholder {
    /// Original index in the event's `blocks` array.
    pub index: usize,
    /// Claimed `kind` label, bounded for safe display, when it was a string.
    pub claimed_kind: Option<String>,
    pub code: WarningCode,
    /// Bounded diagnostic reason (no raw executable content).
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UiBlocksEvent {
    pub section_id: String,
    pub mode: UiBlocksMode,
    /// Positional slots in original order: valid blocks plus safe placeholders
    /// for rejected blocks. Invalid blocks generate positioned warnings on the
    /// enclosing [`LineParse`].
    pub blocks: Vec<UiBlockSlot>,
}

impl UiBlocksEvent {
    pub fn valid_blocks(&self) -> impl Iterator<Item = &Value> {
        self.blocks.iter().filter_map(UiBlockSlot::as_valid)
    }

    pub fn placeholders(&self) -> impl Iterator<Item = &UiBlockPlaceholder> {
        self.blocks.iter().filter_map(UiBlockSlot::as_placeholder)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum LineOutcome {
    Log(LogLine),
    Event(PmEvent),
    InvalidEvent(EventDiagnostic),
}

#[derive(Debug, Clone, PartialEq)]
pub struct LineParse {
    pub outcome: LineOutcome,
    pub warnings: Vec<ProtocolWarning>,
}

/// Stateless stdout line parser bound to a negotiated run context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventParser {
    context: EventContext,
}

impl EventParser {
    pub const fn new(context: EventContext) -> Self {
        Self { context }
    }

    pub const fn context(&self) -> EventContext {
        self.context
    }

    /// Parse one framed line. This never panics on untrusted input and never
    /// performs side effects.
    pub fn parse_line(&self, line: &FramedLine) -> LineParse {
        if line.stream != Stream::Stdout || !line.is_event {
            let mut warnings = Vec::new();
            if line.invalid_utf8 {
                warnings.push(ProtocolWarning {
                    code: WarningCode::InvalidUtf8Log,
                    message: "ordinary log line contained invalid UTF-8; replaced with U+FFFD"
                        .to_string(),
                    raw: line.text.clone(),
                    position: None,
                });
            }
            if line.truncated {
                warnings.push(ProtocolWarning {
                    code: WarningCode::LogTruncated,
                    message: format!(
                        "log line exceeded {MAX_LINE_BYTES} bytes; excess bytes discarded and marked"
                    ),
                    raw: line.text.clone(),
                    position: None,
                });
            }
            return LineParse {
                outcome: LineOutcome::Log(LogLine {
                    stream: line.stream,
                    text: line.text.clone(),
                    truncated: line.truncated,
                    invalid_utf8: line.invalid_utf8,
                    content_bytes: line.content_bytes,
                }),
                warnings,
            };
        }

        let raw_line = line.text.clone();
        let raw_payload = raw_line
            .strip_prefix(EVENT_PREFIX)
            .map(str::to_owned);

        if line.truncated || line.content_bytes > MAX_EVENT_BYTES {
            return reject(
                WarningCode::EventTooLarge,
                None,
                format!(
                    "structured event exceeds {MAX_EVENT_BYTES} bytes (received {}{})",
                    line.content_bytes,
                    if line.truncated {
                        "; line was truncated at the ordinary 1 MiB limit"
                    } else {
                        ""
                    }
                ),
                raw_line,
                raw_payload,
            );
        }
        if line.invalid_utf8 {
            return reject(
                WarningCode::InvalidUtf8Event,
                None,
                "structured event contained invalid UTF-8 and was not parsed".to_string(),
                raw_line,
                raw_payload,
            );
        }
        let Some(payload) = raw_line.strip_prefix(EVENT_PREFIX) else {
            return reject(
                WarningCode::InvalidJson,
                None,
                "structured event line is missing the exact @@PM_EVENT prefix".to_string(),
                raw_line,
                raw_payload,
            );
        };
        // The prefix includes exactly one ASCII space; the JSON object must
        // follow immediately as compact single-line JSON (doc/03 §9.3).
        if !payload.starts_with('{') || !payload.ends_with('}') {
            return reject(
                WarningCode::InvalidJson,
                None,
                "structured event payload must be a compact single-line JSON object immediately after the prefix"
                    .to_string(),
                raw_line,
                raw_payload,
            );
        }
        let value: Value = match serde_json::from_str(payload) {
            Ok(v) => v,
            Err(e) => {
                return reject(
                    WarningCode::InvalidJson,
                    None,
                    format!("invalid JSON event payload: {e}"),
                    raw_line,
                    raw_payload,
                )
            }
        };
        let Some(obj) = value.as_object() else {
            return reject(
                WarningCode::InvalidJson,
                None,
                "structured event payload is not a JSON object".to_string(),
                raw_line,
                raw_payload,
            );
        };
        let event_type = match obj.get("type") {
            None => {
                return reject(
                    WarningCode::MissingType,
                    None,
                    "structured event is missing string field `type`".to_string(),
                    raw_line,
                    raw_payload,
                )
            }
            Some(Value::String(s)) => s.clone(),
            Some(_) => {
                return reject(
                    WarningCode::InvalidType,
                    None,
                    "structured event field `type` must be a string".to_string(),
                    raw_line,
                    raw_payload,
                )
            }
        };
        let event_id = obj
            .get("eventId")
            .and_then(Value::as_str)
            .map(str::to_owned);

        let parsed: Result<(EventKind, Vec<ProtocolWarning>), (WarningCode, String)> =
            match event_type.as_str() {
                "status" => parse_status(&value).map(|kind| (kind, Vec::new())),
                "progress" => parse_progress(&value).map(|kind| (kind, Vec::new())),
                "result" => parse_result(&value).map(|kind| (kind, Vec::new())),
                "link" => parse_link(&value).map(|kind| (kind, Vec::new())),
                "artifact" => parse_artifact(&value).map(|kind| (kind, Vec::new())),
                "notify" => parse_notify(&value).map(|kind| (kind, Vec::new())),
                "service.ready" => parse_service_ready(&value, self.context.script_kind)
                    .map(|kind| (kind, Vec::new())),
                "ui.blocks" => {
                    if !self.context.protocol_version.supports_ui_blocks() {
                        Err((
                            WarningCode::UnsupportedProtocolVersion,
                            format!(
                                "ui.blocks requires negotiated protocolVersion >= 1.2, got {}",
                                format_version(self.context.protocol_version)
                            ),
                        ))
                    } else {
                        parse_ui_blocks(&value, self.context.script_kind)
                    }
                }
                _ => {
                    return reject(
                        WarningCode::UnknownEventType,
                        Some(event_type.clone()),
                        format!("unknown event type `{event_type}`"),
                        raw_line,
                        raw_payload,
                    )
                }
            };

        match parsed {
            Ok((kind, warnings)) => LineParse {
                outcome: LineOutcome::Event(PmEvent {
                    event_id,
                    raw: value,
                    kind,
                }),
                warnings,
            },
            Err((code, detail)) => reject(
                code,
                Some(event_type),
                detail,
                raw_line,
                raw_payload,
            ),
        }
    }
}

fn format_version(v: ProtocolVersion) -> String {
    format!("{}.{}", v.major, v.minor)
}

fn reject(
    code: WarningCode,
    event_type: Option<String>,
    detail: String,
    raw_line: String,
    raw_payload: Option<String>,
) -> LineParse {
    LineParse {
        warnings: vec![ProtocolWarning {
            code,
            message: detail.clone(),
            raw: raw_line.clone(),
            position: None,
        }],
        outcome: LineOutcome::InvalidEvent(EventDiagnostic {
            code,
            event_type,
            detail,
            raw_line,
            raw_payload,
        }),
    }
}

// ---------------------------------------------------------------------------
// Embedded offline schemas (no filesystem access at runtime)
// ---------------------------------------------------------------------------

macro_rules! schema_validator {
    ($fn_name:ident, $file:literal) => {
        fn $fn_name() -> &'static jsonschema::Validator {
            static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
            VALIDATOR.get_or_init(|| {
                let raw = include_str!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../schemas/pmsp/v1/events/",
                    $file
                ));
                let document: Value = serde_json::from_str(raw)
                    .expect("embedded PMSP event schema must be valid JSON");
                jsonschema::draft202012::options()
                    .should_validate_formats(true)
                    .build(&document)
                    .expect("embedded PMSP event schema must compile")
            })
        }
    };
}

schema_validator!(status_schema, "status.schema.json");
schema_validator!(progress_schema, "progress.schema.json");
schema_validator!(result_schema, "result.schema.json");
schema_validator!(link_schema, "link.schema.json");
schema_validator!(artifact_schema, "artifact.schema.json");
schema_validator!(notify_schema, "notify.schema.json");
schema_validator!(service_ready_schema, "service-ready.schema.json");
schema_validator!(ui_blocks_schema, "ui-blocks.schema.json");

/// Compiled validator for the embedded schema's `$defs/block`, reused for each
/// `ui.blocks` entry independently (cached once per process).
fn ui_block_schema_validator() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let raw = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../schemas/pmsp/v1/events/ui-blocks.schema.json"
        ));
        let root: Value = serde_json::from_str(raw)
            .expect("embedded PMSP event schema must be valid JSON");
        let defs = root
            .get("$defs")
            .cloned()
            .expect("ui-blocks schema must define $defs");
        let wrapper = serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": defs,
            "$ref": "#/$defs/block"
        });
        jsonschema::draft202012::options()
            .should_validate_formats(true)
            .build(&wrapper)
            .expect("embedded ui.blocks $defs/block schema must compile")
    })
}

fn schema_first_error(validator: &jsonschema::Validator, value: &Value) -> Option<String> {
    let mut first = None;
    for error in validator.iter_errors(value) {
        first = Some(error.to_string());
        break;
    }
    first
}

fn validate_schema(
    validator: &jsonschema::Validator,
    value: &Value,
    event_name: &str,
) -> Result<(), (WarningCode, String)> {
    if let Some(error) = schema_first_error(validator, value) {
        Err((
            WarningCode::SchemaViolation,
            format!("`{event_name}` event failed schema validation: {error}"),
        ))
    } else {
        Ok(())
    }
}

fn decode<T: DeserializeOwned>(value: &Value) -> Result<T, (WarningCode, String)> {
    serde_json::from_value(value.clone()).map_err(|e| {
        (
            WarningCode::SchemaViolation,
            format!("event could not be decoded after schema validation: {e}"),
        )
    })
}

// ---------------------------------------------------------------------------
// Raw typed projections (unknown optional fields stay in `PmEvent.raw`)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStatus {
    message: String,
    phase: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawProgress {
    current: f64,
    total: f64,
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawResult {
    title: Option<String>,
    items: Vec<RawResultItem>,
    message: Option<String>,
}

#[derive(Deserialize)]
struct RawResultItem {
    label: String,
    value: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLink {
    label: String,
    url: String,
    description: Option<String>,
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawArtifact {
    kind: String,
    label: String,
    path: String,
    description: Option<String>,
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawNotify {
    level: String,
    title: String,
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawServiceReady {
    url: String,
    message: Option<String>,
    links: Option<Vec<RawServiceLink>>,
}

#[derive(Deserialize)]
struct RawServiceLink {
    label: String,
    url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUiBlocks {
    section_id: Option<String>,
    mode: Option<String>,
    blocks: Vec<Value>,
}

// ---------------------------------------------------------------------------
// Per-event parsing and semantic validation
// ---------------------------------------------------------------------------

fn parse_status(value: &Value) -> Result<EventKind, (WarningCode, String)> {
    validate_schema(status_schema(), value, "status")?;
    let raw: RawStatus = decode(value)?;
    Ok(EventKind::Status(StatusEvent {
        message: raw.message,
        phase: raw.phase,
    }))
}

fn parse_progress(value: &Value) -> Result<EventKind, (WarningCode, String)> {
    validate_schema(progress_schema(), value, "progress")?;
    let raw: RawProgress = decode(value)?;
    if !raw.current.is_finite() || !raw.total.is_finite() || raw.total <= 0.0 {
        return Err((
            WarningCode::ProgressOutOfRange,
            "progress current/total must be finite numbers with total > 0".to_string(),
        ));
    }
    if raw.current < 0.0 || raw.current > raw.total {
        return Err((
            WarningCode::ProgressOutOfRange,
            format!(
                "progress current ({}) must be within 0..=total ({})",
                raw.current, raw.total
            ),
        ));
    }
    Ok(EventKind::Progress(ProgressEvent {
        current: raw.current,
        total: raw.total,
        message: raw.message,
    }))
}

fn parse_result(value: &Value) -> Result<EventKind, (WarningCode, String)> {
    validate_schema(result_schema(), value, "result")?;
    let raw: RawResult = decode(value)?;
    let mut items = Vec::with_capacity(raw.items.len());
    for (index, item) in raw.items.into_iter().enumerate() {
        let scalar = scalar_from_value(item.value).ok_or_else(|| {
            (
                WarningCode::SchemaViolation,
                format!("result.items[{index}].value must be string, number, boolean or null"),
            )
        })?;
        items.push(ResultItem {
            label: item.label,
            value: scalar,
        });
    }
    Ok(EventKind::Result(ResultEvent {
        title: raw.title,
        items,
        message: raw.message,
    }))
}

fn scalar_from_value(value: Value) -> Option<ScalarValue> {
    match value {
        Value::String(s) => Some(ScalarValue::String(s)),
        Value::Number(n) => Some(ScalarValue::Number(n)),
        Value::Bool(b) => Some(ScalarValue::Bool(b)),
        Value::Null => Some(ScalarValue::Null),
        _ => None,
    }
}

fn parse_link(value: &Value) -> Result<EventKind, (WarningCode, String)> {
    validate_schema(link_schema(), value, "link")?;
    let raw: RawLink = decode(value)?;
    validate_http_url(&raw.url).map_err(|detail| (WarningCode::InvalidUrl, detail))?;
    Ok(EventKind::Link(LinkEvent {
        label: raw.label,
        url: raw.url,
        description: raw.description,
        message: raw.message,
    }))
}

fn parse_artifact(value: &Value) -> Result<EventKind, (WarningCode, String)> {
    validate_schema(artifact_schema(), value, "artifact")?;
    let raw: RawArtifact = decode(value)?;
    validate_local_drive_path(&raw.path)
        .map_err(|detail| (WarningCode::InvalidArtifactPath, detail))?;
    let kind = match raw.kind.as_str() {
        "file" => ArtifactKind::File,
        "directory" => ArtifactKind::Directory,
        other => {
            return Err((
                WarningCode::SchemaViolation,
                format!("artifact.kind must be `file` or `directory`, got `{other}`"),
            ))
        }
    };
    Ok(EventKind::Artifact(ArtifactEvent {
        kind,
        label: raw.label,
        path: raw.path,
        description: raw.description,
        message: raw.message,
    }))
}

fn parse_notify(value: &Value) -> Result<EventKind, (WarningCode, String)> {
    validate_schema(notify_schema(), value, "notify")?;
    let raw: RawNotify = decode(value)?;
    let level = match raw.level.as_str() {
        "info" => NotifyLevel::Info,
        "warning" => NotifyLevel::Warning,
        "error" => NotifyLevel::Error,
        other => {
            return Err((
                WarningCode::SchemaViolation,
                format!("notify.level must be info, warning or error, got `{other}`"),
            ))
        }
    };
    Ok(EventKind::Notify(NotifyEvent {
        level,
        title: raw.title,
        message: raw.message,
    }))
}

fn parse_service_ready(
    value: &Value,
    script_kind: ScriptKind,
) -> Result<EventKind, (WarningCode, String)> {
    validate_schema(service_ready_schema(), value, "service.ready")?;
    if script_kind != ScriptKind::Service {
        return Err((
            WarningCode::UnsupportedScriptKind,
            "service.ready may only be emitted by kind: service scripts".to_string(),
        ));
    }
    let raw: RawServiceReady = decode(value)?;
    validate_http_url(&raw.url).map_err(|detail| (WarningCode::InvalidUrl, detail))?;
    let mut links = Vec::new();
    for link in raw.links.unwrap_or_default() {
        validate_http_url(&link.url).map_err(|detail| (WarningCode::InvalidUrl, detail))?;
        links.push(ServiceLink {
            label: link.label,
            url: link.url,
        });
    }
    Ok(EventKind::ServiceReady(ServiceReadyEvent {
        url: raw.url,
        message: raw.message,
        links,
    }))
}

fn parse_ui_blocks(
    value: &Value,
    script_kind: ScriptKind,
) -> Result<(EventKind, Vec<ProtocolWarning>), (WarningCode, String)> {
    validate_ui_blocks_outer(value)?;
    let raw: RawUiBlocks = decode(value)?;
    let mode = match raw.mode.as_deref() {
        None | Some("append") => UiBlocksMode::Append,
        Some("replace") => UiBlocksMode::Replace,
        Some(other) => {
            return Err((
                WarningCode::InvalidUiBlocks,
                format!("ui.blocks.mode must be append or replace, got `{other}`"),
            ))
        }
    };
    let mut blocks = Vec::with_capacity(raw.blocks.len());
    let mut warnings = Vec::new();
    for (index, block) in raw.blocks.into_iter().enumerate() {
        match validate_ui_block(&block, index, script_kind) {
            Ok(()) => blocks.push(UiBlockSlot::Valid(block)),
            Err((code, detail)) => {
                let detail = truncate_for_diagnostic(&detail, 1024);
                let claimed_kind = block
                    .get("kind")
                    .and_then(Value::as_str)
                    .map(|kind| truncate_for_diagnostic(kind, 64));
                let raw_block = block.to_string();
                warnings.push(ProtocolWarning {
                    code,
                    message: detail.clone(),
                    raw: raw_block,
                    position: Some(index),
                });
                blocks.push(UiBlockSlot::Placeholder(UiBlockPlaceholder {
                    index,
                    claimed_kind,
                    code,
                    detail,
                }));
            }
        }
    }
    Ok((
        EventKind::UiBlocks(UiBlocksEvent {
            section_id: raw.section_id.unwrap_or_else(|| "default".to_string()),
            mode,
            blocks,
        }),
        warnings,
    ))
}

/// Outer `ui.blocks` envelope validation stays strict. The event's own
/// embedded schema is reused after substituting each entry with a valid stub
/// so block-level failures do not reject the whole event; block count, array
/// type, mode, sectionId and append/replace emptiness remain schema-checked.
fn validate_ui_blocks_outer(value: &Value) -> Result<(), (WarningCode, String)> {
    let obj = value.as_object().ok_or_else(|| {
        (
            WarningCode::SchemaViolation,
            "`ui.blocks` event must be a JSON object".to_string(),
        )
    })?;
    let block_count = obj
        .get("blocks")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            (
                WarningCode::SchemaViolation,
                "`ui.blocks` event failed schema validation: blocks must be an array"
                    .to_string(),
            )
        })?
        .len();
    let mut sanitized = obj.clone();
    sanitized.insert(
        "blocks".to_string(),
        Value::Array(
            (0..block_count)
                .map(|_| serde_json::json!({"kind": "text", "text": "x"}))
                .collect(),
        ),
    );
    validate_schema(ui_blocks_schema(), &Value::Object(sanitized), "ui.blocks")
}

fn truncate_for_diagnostic(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_string();
    }
    let mut truncated: String = raw.chars().take(max_chars).collect();
    truncated.push('…');
    truncated
}

fn validate_http_url(raw: &str) -> Result<(), String> {
    if raw.chars().count() > 2048 {
        return Err("URL exceeds 2048 characters".to_string());
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("URL must not contain whitespace or control characters".to_string());
    }
    if !(raw.starts_with("http://") || raw.starts_with("https://")) {
        return Err("URL must be an absolute http:// or https:// URL".to_string());
    }
    let parsed = url::Url::parse(raw).map_err(|e| format!("invalid absolute URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("URL scheme must be http or https".to_string());
    }
    match parsed.host_str() {
        Some(host) if !host.is_empty() => Ok(()),
        _ => Err("URL must include a non-empty host".to_string()),
    }
}

fn validate_local_drive_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("path must not be empty".to_string());
    }
    if path.chars().any(|c| c.is_control()) {
        return Err("path must not contain control characters".to_string());
    }
    if path.encode_utf16().count() > 32_767 {
        return Err("path exceeds the 32767 UTF-16 code unit limit".to_string());
    }
    let bytes = path.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || !(bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return Err(
            "path must be a local drive absolute path such as `D:\\...` (no relative, UNC or device paths)"
                .to_string(),
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// ui.blocks cross-field semantics (doc/03 §26, schema description)
// ---------------------------------------------------------------------------

type SemResult = Result<(), (WarningCode, String)>;

fn ui_err(message: impl Into<String>) -> (WarningCode, String) {
    (WarningCode::InvalidUiBlocks, message.into())
}

/// Validate one block independently against the embedded `$defs/block` schema
/// and then its cross-field/applicability semantics. Details include the
/// original block index.
fn validate_ui_block(value: &Value, index: usize, script_kind: ScriptKind) -> SemResult {
    if schema_first_error(ui_block_schema_validator(), value).is_some() {
        // Do not echo schema instance payloads into placeholders/messages;
        // the original block JSON stays available in `ProtocolWarning.raw`.
        return Err((
            WarningCode::SchemaViolation,
            format!("blocks[{index}] failed block schema validation"),
        ));
    }
    let block_obj = value
        .as_object()
        .ok_or_else(|| ui_err(format!("blocks[{index}] must be an object")))?;
    let kind = block_obj
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| ui_err(format!("blocks[{index}].kind must be a string")))?;
    let result = match kind {
        "form" => validate_form_block(block_obj, script_kind),
        "table" => validate_table_block(block_obj),
        "chart" => validate_chart_block(block_obj),
        "media-gallery" => validate_media_gallery_block(block_obj),
        "actions" => validate_actions_block(block_obj, script_kind),
        _ => Ok(()),
    };
    result.map_err(|(code, message)| (code, format!("blocks[{index}] ({kind}): {message}")))?;
    Ok(())
}

fn validate_form_block(block: &Map<String, Value>, script_kind: ScriptKind) -> SemResult {
    let fields = block
        .get("fields")
        .and_then(Value::as_array)
        .ok_or_else(|| ui_err("form.fields must be an array"))?;
    let mut keys = HashSet::new();
    for (index, field) in fields.iter().enumerate() {
        let field_obj = field
            .as_object()
            .ok_or_else(|| ui_err(format!("fields[{index}] must be an object")))?;
        let key = field_obj
            .get("key")
            .and_then(Value::as_str)
            .ok_or_else(|| ui_err(format!("fields[{index}].key must be a string")))?;
        if !keys.insert(key) {
            return Err(ui_err(format!("duplicate form field key `{key}`")));
        }
        let field_type = field_obj
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| ui_err(format!("fields[{index}].type must be a string")))?;
        match field_type {
            "string" | "text" => validate_string_field(field_obj, field_type, index)?,
            "number" => validate_number_field(field_obj, index)?,
            "select" => validate_select_field(field_obj, index)?,
            "file" | "directory" => validate_path_field(field_obj, index)?,
            "boolean" => {}
            other => {
                return Err(ui_err(format!(
                    "fields[{index}].type has unsupported type `{other}`"
                )))
            }
        }
    }
    if let Some(on_submit) = block.get("onSubmit").and_then(Value::as_object) {
        if on_submit.get("kind").and_then(Value::as_str) == Some("invoke_action")
            && script_kind != ScriptKind::Plugin
        {
            return Err((
                WarningCode::ForbiddenAction,
                "task/service output cannot use form onSubmit invoke_action".to_string(),
            ));
        }
    }
    Ok(())
}

fn validate_string_field(
    field: &Map<String, Value>,
    field_type: &str,
    index: usize,
) -> SemResult {
    let default_max = if field_type == "string" { 4096 } else { 32_768 };
    let min_length = field
        .get("minLength")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let max_length = field
        .get("maxLength")
        .and_then(Value::as_u64)
        .unwrap_or(default_max);
    if min_length > max_length {
        return Err(ui_err(format!(
            "fields[{index}].minLength ({min_length}) must be <= maxLength ({max_length})"
        )));
    }
    let pattern = match field.get("pattern").and_then(Value::as_str) {
        Some(raw) => Some(regex::Regex::new(raw).map_err(|e| {
            ui_err(format!(
                "fields[{index}].pattern is not a supported linear Rust regex: {e}"
            ))
        })?),
        None => None,
    };
    if let Some(default) = field.get("default").and_then(Value::as_str) {
        let length = default.chars().count() as u64;
        if length < min_length || length > max_length {
            return Err(ui_err(format!(
                "fields[{index}].default length ({length}) is outside {min_length}..={max_length}"
            )));
        }
        if let Some(regex) = &pattern {
            if !regex.is_match(default) {
                return Err(ui_err(format!(
                    "fields[{index}].default does not match pattern `{}`",
                    regex.as_str()
                )));
            }
        }
    }
    Ok(())
}

fn validate_number_field(field: &Map<String, Value>, index: usize) -> SemResult {
    let min = field.get("min").and_then(Value::as_f64);
    let max = field.get("max").and_then(Value::as_f64);
    if let (Some(min), Some(max)) = (min, max) {
        if min > max {
            return Err(ui_err(format!(
                "fields[{index}].min ({min}) must be <= max ({max})"
            )));
        }
    }
    if let Some(default_value) = field.get("default") {
        let number = default_value
            .as_f64()
            .ok_or_else(|| ui_err(format!("fields[{index}].default must be a number")))?;
        if !number.is_finite() {
            return Err(ui_err(format!("fields[{index}].default must be finite")));
        }
        if field.get("integer").and_then(Value::as_bool) == Some(true) && number.fract() != 0.0 {
            return Err(ui_err(format!(
                "fields[{index}].default must be an integer when integer=true"
            )));
        }
        if let Some(min) = min {
            if number < min {
                return Err(ui_err(format!(
                    "fields[{index}].default ({number}) must be >= min ({min})"
                )));
            }
        }
        if let Some(max) = max {
            if number > max {
                return Err(ui_err(format!(
                    "fields[{index}].default ({number}) must be <= max ({max})"
                )));
            }
        }
    }
    Ok(())
}

fn validate_select_field(field: &Map<String, Value>, index: usize) -> SemResult {
    let options = field
        .get("options")
        .and_then(Value::as_array)
        .ok_or_else(|| ui_err(format!("fields[{index}].options must be an array")))?;
    let mut values = HashSet::new();
    for (option_index, option) in options.iter().enumerate() {
        let value = option
            .get("value")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ui_err(format!(
                    "fields[{index}].options[{option_index}].value must be a string"
                ))
            })?;
        if !values.insert(value) {
            return Err(ui_err(format!(
                "fields[{index}].options has duplicate value `{value}`"
            )));
        }
    }
    if let Some(default) = field.get("default").and_then(Value::as_str) {
        if !values.contains(default) {
            return Err(ui_err(format!(
                "fields[{index}].default `{default}` must match one of the declared option values"
            )));
        }
    }
    Ok(())
}

fn validate_path_field(field: &Map<String, Value>, index: usize) -> SemResult {
    if let Some(default) = field.get("default").and_then(Value::as_str) {
        validate_local_drive_path(default)
            .map_err(|detail| ui_err(format!("fields[{index}].default: {detail}")))?;
    }
    Ok(())
}

fn validate_table_block(block: &Map<String, Value>) -> SemResult {
    let columns = block
        .get("columns")
        .and_then(Value::as_array)
        .ok_or_else(|| ui_err("table.columns must be an array"))?;
    let mut column_keys = HashSet::new();
    for (index, column) in columns.iter().enumerate() {
        let key = column
            .get("key")
            .and_then(Value::as_str)
            .ok_or_else(|| ui_err(format!("columns[{index}].key must be a string")))?;
        if !column_keys.insert(key) {
            return Err(ui_err(format!("table has duplicate column key `{key}`")));
        }
    }
    let rows = block
        .get("rows")
        .and_then(Value::as_array)
        .ok_or_else(|| ui_err("table.rows must be an array"))?;
    for (row_index, row) in rows.iter().enumerate() {
        let row_obj = row
            .as_object()
            .ok_or_else(|| ui_err(format!("rows[{row_index}] must be an object")))?;
        for key in row_obj.keys() {
            if !column_keys.contains(key.as_str()) {
                return Err(ui_err(format!(
                    "rows[{row_index}] contains unknown column key `{key}`"
                )));
            }
        }
    }
    Ok(())
}

fn validate_chart_block(block: &Map<String, Value>) -> SemResult {
    let chart_type = block
        .get("chartType")
        .and_then(Value::as_str)
        .ok_or_else(|| ui_err("chart.chartType must be a string"))?;
    let labels = block
        .get("labels")
        .and_then(Value::as_array)
        .ok_or_else(|| ui_err("chart.labels must be an array"))?;
    let series = block
        .get("series")
        .and_then(Value::as_array)
        .ok_or_else(|| ui_err("chart.series must be an array"))?;
    if chart_type == "pie" && series.len() != 1 {
        return Err(ui_err("pie charts require exactly one series"));
    }
    for (series_index, series_item) in series.iter().enumerate() {
        let series_obj = series_item
            .as_object()
            .ok_or_else(|| ui_err(format!("series[{series_index}] must be an object")))?;
        let values = series_obj
            .get("values")
            .and_then(Value::as_array)
            .ok_or_else(|| ui_err(format!("series[{series_index}].values must be an array")))?;
        if values.len() != labels.len() {
            return Err(ui_err(format!(
                "series[{series_index}].values length ({}) must equal labels length ({})",
                values.len(),
                labels.len()
            )));
        }
        for (value_index, value) in values.iter().enumerate() {
            let number = value.as_f64().filter(|n| n.is_finite()).ok_or_else(|| {
                ui_err(format!(
                    "series[{series_index}].values[{value_index}] must be a finite number"
                ))
            })?;
            if chart_type == "pie" && number < 0.0 {
                return Err(ui_err(format!(
                    "pie charts require non-negative values (series[{series_index}].values[{value_index}] = {number})"
                )));
            }
        }
    }
    Ok(())
}

fn validate_media_gallery_block(block: &Map<String, Value>) -> SemResult {
    let items = block
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| ui_err("media-gallery.items must be an array"))?;
    for (index, item) in items.iter().enumerate() {
        let path = item
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ui_err(format!("items[{index}].path must be a string")))?;
        validate_local_drive_path(path)
            .map_err(|detail| ui_err(format!("items[{index}].path: {detail}")))?;
    }
    Ok(())
}

fn validate_actions_block(block: &Map<String, Value>, script_kind: ScriptKind) -> SemResult {
    let items = block
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| ui_err("actions.items must be an array"))?;
    for (index, item) in items.iter().enumerate() {
        let action = item
            .get("action")
            .and_then(Value::as_object)
            .ok_or_else(|| ui_err(format!("items[{index}].action must be an object")))?;
        let action_kind = action
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| ui_err(format!("items[{index}].action.kind must be a string")))?;
        match action_kind {
            "invoke_action" => {
                if script_kind != ScriptKind::Plugin {
                    return Err((
                        WarningCode::ForbiddenAction,
                        format!(
                            "items[{index}]: task/service output cannot use invoke_action"
                        ),
                    ));
                }
            }
            "copy_text" => {
                let text = action
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ui_err(format!("items[{index}].action.text must be a string")))?;
                if text.len() > 16_384 {
                    return Err(ui_err(format!(
                        "items[{index}].action.copy_text exceeds 16384 UTF-8 bytes"
                    )));
                }
            }
            "open_url" => {
                let url = action
                    .get("url")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ui_err(format!("items[{index}].action.url must be a string")))?;
                validate_http_url(url)
                    .map_err(|detail| (WarningCode::InvalidUrl, format!("items[{index}]: {detail}")))?;
            }
            "open_view" | "run_task" => {}
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::framer::{LineFramer, Stream, TRUNCATION_MARKER};
    use serde_json::{json, Value};

    fn frame_bytes(stream: Stream, bytes: &[u8]) -> FramedLine {
        let mut framer = LineFramer::new();
        let mut frames = framer.push(stream, bytes);
        frames.extend(framer.finish());
        assert_eq!(frames.len(), 1, "expected exactly one framed line");
        frames.remove(0)
    }

    fn parser_at(version: &str, kind: ScriptKind) -> EventParser {
        let version = ProtocolVersion::parse(version).expect("valid protocol version");
        EventParser::new(EventContext::new(version, kind))
    }

    fn parse_stdout(parser: &EventParser, line: &str) -> LineParse {
        parser.parse_line(&frame_bytes(Stream::Stdout, line.as_bytes()))
    }

    fn event_line(value: &Value) -> String {
        format!("@@PM_EVENT {value}")
    }

    fn parse_value(parser: &EventParser, value: &Value) -> LineParse {
        parse_stdout(parser, &event_line(value))
    }

    fn expect_event(parse: LineParse) -> PmEvent {
        assert!(
            parse.warnings.is_empty(),
            "unexpected warnings: {:?}",
            parse.warnings
        );
        match parse.outcome {
            LineOutcome::Event(event) => event,
            other => panic!("expected valid event, got {other:?}"),
        }
    }

    fn expect_invalid(parse: LineParse) -> EventDiagnostic {
        assert!(!parse.warnings.is_empty(), "invalid event must warn");
        match parse.outcome {
            LineOutcome::InvalidEvent(diag) => {
                assert!(parse.warnings.iter().any(|w| w.code == diag.code));
                diag
            }
            other => panic!("expected invalid event, got {other:?}"),
        }
    }

    fn expect_invalid_code(parse: LineParse, code: WarningCode) -> EventDiagnostic {
        let diag = expect_invalid(parse);
        assert_eq!(diag.code, code, "detail={}", diag.detail);
        diag
    }

    fn expect_log(parse: LineParse, stream: Stream) -> (LogLine, Vec<ProtocolWarning>) {
        match parse.outcome {
            LineOutcome::Log(log) => {
                assert_eq!(log.stream, stream);
                (log, parse.warnings)
            }
            other => panic!("expected plain log, got {other:?}"),
        }
    }

    fn expect_event_with_warnings(parse: LineParse) -> (PmEvent, Vec<ProtocolWarning>) {
        assert!(
            !parse.warnings.is_empty(),
            "expected positioned block warnings"
        );
        match parse.outcome {
            LineOutcome::Event(event) => (event, parse.warnings),
            other => panic!("expected partial event, got {other:?}"),
        }
    }

    fn expect_partial_ui(parse: LineParse) -> (UiBlocksEvent, Vec<ProtocolWarning>) {
        let (event, warnings) = expect_event_with_warnings(parse);
        match event.kind {
            EventKind::UiBlocks(ui) => (ui, warnings),
            other => panic!("expected ui.blocks event, got {other:?}"),
        }
    }

    fn assert_valid_text(slot: &UiBlockSlot, expected_text: &str) {
        let value = slot
            .as_valid()
            .unwrap_or_else(|| panic!("expected valid block, got {slot:?}"));
        assert_eq!(value["kind"], "text");
        assert_eq!(value["text"], expected_text);
    }

    #[test]
    fn protocol_version_parses_and_compares_numerically() {
        assert_eq!(
            ProtocolVersion::parse("1.0"),
            Some(ProtocolVersion::new(1, 0))
        );
        assert_eq!(
            ProtocolVersion::parse("1.10"),
            Some(ProtocolVersion::new(1, 10))
        );
        let v1_2 = ProtocolVersion::parse("1.2").unwrap();
        let v1_10 = ProtocolVersion::parse("1.10").unwrap();
        assert!(v1_10.at_least(v1_2));
        assert!(!v1_2.at_least(v1_10));
        assert!(v1_2.at_least(ProtocolVersion::new(1, 2)));
        assert_eq!(ProtocolVersion::parse("1"), None);
        assert_eq!(ProtocolVersion::parse("1.2.3"), None);
        assert_eq!(ProtocolVersion::parse("a.b"), None);
        assert_eq!(ProtocolVersion::parse(" 1.2"), None);
        assert_eq!(ProtocolVersion::parse(""), None);
    }

    #[test]
    fn parses_all_seven_base_events_and_preserves_unknown_fields() {
        let task = parser_at("1.2", ScriptKind::Task);

        let status = expect_event(parse_stdout(
            &task,
            r#"@@PM_EVENT {"type":"status","phase":"scanning","message":"正在扫描","eventId":"e1","future":true}"#,
        ));
        assert_eq!(status.event_id.as_deref(), Some("e1"));
        assert_eq!(status.raw["future"], json!(true));
        match status.kind {
            EventKind::Status(e) => {
                assert_eq!(e.message, "正在扫描");
                assert_eq!(e.phase.as_deref(), Some("scanning"));
            }
            other => panic!("unexpected kind {other:?}"),
        }

        let progress = expect_event(parse_stdout(
            &task,
            r#"@@PM_EVENT {"type":"progress","current":30,"total":100,"message":"已处理"}"#,
        ));
        match progress.kind {
            EventKind::Progress(e) => {
                assert_eq!(e.current, 30.0);
                assert_eq!(e.total, 100.0);
                assert_eq!(e.message.as_deref(), Some("已处理"));
            }
            other => panic!("unexpected kind {other:?}"),
        }

        let result = expect_event(parse_stdout(
            &task,
            r#"@@PM_EVENT {"type":"result","title":"备份结果","items":[{"label":"文件数","value":1250},{"label":"总大小","value":"4.8 GB"},{"label":"校验通过","value":true},{"label":"备注","value":null}]}"#,
        ));
        match result.kind {
            EventKind::Result(e) => {
                assert_eq!(e.title.as_deref(), Some("备份结果"));
                assert_eq!(e.items.len(), 4);
                assert_eq!(e.items[0].label, "文件数");
                assert!(matches!(e.items[0].value, ScalarValue::Number(_)));
                assert_eq!(
                    e.items[1].value,
                    ScalarValue::String("4.8 GB".to_string())
                );
                assert_eq!(e.items[2].value, ScalarValue::Bool(true));
                assert_eq!(e.items[3].value, ScalarValue::Null);
            }
            other => panic!("unexpected kind {other:?}"),
        }

        let link = expect_event(parse_stdout(
            &task,
            r#"@@PM_EVENT {"type":"link","label":"查看报告","url":"https://example.local/report/123","description":"完整报告"}"#,
        ));
        match link.kind {
            EventKind::Link(e) => {
                assert_eq!(e.label, "查看报告");
                assert_eq!(e.url, "https://example.local/report/123");
                assert_eq!(e.description.as_deref(), Some("完整报告"));
            }
            other => panic!("unexpected kind {other:?}"),
        }

        let artifact = expect_event(parse_stdout(
            &task,
            r#"@@PM_EVENT {"type":"artifact","kind":"file","label":"本次备份","path":"D:\\Backups\\2026-11-12.zip","description":"完整备份压缩包"}"#,
        ));
        match artifact.kind {
            EventKind::Artifact(e) => {
                assert_eq!(e.kind, ArtifactKind::File);
                assert_eq!(e.label, "本次备份");
                assert_eq!(e.path, r"D:\Backups\2026-11-12.zip");
                assert_eq!(e.description.as_deref(), Some("完整备份压缩包"));
            }
            other => panic!("unexpected kind {other:?}"),
        }

        let notify = expect_event(parse_stdout(
            &task,
            r#"@@PM_EVENT {"type":"notify","level":"warning","title":"磁盘空间不足","message":"剩余空间低于 10 GB"}"#,
        ));
        match notify.kind {
            EventKind::Notify(e) => {
                assert_eq!(e.level, NotifyLevel::Warning);
                assert_eq!(e.title, "磁盘空间不足");
                assert_eq!(e.message, "剩余空间低于 10 GB");
            }
            other => panic!("unexpected kind {other:?}"),
        }

        let service = parser_at("1.0", ScriptKind::Service);
        let ready = expect_event(parse_stdout(
            &service,
            r#"@@PM_EVENT {"type":"service.ready","url":"http://192.168.1.10:8080","message":"媒体服务已启动","links":[{"label":"管理页面","url":"http://192.168.1.10:8080/admin"}]}"#,
        ));
        match ready.kind {
            EventKind::ServiceReady(e) => {
                assert_eq!(e.url, "http://192.168.1.10:8080");
                assert_eq!(e.message.as_deref(), Some("媒体服务已启动"));
                assert_eq!(e.links.len(), 1);
                assert_eq!(e.links[0].label, "管理页面");
            }
            other => panic!("unexpected kind {other:?}"),
        }
    }

    #[test]
    fn ui_blocks_accepts_all_eleven_block_kinds_and_applies_defaults() {
        let plugin = parser_at("1.2", ScriptKind::Plugin);
        let blocks = json!([
            {"kind":"heading","level":2,"text":"本次生成结果"},
            {"kind":"text","text":"段落","tone":"muted"},
            {"kind":"markdown","content":"### 摘要\n- **加粗**"},
            {"kind":"alert","level":"warning","title":"注意","message":"空间不足"},
            {"kind":"kv","title":"信息","items":[{"label":"文件数","value":128},{"label":"目录","value":"D:\\Outputs"},{"label":"通过","value":true}]},
            {"kind":"stats","items":[{"label":"处理张数","value":4,"unit":"张","tone":"success"}]},
            {"kind":"table","searchable":true,"columns":[{"key":"name","label":"名称","align":"left"},{"key":"sizeMb","label":"大小","align":"right"}],"rows":[{"name":"demo.mp4","sizeMb":14.2}]},
            {"kind":"chart","chartType":"pie","labels":["成功","失败"],"series":[{"name":"数量","values":[3,1]}]},
            {"kind":"media-gallery","columns":2,"items":[{"mediaType":"image","path":"D:\\Outputs\\01.png","label":"成图 1"}]},
            {"kind":"form","formId":"gen_form","fields":[
                {"key":"prompt","label":"提示词","type":"text","required":true,"maxLength":100,"default":"hi"},
                {"key":"count","label":"数量","type":"number","integer":true,"min":1,"max":8,"default":4},
                {"key":"style","label":"风格","type":"select","options":[{"label":"电影","value":"cinematic"},{"label":"写实","value":"realistic"}],"default":"cinematic"},
                {"key":"outputDir","label":"目录","type":"directory"}
            ],"onSubmit":{"kind":"invoke_action","targetId":"generate"}},
            {"kind":"actions","items":[
                {"label":"扫描","variant":"primary","action":{"kind":"invoke_action","actionId":"scan","payload":{"force":true}}},
                {"label":"复制","action":{"kind":"copy_text","text":"hello"}},
                {"label":"视图","action":{"kind":"open_view","viewId":"studio"}},
                {"label":"文档","action":{"kind":"open_url","url":"https://example.local/docs"}},
                {"label":"任务","action":{"kind":"run_task","targetId":"home.example.task","inputs":{}}}
            ]}
        ]);
        let event = expect_event(parse_value(
            &plugin,
            &json!({"type":"ui.blocks","sectionId":"gallery","mode":"replace","blocks":blocks}),
        ));
        match event.kind {
            EventKind::UiBlocks(e) => {
                assert_eq!(e.section_id, "gallery");
                assert_eq!(e.mode, UiBlocksMode::Replace);
                assert_eq!(e.blocks.len(), 11);
                assert!(e.blocks.iter().all(UiBlockSlot::is_valid));
            }
            other => panic!("unexpected kind {other:?}"),
        }

        let event = expect_event(parse_value(
            &plugin,
            &json!({"type":"ui.blocks","blocks":[{"kind":"heading","level":1,"text":"Hi"}]}),
        ));
        match event.kind {
            EventKind::UiBlocks(e) => {
                assert_eq!(e.section_id, "default");
                assert_eq!(e.mode, UiBlocksMode::Append);
                assert_eq!(e.blocks.len(), 1);
            }
            other => panic!("unexpected kind {other:?}"),
        }

        let event = expect_event(parse_value(
            &plugin,
            &json!({"type":"ui.blocks","sectionId":"old","mode":"replace","blocks":[]}),
        ));
        match event.kind {
            EventKind::UiBlocks(e) => assert!(e.blocks.is_empty()),
            other => panic!("unexpected kind {other:?}"),
        }
    }

    #[test]
    fn ui_blocks_requires_protocol_version_at_least_1_2() {
        let valid = json!({"type":"ui.blocks","blocks":[{"kind":"text","text":"hi"}]});
        let old_task = parser_at("1.1", ScriptKind::Task);
        let diag = expect_invalid_code(
            parse_value(&old_task, &valid),
            WarningCode::UnsupportedProtocolVersion,
        );
        assert_eq!(diag.event_type.as_deref(), Some("ui.blocks"));
        assert!(diag.raw_line.starts_with("@@PM_EVENT "));
        assert!(diag.raw_payload.is_some());

        let old_plugin = parser_at("1.0", ScriptKind::Plugin);
        expect_invalid_code(
            parse_value(&old_plugin, &valid),
            WarningCode::UnsupportedProtocolVersion,
        );

        let newer = parser_at("1.10", ScriptKind::Task);
        expect_event(parse_value(&newer, &valid));
    }

    #[test]
    fn service_ready_is_only_applicable_to_service_scripts() {
        let ready = json!({"type":"service.ready","url":"http://127.0.0.1:8080"});
        for kind in [ScriptKind::Task, ScriptKind::Plugin] {
            let parser = parser_at("1.2", kind);
            let diag = expect_invalid_code(
                parse_value(&parser, &ready),
                WarningCode::UnsupportedScriptKind,
            );
            assert_eq!(diag.event_type.as_deref(), Some("service.ready"));
        }
        let service = parser_at("1.0", ScriptKind::Service);
        expect_event(parse_value(&service, &ready));
    }

    #[test]
    fn unknown_and_malformed_events_warn_without_side_effects() {
        let parser = parser_at("1.2", ScriptKind::Task);

        let unknown = expect_invalid_code(
            parse_stdout(&parser, r#"@@PM_EVENT {"type":"future.event","x":1}"#),
            WarningCode::UnknownEventType,
        );
        assert_eq!(unknown.event_type.as_deref(), Some("future.event"));
        assert_eq!(
            unknown.raw_line,
            r#"@@PM_EVENT {"type":"future.event","x":1}"#
        );

        let missing_type = expect_invalid_code(
            parse_stdout(&parser, r#"@@PM_EVENT {"message":"x"}"#),
            WarningCode::MissingType,
        );
        assert_eq!(missing_type.event_type, None);

        let bad_type = expect_invalid_code(
            parse_stdout(&parser, r#"@@PM_EVENT {"type":123}"#),
            WarningCode::InvalidType,
        );
        assert_eq!(bad_type.event_type, None);

        let bad_json = expect_invalid_code(
            parse_stdout(&parser, r#"@@PM_EVENT {"type":"status","#),
            WarningCode::InvalidJson,
        );
        assert!(bad_json.raw_line.contains(r#"{"type":"status""#));

        // Prefix requires exactly one ASCII space and then compact JSON.
        expect_invalid_code(
            parse_stdout(&parser, r#"@@PM_EVENT  {"type":"status","message":"x"}"#),
            WarningCode::InvalidJson,
        );
        expect_invalid_code(
            parse_stdout(&parser, r#"@@PM_EVENT []"#),
            WarningCode::InvalidJson,
        );

        let schema = expect_invalid(parse_stdout(
            &parser,
            r#"@@PM_EVENT {"type":"status","message":""}"#,
        ));
        assert_eq!(schema.code, WarningCode::SchemaViolation);
    }

    #[test]
    fn single_bad_event_does_not_block_following_lines() {
        let parser = parser_at("1.2", ScriptKind::Task);
        let mut framer = LineFramer::new();
        let input = concat!(
            "plain log\n",
            "@@PM_EVENT {bad\n",
            "@@PM_EVENT {\"type\":\"unknown.event\"}\n",
            "@@PM_EVENT {\"type\":\"status\",\"message\":\"ok\"}\n"
        );
        let frames = framer.push(Stream::Stdout, input.as_bytes());
        assert_eq!(frames.len(), 4);
        let results: Vec<LineParse> = frames.iter().map(|f| parser.parse_line(f)).collect();
        let (log, warnings) = expect_log(results[0].clone(), Stream::Stdout);
        assert_eq!(log.text, "plain log");
        assert!(warnings.is_empty());
        expect_invalid_code(results[1].clone(), WarningCode::InvalidJson);
        expect_invalid_code(results[2].clone(), WarningCode::UnknownEventType);
        let event = expect_event(results[3].clone());
        assert!(matches!(event.kind, EventKind::Status(_)));
    }

    #[test]
    fn invalid_utf8_events_are_rejected_and_logs_are_replaced() {
        let parser = parser_at("1.2", ScriptKind::Task);

        let event_frame =
            frame_bytes(Stream::Stdout, b"@@PM_EVENT {\"type\":\"status\",\"message\":\"\xff\"}\n");
        assert!(event_frame.is_event);
        assert!(event_frame.invalid_utf8);
        let parse = parser.parse_line(&event_frame);
        let diag = expect_invalid_code(parse, WarningCode::InvalidUtf8Event);
        assert_eq!(diag.event_type, None);

        let log_frame = frame_bytes(Stream::Stdout, b"bad \xff log\n");
        let parse = parser.parse_line(&log_frame);
        let (log, warnings) = expect_log(parse, Stream::Stdout);
        assert_eq!(log.text, "bad \u{FFFD} log");
        assert!(log.invalid_utf8);
        assert!(warnings.iter().any(|w| w.code == WarningCode::InvalidUtf8Log));
    }

    #[test]
    fn stderr_and_non_line_start_prefixes_are_plain_logs() {
        let parser = parser_at("1.2", ScriptKind::Task);
        let json_line = r#"@@PM_EVENT {"type":"status","message":"x"}"#;

        let parse = parser.parse_line(&frame_bytes(Stream::Stderr, json_line.as_bytes()));
        let (log, warnings) = expect_log(parse, Stream::Stderr);
        assert_eq!(log.text, json_line);
        assert!(warnings.is_empty());

        for line in [
            format!(" {json_line}"),
            format!("\t{json_line}"),
            format!("\u{FEFF}{json_line}"),
            "@@PM_EVENT\t{\"type\":\"status\",\"message\":\"x\"}".to_string(),
            "@@PM_EVENT{\"type\":\"status\",\"message\":\"x\"}".to_string(),
            "@@PM_EVENTX {\"type\":\"status\",\"message\":\"x\"}".to_string(),
        ] {
            let parse = parse_stdout(&parser, &line);
            let (log, warnings) = expect_log(parse, Stream::Stdout);
            assert_eq!(log.text, line);
            assert!(warnings.is_empty(), "line={line:?}");
        }
    }

    #[test]
    fn event_size_boundary_is_64_kib_on_the_full_line() {
        let parser = parser_at("1.2", ScriptKind::Task);
        // `result` string values have no per-field length limit, so they can
        // legally fill the 64 KiB event budget exactly.
        let base = r#"@@PM_EVENT {"type":"result","items":[{"label":"a","value":""}]}"#;
        let fill = MAX_EVENT_BYTES - base.len();
        let exact_value = json!({"type":"result","items":[{"label":"a","value":"a".repeat(fill)}]});
        let exact = event_line(&exact_value);
        assert_eq!(exact.len(), MAX_EVENT_BYTES);
        let event = expect_event(parse_stdout(&parser, &exact));
        match event.kind {
            EventKind::Result(e) => match &e.items[0].value {
                ScalarValue::String(s) => assert_eq!(s.len(), fill),
                other => panic!("unexpected value {other:?}"),
            },
            other => panic!("unexpected kind {other:?}"),
        }

        let over_value =
            json!({"type":"result","items":[{"label":"a","value":"a".repeat(fill + 1)}]});
        let over = event_line(&over_value);
        assert_eq!(over.len(), MAX_EVENT_BYTES + 1);
        let parse = parse_stdout(&parser, &over);
        let diag = expect_invalid_code(parse, WarningCode::EventTooLarge);
        assert_eq!(diag.raw_line.len(), MAX_EVENT_BYTES + 1);

        // A truncated (>1 MiB) event line is still too large, not misparsed.
        let mut huge = b"@@PM_EVENT ".to_vec();
        huge.resize(MAX_LINE_BYTES + 32, b'x');
        huge.push(b'\n');
        let frame = frame_bytes(Stream::Stdout, &huge);
        assert!(frame.truncated);
        let parse = parser.parse_line(&frame);
        expect_invalid_code(parse, WarningCode::EventTooLarge);

        // Subsequent valid events still parse.
        let ok = expect_event(parse_stdout(
            &parser,
            r#"@@PM_EVENT {"type":"status","message":"ok"}"#,
        ));
        assert!(matches!(ok.kind, EventKind::Status(_)));
    }

    #[test]
    fn progress_cross_field_and_numeric_checks() {
        let parser = parser_at("1.2", ScriptKind::Task);
        let ok = expect_event(parse_stdout(
            &parser,
            r#"@@PM_EVENT {"type":"progress","current":0.5,"total":1.5}"#,
        ));
        assert!(matches!(ok.kind, EventKind::Progress(_)));

        let ok = expect_event(parse_stdout(
            &parser,
            r#"@@PM_EVENT {"type":"progress","current":100,"total":100}"#,
        ));
        assert!(matches!(ok.kind, EventKind::Progress(_)));

        let diag = expect_invalid(parse_stdout(
            &parser,
            r#"@@PM_EVENT {"type":"progress","current":101,"total":100}"#,
        ));
        assert_eq!(diag.code, WarningCode::ProgressOutOfRange);

        for bad in [
            r#"@@PM_EVENT {"type":"progress","current":-1,"total":100}"#,
            r#"@@PM_EVENT {"type":"progress","current":1,"total":0}"#,
            r#"@@PM_EVENT {"type":"progress","current":"30","total":100}"#,
        ] {
            expect_invalid(parse_stdout(&parser, bad));
        }
        expect_invalid(parse_stdout(
            &parser,
            &format!(
                r#"@@PM_EVENT {{"type":"progress","current":1,"total":100,"message":"{}"}}"#,
                "x".repeat(1001)
            ),
        ));
        expect_invalid_code(
            parse_stdout(
                &parser,
                r#"@@PM_EVENT {"type":"progress","current":NaN,"total":100}"#,
            ),
            WarningCode::InvalidJson,
        );
        expect_invalid_code(
            parse_stdout(
                &parser,
                r#"@@PM_EVENT {"type":"progress","current":1,"total":Infinity}"#,
            ),
            WarningCode::InvalidJson,
        );
    }

    #[test]
    fn result_event_checks_items_and_flat_scalar_values() {
        let parser = parser_at("1.2", ScriptKind::Task);
        expect_event(parse_value(
            &parser,
            &json!({"type":"result","items":[
                {"label":"a","value":"x"},
                {"label":"b","value":1.5},
                {"label":"c","value":false},
                {"label":"d","value":null}
            ],"future":123}),
        ));

        for bad in [
            json!({"type":"result","items":[]}),
            json!({"type":"result","title":"x"}),
            json!({"type":"result","items":[{"label":"a","value":{"nested":1}}]}),
            json!({"type":"result","items":[{"label":"a","value":[1]}]}),
            json!({"type":"result","items":[{"label":"","value":1}]}),
            json!({"type":"result","items":[{"value":1}]}),
            json!({"type":"result","title":"x".repeat(101),"items":[{"label":"a","value":1}]}),
            json!({"type":"result","items":(0..51).map(|i| json!({"label":format!("l{i}"),"value":i})).collect::<Vec<_>>()}),
        ] {
            expect_invalid(parse_value(&parser, &bad));
        }
    }

    #[test]
    fn link_event_requires_absolute_http_or_https_url() {
        let parser = parser_at("1.2", ScriptKind::Task);
        let event = expect_event(parse_value(
            &parser,
            &json!({"type":"link","label":"查看","url":"http://example.local/x","description":"说明"}),
        ));
        match event.kind {
            EventKind::Link(e) => assert_eq!(e.url, "http://example.local/x"),
            other => panic!("unexpected kind {other:?}"),
        }

        for bad_url in [
            "ftp://example.local/x",
            "file:///C:/x",
            "javascript:alert(1)",
            "/relative/path",
            "example.local/x",
            "http://",
            "https://",
        ] {
            let parse = parse_value(
                &parser,
                &json!({"type":"link","label":"x","url":bad_url}),
            );
            expect_invalid(parse);
        }
        let too_long = format!("https://example.local/{}", "a".repeat(2048));
        expect_invalid(parse_value(
            &parser,
            &json!({"type":"link","label":"x","url":too_long}),
        ));
        expect_invalid(parse_value(
            &parser,
            &json!({"type":"link","label":"","url":"https://example.local"}),
        ));
        expect_invalid(parse_value(
            &parser,
            &json!({"type":"link","label":"x","url":"https://example.local","description":"a".repeat(501)}),
        ));
    }

    #[test]
    fn artifact_event_requires_local_drive_absolute_path() {
        let parser = parser_at("1.2", ScriptKind::Task);
        for path in [r"D:\Backups\2026-11-12.zip", "C:/tmp/report.pdf"] {
            let event = expect_event(parse_value(
                &parser,
                &json!({"type":"artifact","kind":"file","label":"产物","path":path}),
            ));
            match event.kind {
                EventKind::Artifact(e) => assert_eq!(e.path, path),
                other => panic!("unexpected kind {other:?}"),
            }
        }
        let event = expect_event(parse_value(
            &parser,
            &json!({"type":"artifact","kind":"directory","label":"目录","path":r"D:\Reports\2026-11-12"}),
        ));
        match event.kind {
            EventKind::Artifact(e) => assert_eq!(e.kind, ArtifactKind::Directory),
            other => panic!("unexpected kind {other:?}"),
        }

        for bad_path in [
            r"relative\path",
            r"C:relative",
            r"C:",
            r"\\server\share\file",
            r"\\?\UNC\server\share\file",
            r"\\.\pipe\name",
            r"\\?\C:\temp\file",
            "D:\\bad\u{0}name",
            "/tmp/file",
        ] {
            let parse = parse_value(
                &parser,
                &json!({"type":"artifact","kind":"file","label":"x","path":bad_path}),
            );
            let diag = expect_invalid(parse);
            assert_eq!(diag.code, WarningCode::InvalidArtifactPath, "path={bad_path:?}");
        }
        let too_long = format!("C:\\{}", "a".repeat(32_766));
        assert!(too_long.encode_utf16().count() > 32_767);
        let diag = expect_invalid(parse_value(
            &parser,
            &json!({"type":"artifact","kind":"file","label":"x","path":too_long}),
        ));
        assert_eq!(diag.code, WarningCode::InvalidArtifactPath);

        expect_invalid(parse_value(
            &parser,
            &json!({"type":"artifact","kind":"other","label":"x","path":r"D:\x"}),
        ));
        expect_invalid(parse_value(
            &parser,
            &json!({"type":"artifact","kind":"file","label":"","path":r"D:\x"}),
        ));
        expect_invalid(parse_value(
            &parser,
            &json!({"type":"artifact","kind":"file","label":"x","path":r"D:\x","description":"a".repeat(501)}),
        ));
    }

    #[test]
    fn notify_event_checks_level_and_length_limits() {
        let parser = parser_at("1.2", ScriptKind::Task);
        for (level, expected) in [
            ("info", NotifyLevel::Info),
            ("warning", NotifyLevel::Warning),
            ("error", NotifyLevel::Error),
        ] {
            let event = expect_event(parse_value(
                &parser,
                &json!({"type":"notify","level":level,"title":"标题","message":"内容"}),
            ));
            match event.kind {
                EventKind::Notify(e) => assert_eq!(e.level, expected),
                other => panic!("unexpected kind {other:?}"),
            }
        }
        for bad in [
            json!({"type":"notify","level":"debug","title":"t","message":"m"}),
            json!({"type":"notify","level":"info","title":"","message":"m"}),
            json!({"type":"notify","level":"info","title":"t".repeat(121),"message":"m"}),
            json!({"type":"notify","level":"info","title":"t","message":""}),
            json!({"type":"notify","level":"info","title":"t","message":"m".repeat(1001)}),
            json!({"type":"notify","level":"info","title":"t"}),
        ] {
            expect_invalid(parse_value(&parser, &bad));
        }
    }

    #[test]
    fn service_ready_checks_links_and_urls() {
        let parser = parser_at("1.2", ScriptKind::Service);
        let links: Vec<Value> = (0..20)
            .map(|i| json!({"label": format!("l{i}"), "url": format!("https://example.local/{i}")}))
            .collect();
        let event = expect_event(parse_value(
            &parser,
            &json!({"type":"service.ready","url":"https://example.local","links":links}),
        ));
        match event.kind {
            EventKind::ServiceReady(e) => assert_eq!(e.links.len(), 20),
            other => panic!("unexpected kind {other:?}"),
        }

        let too_many: Vec<Value> = (0..21)
            .map(|i| json!({"label": format!("l{i}"), "url": format!("https://example.local/{i}")}))
            .collect();
        for bad in [
            json!({"type":"service.ready","url":"ftp://example.local"}),
            json!({"type":"service.ready","url":"/relative"}),
            json!({"type":"service.ready","url":"http://"}),
            json!({"type":"service.ready","url":"https://example.local","links":too_many}),
            json!({"type":"service.ready","url":"https://example.local","links":[{"label":"x","url":"ftp://x"}]}),
            json!({"type":"service.ready","url":"https://example.local","links":[{"label":"","url":"https://x"}]}),
            json!({"type":"service.ready","url":"https://example.local","message":"a".repeat(501)}),
        ] {
            expect_invalid(parse_value(&parser, &bad));
        }
    }

    fn ui(blocks: Value) -> Value {
        json!({"type":"ui.blocks","blocks":blocks})
    }

    fn ui_with(block: Value) -> Value {
        ui(json!([block]))
    }

    #[test]
    fn ui_blocks_enforces_script_kind_dependent_action_rules() {
        let task = parser_at("1.2", ScriptKind::Task);
        let plugin = parser_at("1.2", ScriptKind::Plugin);

        let invoke_form = ui_with(json!({
            "kind":"form","formId":"f",
            "fields":[{"key":"x","label":"X","type":"string"}],
            "onSubmit":{"kind":"invoke_action","targetId":"act"}
        }));
        let (ui, warnings) = expect_partial_ui(parse_value(&task, &invoke_form));
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].code, WarningCode::ForbiddenAction);
        assert_eq!(warnings[0].position, Some(0));
        let placeholder = ui.blocks[0].as_placeholder().expect("forbidden form is placeholder");
        assert_eq!(placeholder.index, 0);
        assert_eq!(placeholder.claimed_kind.as_deref(), Some("form"));
        assert_eq!(placeholder.code, WarningCode::ForbiddenAction);
        expect_event(parse_value(&plugin, &invoke_form));

        let invoke_actions = ui_with(json!({
            "kind":"actions",
            "items":[{"label":"go","action":{"kind":"invoke_action","actionId":"act"}}]
        }));
        let (ui, warnings) = expect_partial_ui(parse_value(&task, &invoke_actions));
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].code, WarningCode::ForbiddenAction);
        assert_eq!(warnings[0].position, Some(0));
        let placeholder = ui.blocks[0]
            .as_placeholder()
            .expect("forbidden actions block is placeholder");
        assert_eq!(placeholder.index, 0);
        assert_eq!(placeholder.claimed_kind.as_deref(), Some("actions"));
        assert_eq!(placeholder.code, WarningCode::ForbiddenAction);
        expect_event(parse_value(&plugin, &invoke_actions));

        // Non-privileged actions are structurally accepted for task/service;
        // authorization is enforced by the host at execution time.
        let safe_actions = ui_with(json!({
            "kind":"actions",
            "items":[
                {"label":"copy","action":{"kind":"copy_text","text":"abc"}},
                {"label":"open","action":{"kind":"open_url","url":"https://example.local"}},
                {"label":"view","action":{"kind":"open_view","viewId":"main"}},
                {"label":"task","action":{"kind":"run_task","targetId":"home.example.task"}}
            ]
        }));
        expect_event(parse_value(&task, &safe_actions));
    }

    #[test]
    fn ui_blocks_enforces_cross_field_semantics() {
        let parser = parser_at("1.2", ScriptKind::Task);

        let valid_form = json!({
            "kind":"form","formId":"f",
            "fields":[
                {"key":"x","label":"X","type":"string","minLength":1,"maxLength":4,"default":"ab","pattern":"^[a-z]+$"},
                {"key":"n","label":"N","type":"number","min":1,"max":5,"default":2.5},
                {"key":"b","label":"B","type":"boolean","default":false},
                {"key":"s","label":"S","type":"select","options":[{"label":"A","value":"a"},{"label":"B","value":"b"}],"default":"a"},
                {"key":"f","label":"F","type":"file","default":"C:\\data\\x.txt"},
                {"key":"d","label":"D","type":"directory"}
            ],
            "onSubmit":{"kind":"run_task","targetId":"home.example.task"}
        });
        expect_event(parse_value(&parser, &ui_with(valid_form)));

        let invalid_blocks = vec![
            json!({"kind":"form","formId":"f","fields":[
                {"key":"x","label":"X","type":"string"},
                {"key":"x","label":"Y","type":"string"}
            ],"onSubmit":{"kind":"run_task","targetId":"home.example.task"}}),
            json!({"kind":"form","formId":"f","fields":[
                {"key":"x","label":"X","type":"string","minLength":5,"maxLength":4}
            ],"onSubmit":{"kind":"run_task","targetId":"home.example.task"}}),
            json!({"kind":"form","formId":"f","fields":[
                {"key":"x","label":"X","type":"number","min":5,"max":4}
            ],"onSubmit":{"kind":"run_task","targetId":"home.example.task"}}),
            json!({"kind":"form","formId":"f","fields":[
                {"key":"x","label":"X","type":"number","integer":true,"default":1.5}
            ],"onSubmit":{"kind":"run_task","targetId":"home.example.task"}}),
            json!({"kind":"form","formId":"f","fields":[
                {"key":"x","label":"X","type":"number","min":2,"default":1}
            ],"onSubmit":{"kind":"run_task","targetId":"home.example.task"}}),
            json!({"kind":"form","formId":"f","fields":[
                {"key":"s","label":"S","type":"select","options":[{"label":"A","value":"a"},{"label":"B","value":"a"}]}
            ],"onSubmit":{"kind":"run_task","targetId":"home.example.task"}}),
            json!({"kind":"form","formId":"f","fields":[
                {"key":"s","label":"S","type":"select","options":[{"label":"A","value":"a"}],"default":"b"}
            ],"onSubmit":{"kind":"run_task","targetId":"home.example.task"}}),
            json!({"kind":"form","formId":"f","fields":[
                {"key":"x","label":"X","type":"string","pattern":"(?=a)"}
            ],"onSubmit":{"kind":"run_task","targetId":"home.example.task"}}),
            json!({"kind":"form","formId":"f","fields":[
                {"key":"x","label":"X","type":"string","pattern":"^[a-z]+$","default":"123"}
            ],"onSubmit":{"kind":"run_task","targetId":"home.example.task"}}),
            json!({"kind":"form","formId":"f","fields":[
                {"key":"f","label":"F","type":"file","default":"relative\\x.txt"}
            ],"onSubmit":{"kind":"run_task","targetId":"home.example.task"}}),
            json!({"kind":"table","columns":[{"key":"a","label":"A"},{"key":"a","label":"B"}],"rows":[]}),
            json!({"kind":"table","columns":[{"key":"a","label":"A"}],"rows":[{"b":1}]}),
            json!({"kind":"chart","chartType":"line","labels":["a","b"],"series":[{"name":"s","values":[1]}]}),
            json!({"kind":"chart","chartType":"pie","labels":["a"],"series":[{"name":"s","values":[1]},{"name":"t","values":[2]}]}),
            json!({"kind":"chart","chartType":"pie","labels":["a","b"],"series":[{"name":"s","values":[1,-1]}]}),
            json!({"kind":"media-gallery","items":[{"mediaType":"image","path":"relative\\a.png"}]}),
            json!({"kind":"media-gallery","items":[{"mediaType":"image","path":"\\\\server\\share\\a.png"}]}),
            json!({"kind":"actions","items":[{"label":"copy","action":{"kind":"copy_text","text":"a".repeat(16_385)}}]}),
            json!({"kind":"actions","items":[{"label":"open","action":{"kind":"open_url","url":"ftp://example.local"}}]}),
            json!({"kind":"heading","level":4,"text":"x"}),
            json!({"kind":"text","text":""}),
        ];
        for bad in invalid_blocks {
            let (ui, warnings) = expect_partial_ui(parse_value(&parser, &ui_with(bad.clone())));
            assert_eq!(warnings.len(), 1, "block={bad}");
            let warning = &warnings[0];
            assert_eq!(warning.position, Some(0), "block={bad}");
            assert!(
                matches!(
                    warning.code,
                    WarningCode::InvalidUiBlocks
                        | WarningCode::SchemaViolation
                        | WarningCode::InvalidUrl
                ),
                "unexpected code for {bad}: {:?}",
                warning.code
            );
            assert_eq!(ui.blocks.len(), 1, "block={bad}");
            let placeholder = ui.blocks[0]
                .as_placeholder()
                .unwrap_or_else(|| panic!("bad block must be placeholder: {bad}"));
            assert_eq!(placeholder.index, 0);
            assert_eq!(placeholder.code, warning.code);
            assert!(placeholder.detail.contains("blocks[0]"), "detail={}", placeholder.detail);
            assert!(
                placeholder.claimed_kind.is_some(),
                "claimed kind should be retained as label for {bad}"
            );
            assert!(
                !format!("{placeholder:?}").contains(&bad.to_string()),
                "placeholder must not embed raw block JSON: {bad}"
            );
        }

        // Missing row cells are allowed; rows only need to use declared keys.
        expect_event(parse_value(
            &parser,
            &ui_with(json!({"kind":"table","columns":[{"key":"a","label":"A"},{"key":"b","label":"B"}],"rows":[{"a":1}]})),
        ));

        // copy_text limit is 16 KiB in UTF-8 bytes.
        let too_big = "中".repeat(6000); // 18,000 bytes, 6,000 chars
        let (ui, warnings) = expect_partial_ui(parse_value(
            &parser,
            &ui_with(json!({"kind":"actions","items":[{"label":"copy","action":{"kind":"copy_text","text":too_big}}]})),
        ));
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].code, WarningCode::InvalidUiBlocks);
        assert_eq!(warnings[0].position, Some(0));
        assert_eq!(
            ui.blocks[0].as_placeholder().unwrap().code,
            WarningCode::InvalidUiBlocks
        );
    }

    #[test]
    fn ui_blocks_good_bad_good_preserves_order_and_safe_placeholder() {
        let parser = parser_at("1.2", ScriptKind::Task);
        let bad_block = json!({"kind":"heading","level":4,"text":"SECRET_EXEC_PAYLOAD"});
        let event = ui(json!([
            {"kind":"text","text":"first"},
            bad_block.clone(),
            {"kind":"text","text":"last"}
        ]));
        let (ui, warnings) = expect_partial_ui(parse_value(&parser, &event));
        assert_eq!(ui.blocks.len(), 3);
        assert_valid_text(&ui.blocks[0], "first");
        let placeholder = ui.blocks[1]
            .as_placeholder()
            .expect("bad middle block must be a placeholder");
        assert_eq!(placeholder.index, 1);
        assert_eq!(placeholder.claimed_kind.as_deref(), Some("heading"));
        assert_eq!(placeholder.code, WarningCode::SchemaViolation);
        assert!(placeholder.detail.contains("blocks[1]"));
        assert_valid_text(&ui.blocks[2], "last");
        assert_eq!(ui.valid_blocks().count(), 2);
        assert_eq!(ui.placeholders().count(), 1);

        // Rejected payload must never appear in executable block slots or the
        // safe placeholder; it is retained only in diagnostics.
        assert!(!format!("{:?}", ui.blocks).contains("SECRET_EXEC_PAYLOAD"));
        assert!(!format!("{placeholder:?}").contains("SECRET_EXEC_PAYLOAD"));
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].code, WarningCode::SchemaViolation);
        assert_eq!(warnings[0].position, Some(1));
        assert!(warnings[0].message.contains("blocks[1]"));
        assert_eq!(
            serde_json::from_str::<Value>(&warnings[0].raw).unwrap(),
            bad_block
        );
    }

    #[test]
    fn ui_blocks_multiple_bad_blocks_report_each_original_position() {
        let parser = parser_at("1.2", ScriptKind::Task);
        let bad_table = json!({"kind":"table","columns":[{"key":"a","label":"A"},{"key":"a","label":"B"}],"rows":[]});
        let bad_schema = json!({"kind":"unknown-kind","text":"SECRET_NOPE"});
        let bad_form = json!({
            "kind":"form","formId":"f",
            "fields":[{"key":"x","label":"X","type":"string"}],
            "onSubmit":{"kind":"invoke_action","targetId":"act"}
        });
        let event = ui(json!([
            {"kind":"text","text":"first"},
            bad_table,
            bad_schema,
            bad_form,
            {"kind":"text","text":"last"}
        ]));
        let (ui, warnings) = expect_partial_ui(parse_value(&parser, &event));
        assert_eq!(warnings.len(), 3);
        let positions: Vec<usize> = warnings
            .iter()
            .map(|w| w.position.expect("positioned warning"))
            .collect();
        assert_eq!(positions, vec![1, 2, 3]);
        let codes: Vec<WarningCode> = warnings.iter().map(|w| w.code).collect();
        assert_eq!(
            codes,
            vec![
                WarningCode::InvalidUiBlocks,
                WarningCode::SchemaViolation,
                WarningCode::ForbiddenAction
            ]
        );

        assert_eq!(ui.blocks.len(), 5);
        assert_valid_text(&ui.blocks[0], "first");
        assert_valid_text(&ui.blocks[4], "last");
        for (slot_pos, warning_index) in [(1usize, 0usize), (2, 1), (3, 2)] {
            let placeholder = ui.blocks[slot_pos]
                .as_placeholder()
                .unwrap_or_else(|| panic!("slot {slot_pos} must be placeholder"));
            assert_eq!(placeholder.index, slot_pos);
            assert_eq!(placeholder.code, warnings[warning_index].code);
            assert_eq!(warnings[warning_index].position, Some(slot_pos));
            assert!(placeholder.detail.contains(&format!("blocks[{slot_pos}]")));
        }
        assert_eq!(
            ui.blocks[1].as_placeholder().unwrap().claimed_kind.as_deref(),
            Some("table")
        );
        assert_eq!(
            ui.blocks[2].as_placeholder().unwrap().claimed_kind.as_deref(),
            Some("unknown-kind")
        );
        assert_eq!(
            ui.blocks[3].as_placeholder().unwrap().claimed_kind.as_deref(),
            Some("form")
        );
        assert!(!format!("{:?}", ui.blocks).contains("SECRET_NOPE"));
        assert_eq!(
            serde_json::from_str::<Value>(&warnings[1].raw).unwrap(),
            bad_schema
        );
    }

    #[test]
    fn ui_blocks_all_bad_blocks_yield_all_placeholders() {
        let parser = parser_at("1.2", ScriptKind::Task);
        let event = ui(json!([
            {"kind":"heading","level":4,"text":"x"},
            {"kind":"text","text":""},
            {"kind":"table","columns":[{"key":"a","label":"A"},{"key":"a","label":"B"}],"rows":[]}
        ]));
        let (ui, warnings) = expect_partial_ui(parse_value(&parser, &event));
        assert_eq!(ui.blocks.len(), 3);
        assert_eq!(ui.valid_blocks().count(), 0);
        assert_eq!(ui.placeholders().count(), 3);
        let positions: Vec<usize> = warnings.iter().map(|w| w.position.unwrap()).collect();
        assert_eq!(positions, vec![0, 1, 2]);
        for (index, slot) in ui.blocks.iter().enumerate() {
            let placeholder = slot.as_placeholder().expect("all slots are placeholders");
            assert_eq!(placeholder.index, index);
            assert_eq!(placeholder.code, warnings[index].code);
            assert!(matches!(
                placeholder.code,
                WarningCode::SchemaViolation | WarningCode::InvalidUiBlocks
            ));
            assert_eq!(
                serde_json::from_str::<Value>(&warnings[index].raw).unwrap(),
                event["blocks"][index]
            );
        }
    }

    #[test]
    fn ui_blocks_invalid_outer_rejects_whole_event_and_recovers_next_line() {
        let parser = parser_at("1.2", ScriptKind::Task);
        let outer_bad = event_line(&json!({
            "type":"ui.blocks",
            "mode":"merge",
            "blocks":[{"kind":"text","text":"would-be-valid"}]
        }));
        let valid_status =
            event_line(&json!({"type":"status","message":"after outer failure"}));
        let valid_ui = event_line(&json!({
            "type":"ui.blocks",
            "blocks":[{"kind":"heading","level":2,"text":"ok"}]
        }));
        let input = format!("{outer_bad}\n{valid_status}\n{valid_ui}\n");
        let mut framer = LineFramer::new();
        let frames = framer.push(Stream::Stdout, input.as_bytes());
        assert_eq!(frames.len(), 3);

        let diag = expect_invalid_code(parser.parse_line(&frames[0]), WarningCode::SchemaViolation);
        assert_eq!(diag.event_type.as_deref(), Some("ui.blocks"));
        assert_eq!(
            parser.parse_line(&frames[0]).outcome,
            LineOutcome::InvalidEvent(diag.clone())
        );
        assert!(parser.parse_line(&frames[0]).warnings[0]
            .raw
            .contains("would-be-valid"));

        let status = expect_event(parser.parse_line(&frames[1]));
        assert!(matches!(status.kind, EventKind::Status(_)));

        let recovered = expect_event(parser.parse_line(&frames[2]));
        match recovered.kind {
            EventKind::UiBlocks(e) => {
                assert_eq!(e.blocks.len(), 1);
                let block = e.blocks[0].as_valid().expect("recovered block is valid");
                assert_eq!(block["kind"], "heading");
                assert_eq!(block["level"], 2);
                assert_eq!(block["text"], "ok");
            }
            other => panic!("unexpected kind {other:?}"),
        }
    }

    #[test]
    fn ui_blocks_enforces_top_level_block_limits_and_schema() {
        let parser = parser_at("1.2", ScriptKind::Task);
        // Outer envelope failures still reject the whole event.
        expect_invalid(parse_value(&parser, &ui(json!([]))));
        let fifty_one: Vec<Value> = (0..51)
            .map(|i| json!({"kind":"text","text":format!("t{i}")}))
            .collect();
        expect_invalid(parse_value(&parser, &ui(Value::Array(fifty_one))));
        expect_invalid(parse_value(
            &parser,
            &json!({"type":"ui.blocks","blocks":[{"kind":"text","text":"x"}],"mode":"merge"}),
        ));
        expect_invalid(parse_value(
            &parser,
            &json!({"type":"ui.blocks","blocks":[{"kind":"text","text":"x"}],"sectionId":""}),
        ));
        expect_invalid(parse_value(
            &parser,
            &json!({"type":"ui.blocks","blocks":"not-an-array"}),
        ));
        expect_invalid(parse_value(&parser, &json!({"type":"ui.blocks"})));

        // Block-level schema failures are isolated to their slot instead.
        let (ui, warnings) = expect_partial_ui(parse_value(
            &parser,
            &ui_with(json!({"kind":"unknown","text":"x"})),
        ));
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].code, WarningCode::SchemaViolation);
        assert_eq!(warnings[0].position, Some(0));
        assert_eq!(ui.blocks.len(), 1);
        let placeholder = ui.blocks[0].as_placeholder().unwrap();
        assert_eq!(placeholder.index, 0);
        assert_eq!(placeholder.claimed_kind.as_deref(), Some("unknown"));
    }

    #[test]
    fn truncated_plain_log_warns_and_keeps_marker() {
        let parser = parser_at("1.2", ScriptKind::Task);
        let mut raw = vec![b'z'; MAX_LINE_BYTES + 16];
        raw.push(b'\n');
        let frame = frame_bytes(Stream::Stdout, &raw);
        let parse = parser.parse_line(&frame);
        let (log, warnings) = expect_log(parse, Stream::Stdout);
        assert!(log.truncated);
        assert!(log.text.ends_with(TRUNCATION_MARKER));
        assert!(warnings.iter().any(|w| w.code == WarningCode::LogTruncated));
    }
}
