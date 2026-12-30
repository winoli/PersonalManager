//! PMSP manifest loading, semantic validation and version/capability
//! negotiation (doc/03 §4, §5, §23, §29, §30; schemas/pmsp/v1/manifest).
//!
//! `manifestVersion` (declaration structure 1/2), `protocolVersion` (Core
//! target) and the package's own `version` are independent axes. The embedded
//! offline JSON Schema handles structural validation; semantic rules that JSON
//! Schema cannot express (version ordering, same-major minimums, capability
//! uniqueness/support, implicit capabilities, input defaults, action/theme
//! references, package path containment) are enforced here. Unknown top-level
//! fields are preserved in [`Manifest::raw`].

use crate::protocol::event_parser::{ProtocolVersion, ScriptKind};
use crate::protocol::path_resolver::{
    classify_executable, resolve_executable, resolve_package_path, resolve_working_directory,
    validate_local_drive_absolute_path, validate_relative_path_syntax, WindowsPathEnv,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;
pub const MAX_MANIFEST_ARGS: usize = 128;
pub const MAX_ARG_CHARS: usize = 8192;
pub const MAX_ARG_UTF8_BYTES: usize = 8192;
pub const MAX_WINDOWS_COMMAND_LINE_UTF16: usize = 32_767;
pub const MAX_INPUTS: usize = 32;
pub const MAX_CAPABILITIES: usize = 64;
pub const MAX_CAPABILITY_CHARS: usize = 96;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestErrorCode {
    InvalidManifest,
    IncompatibleProtocol,
    MissingCapability,
    PackagePathInvalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestError {
    pub code: ManifestErrorCode,
    pub message: String,
    pub missing: Vec<String>,
}

impl ManifestError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: ManifestErrorCode::InvalidManifest,
            message: message.into(),
            missing: Vec::new(),
        }
    }

    pub fn incompatible(message: impl Into<String>) -> Self {
        Self {
            code: ManifestErrorCode::IncompatibleProtocol,
            message: message.into(),
            missing: Vec::new(),
        }
    }

    pub fn missing_capability(missing: Vec<String>, message: impl Into<String>) -> Self {
        Self {
            code: ManifestErrorCode::MissingCapability,
            message: message.into(),
            missing,
        }
    }

    pub fn package_path(message: impl Into<String>) -> Self {
        Self {
            code: ManifestErrorCode::PackagePathInvalid,
            message: message.into(),
            missing: Vec::new(),
        }
    }
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for ManifestError {}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CapabilityId {
    pub name: String,
    pub version: ProtocolVersion,
}

impl CapabilityId {
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.len() > MAX_CAPABILITY_CHARS || !raw.is_ascii() {
            return None;
        }
        let (name, version) = raw.split_once('@')?;
        let mut parts = name.split('.');
        let first = parts.next()?;
        if !valid_capability_segment(first) {
            return None;
        }
        for segment in parts {
            if !valid_capability_segment(segment) {
                return None;
            }
        }
        let version = ProtocolVersion::parse(version)?;
        Some(Self {
            name: name.to_string(),
            version,
        })
    }

    pub fn new(name: &str, major: u32, minor: u32) -> Self {
        Self {
            name: name.to_string(),
            version: ProtocolVersion::new(major, minor),
        }
    }
}

fn valid_capability_segment(segment: &str) -> bool {
    let mut bytes = segment.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

impl std::fmt::Display for CapabilityId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}@{}.{}",
            self.name, self.version.major, self.version.minor
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSupport {
    pub core: ProtocolVersion,
    pub capabilities: Vec<CapabilityId>,
}

impl HostSupport {
    pub fn new(core: ProtocolVersion) -> Self {
        Self {
            core,
            capabilities: Vec::new(),
        }
    }

    pub fn with_capability(mut self, name: &str, major: u32, minor: u32) -> Self {
        self.capabilities
            .push(CapabilityId::new(name, major, minor));
        self
    }

    pub fn without_capability(mut self, name: &str) -> Self {
        self.capabilities.retain(|cap| cap.name != name);
        self
    }

    pub fn v1_3_default() -> Self {
        Self::new(ProtocolVersion::new(1, 3))
            .with_capability("core.inputs", 1, 1)
            .with_capability("extension.slots", 1, 0)
            .with_capability("ui.blocks", 1, 0)
            .with_capability("bridge.base", 1, 0)
            .with_capability("bridge.execution", 1, 1)
            .with_capability("bridge.watch", 1, 1)
            .with_capability("bridge.preview", 1, 1)
            .with_capability("theme.colors", 1, 0)
            .with_capability("extension.services", 1, 1)
            .with_capability("extension.kv", 1, 1)
            .with_capability("ai.gateway", 1, 0)
    }

    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    fn max_capability(&self, name: &str) -> Option<ProtocolVersion> {
        self.capabilities
            .iter()
            .filter(|cap| cap.name == name)
            .map(|cap| cap.version)
            .max()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Negotiated {
    pub core: ProtocolVersion,
    pub capabilities: Vec<CapabilityId>,
    pub missing_optional: Vec<String>,
}

impl Negotiated {
    pub fn core_string(&self) -> String {
        format!("{}.{}", self.core.major, self.core.minor)
    }

    pub fn capability_strings(&self) -> Vec<String> {
        self.capabilities
            .iter()
            .map(ToString::to_string)
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedManifest {
    pub manifest: Manifest,
    pub negotiated: Negotiated,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntrySpec {
    pub executable: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_working_directory")]
    pub working_directory: String,
}

fn default_working_directory() -> String {
    ".".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionSpec {
    pub id: String,
    pub label: String,
    pub executable: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_working_directory")]
    pub working_directory: String,
    #[serde(default = "default_action_timeout")]
    pub timeout_seconds: u32,
    #[serde(default)]
    pub detach_on_unmount: bool,
}

fn default_action_timeout() -> u32 {
    300
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputType {
    String,
    Text,
    Number,
    Boolean,
    Select,
    File,
    Directory,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct InputOption {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputSpec {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub input_type: InputType,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub secret: bool,
    #[serde(default)]
    pub default: Option<Value>,
    #[serde(default)]
    pub min_length: Option<u64>,
    #[serde(default)]
    pub max_length: Option<u64>,
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub integer: bool,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub step: Option<f64>,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub options: Vec<InputOption>,
    #[serde(default)]
    pub must_exist: Option<bool>,
    #[serde(default)]
    pub extensions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContributionSlot {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub order: Option<i32>,
    #[serde(default)]
    pub size: Option<String>,
    #[serde(default)]
    pub renderer: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub action_id: Option<String>,
    #[serde(default)]
    pub refresh_seconds: Option<u32>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub view_id: Option<String>,
    #[serde(default)]
    pub target: Option<ContributionTarget>,
}

impl ContributionSlot {
    pub fn is_declarative(&self) -> bool {
        self.renderer.as_deref() == Some("declarative")
    }

    pub fn is_iframe(&self) -> bool {
        self.renderer.as_deref() == Some("iframe")
    }

    pub fn is_package_iframe(&self) -> bool {
        self.is_iframe() && self.source.as_deref() != Some("service_ready_url")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContributionTarget {
    #[serde(default)]
    pub manifest_ids: Option<Vec<String>>,
    #[serde(default)]
    pub kinds: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeSpec {
    pub id: String,
    pub name: String,
    pub appearance: String,
    pub extends: String,
    pub file: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Contributions {
    pub ui_root: Option<String>,
    pub sidebar_pages: Vec<ContributionSlot>,
    pub dashboard_widgets: Vec<ContributionSlot>,
    pub detail_tabs: Vec<ContributionSlot>,
    pub detail_actions: Vec<ContributionSlot>,
    pub themes: Vec<ThemeSpec>,
}

impl Contributions {
    pub fn has_any_slot(&self) -> bool {
        !self.sidebar_pages.is_empty()
            || !self.dashboard_widgets.is_empty()
            || !self.detail_tabs.is_empty()
            || !self.detail_actions.is_empty()
            || !self.themes.is_empty()
    }

    pub fn all_slots(&self) -> impl Iterator<Item = &ContributionSlot> {
        self.sidebar_pages
            .iter()
            .chain(self.dashboard_widgets.iter())
            .chain(self.detail_tabs.iter())
            .chain(self.detail_actions.iter())
    }

    pub fn has_declarative(&self) -> bool {
        self.all_slots().any(ContributionSlot::is_declarative)
    }

    pub fn has_package_iframe(&self) -> bool {
        self.all_slots().any(ContributionSlot::is_package_iframe)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceDependency {
    pub manifest_id: String,
    #[serde(default)]
    pub min_version: Option<String>,
    #[serde(default)]
    pub max_version_exclusive: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StorageMigration {
    pub from: u32,
    pub rename: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    pub structure_version: u8,
    pub protocol_version: ProtocolVersion,
    pub protocol_version_raw: String,
    pub min_protocol_version: ProtocolVersion,
    pub required_capabilities: Vec<CapabilityId>,
    pub optional_capabilities: Vec<CapabilityId>,
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: ScriptKind,
    pub description: Option<String>,
    pub entry: Option<EntrySpec>,
    pub config_files: Vec<String>,
    pub icon: Option<String>,
    pub inputs: Option<Vec<InputSpec>>,
    pub actions: Vec<ActionSpec>,
    pub permissions: Vec<String>,
    pub contributions: Option<Contributions>,
    pub service_dependencies: Vec<ServiceDependency>,
    pub storage_version: Option<u16>,
    pub storage_migrations: Vec<StorageMigration>,
    pub raw: Value,
}

impl Manifest {
    pub fn negotiate(&self, host: &HostSupport) -> Result<Negotiated, ManifestError> {
        if self.protocol_version.major != host.core.major {
            return Err(ManifestError::incompatible(format!(
                "manifest Core target {}.{} has a different major version than host Core {}.{}",
                self.protocol_version.major,
                self.protocol_version.minor,
                host.core.major,
                host.core.minor
            )));
        }
        let negotiated_core = if self.protocol_version.minor <= host.core.minor {
            self.protocol_version
        } else {
            host.core
        };
        let implicit_floor = implicit_core_floor(self);
        let floor = max_version(self.min_protocol_version, implicit_floor);
        if !negotiated_core.at_least(floor) {
            return Err(ManifestError::incompatible(format!(
                "no supported Core in range: manifest target {}.{}, minimum {}.{}, host {}.{}",
                self.protocol_version.major,
                self.protocol_version.minor,
                floor.major,
                floor.minor,
                host.core.major,
                host.core.minor
            )));
        }

        // Required capability set: implicit requirements + explicit required.
        let mut required: BTreeMap<String, ProtocolVersion> = BTreeMap::new();
        for cap in implicit_capabilities(self) {
            raise_requirement(&mut required, &cap.name, cap.version);
        }
        for cap in &self.required_capabilities {
            raise_requirement(&mut required, &cap.name, cap.version);
        }
        // watch/preview automatically require execution (required wins).
        for cap in self
            .required_capabilities
            .iter()
            .chain(self.optional_capabilities.iter())
        {
            if matches!(cap.name.as_str(), "bridge.watch" | "bridge.preview") {
                raise_requirement(&mut required, "bridge.execution", cap.version);
            }
        }

        let mut missing: Vec<String> = Vec::new();
        let mut matched: BTreeMap<String, ProtocolVersion> = BTreeMap::new();
        for (name, version) in &required {
            if !capability_precondition(self, name, negotiated_core) {
                missing.push(CapabilityId::new(name, version.major, version.minor).to_string());
                continue;
            }
            match host_matching_capability(host, name, *version) {
                Some(actual) => {
                    matched.insert(name.clone(), actual);
                }
                None => {
                    missing.push(CapabilityId::new(name, version.major, version.minor).to_string());
                }
            }
        }
        if !missing.is_empty() {
            return Err(ManifestError::missing_capability(
                missing.clone(),
                format!("required capabilities are missing: {}", missing.join(", ")),
            ));
        }

        let required_names: HashSet<&str> = required.keys().map(String::as_str).collect();
        let raw_optional_strings: Vec<Option<String>> = self
            .raw
            .get("optionalCapabilities")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let mut missing_optional: Vec<String> = Vec::new();
        for (index, cap) in self.optional_capabilities.iter().enumerate() {
            let raw_string = raw_optional_strings
                .get(index)
                .cloned()
                .flatten()
                .unwrap_or_else(|| cap.to_string());
            if required_names.contains(cap.name.as_str()) {
                continue;
            }
            if !capability_precondition(self, &cap.name, negotiated_core) {
                missing_optional.push(raw_string);
                continue;
            }
            match host_matching_capability(host, &cap.name, cap.version) {
                Some(actual) => {
                    matched.entry(cap.name.clone()).or_insert(actual);
                }
                None => missing_optional.push(raw_string),
            }
        }

        Ok(Negotiated {
            core: negotiated_core,
            capabilities: matched
                .into_iter()
                .map(|(name, version)| CapabilityId {
                    name,
                    version,
                })
                .collect(),
            missing_optional,
        })
    }

    pub fn validate_package(&self, package_dir: &Path) -> Result<(), ManifestError> {
        let env = WindowsPathEnv::from_current_process();
        let path_err = |context: &str, error: crate::protocol::path_resolver::PathError| {
            ManifestError::package_path(format!("{context}: {error}"))
        };

        if let Some(entry) = &self.entry {
            resolve_working_directory(package_dir, &entry.working_directory)
                .map_err(|e| path_err("entry.workingDirectory", e))?;
            resolve_executable(package_dir, &entry.executable, &env)
                .map_err(|e| path_err("entry.executable", e))?;
        }
        for action in &self.actions {
            resolve_working_directory(package_dir, &action.working_directory)
                .map_err(|e| path_err(&format!("actions[{}].workingDirectory", action.id), e))?;
            resolve_executable(package_dir, &action.executable, &env)
                .map_err(|e| path_err(&format!("actions[{}].executable", action.id), e))?;
        }
        for config in &self.config_files {
            resolve_package_path(package_dir, config, false)
                .map_err(|e| path_err("configFiles", e))?;
        }
        if let Some(icon) = &self.icon {
            resolve_package_path(package_dir, icon, false).map_err(|e| path_err("icon", e))?;
        }
        if let Some(contributions) = &self.contributions {
            let ui_root_raw = contributions.ui_root.as_deref().unwrap_or("ui");
            if contributions.ui_root.is_some() {
                let resolved = resolve_package_path(package_dir, ui_root_raw, false)
                    .map_err(|e| path_err("contributions.uiRoot", e))?;
                if resolved.exists() && !resolved.is_dir() {
                    return Err(ManifestError::package_path(
                        "contributions.uiRoot must be a directory",
                    ));
                }
            }
            let mut ui_root_canonical: Option<PathBuf> = None;
            for slot in contributions.all_slots() {
                if slot.is_package_iframe() {
                    let entry = slot.entry.as_deref().ok_or_else(|| {
                        ManifestError::package_path(format!(
                            "contribution `{}` iframe is missing entry",
                            slot.id
                        ))
                    })?;
                    let root = match &ui_root_canonical {
                        Some(root) => root.clone(),
                        None => {
                            let root = resolve_package_path(package_dir, ui_root_raw, true)
                                .map_err(|e| path_err("contributions.uiRoot", e))?;
                            if !root.is_dir() {
                                return Err(ManifestError::package_path(
                                    "contributions.uiRoot must be a directory",
                                ));
                            }
                            ui_root_canonical = Some(root.clone());
                            root
                        }
                    };
                    let resolved = resolve_package_path(&root, entry, true)
                        .map_err(|e| path_err(&format!("contribution `{}` entry", slot.id), e))?;
                    if !resolved.is_file() {
                        return Err(ManifestError::package_path(format!(
                            "contribution `{}` iframe entry is not a file: {}",
                            slot.id,
                            resolved.display()
                        )));
                    }
                }
            }
            for theme in &contributions.themes {
                let resolved = resolve_package_path(package_dir, &theme.file, true)
                    .map_err(|e| path_err(&format!("theme `{}` file", theme.id), e))?;
                if !resolved.is_file() {
                    return Err(ManifestError::package_path(format!(
                        "theme `{}` file is not a file: {}",
                        theme.id,
                        resolved.display()
                    )));
                }
                let metadata = std::fs::metadata(&resolved)
                    .map_err(|e| ManifestError::package_path(format!("theme metadata: {e}")))?;
                if metadata.len() > 128 * 1024 {
                    return Err(ManifestError::package_path(format!(
                        "theme `{}` file exceeds 128 KiB",
                        theme.id
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn has_permission(&self, permission: &str) -> bool {
        self.permissions.iter().any(|p| p == permission)
    }
}

fn max_version(a: ProtocolVersion, b: ProtocolVersion) -> ProtocolVersion {
    if a.at_least(b) {
        a
    } else {
        b
    }
}

fn raise_requirement(
    required: &mut BTreeMap<String, ProtocolVersion>,
    name: &str,
    version: ProtocolVersion,
) {
    required
        .entry(name.to_string())
        .and_modify(|existing| {
            if !existing.at_least(version) {
                *existing = version;
            }
        })
        .or_insert(version);
}

fn implicit_core_floor(manifest: &Manifest) -> ProtocolVersion {
    let mut floor = ProtocolVersion::new(1, 0);
    if manifest.inputs.is_some() {
        floor = max_version(floor, ProtocolVersion::new(1, 1));
    }
    if manifest.kind == ScriptKind::Plugin
        || manifest.contributions.is_some()
        || !manifest.actions.is_empty()
        || !manifest.permissions.is_empty()
    {
        floor = max_version(floor, ProtocolVersion::new(1, 2));
    }
    floor
}

fn implicit_capabilities(manifest: &Manifest) -> Vec<CapabilityId> {
    let mut caps = Vec::new();
    if manifest.kind == ScriptKind::Task && manifest.inputs.is_some() {
        caps.push(CapabilityId::new("core.inputs", 1, 1));
    }
    let has_slot_or_action = !manifest.actions.is_empty()
        || manifest
            .contributions
            .as_ref()
            .is_some_and(Contributions::has_any_slot);
    if has_slot_or_action {
        caps.push(CapabilityId::new("extension.slots", 1, 0));
    }
    if let Some(contributions) = &manifest.contributions {
        if contributions.has_declarative() {
            caps.push(CapabilityId::new("ui.blocks", 1, 0));
        }
        if contributions.has_package_iframe() {
            caps.push(CapabilityId::new("bridge.base", 1, 0));
        }
        if !contributions.themes.is_empty() {
            caps.push(CapabilityId::new("theme.colors", 1, 0));
        }
    }
    if !manifest.service_dependencies.is_empty() {
        caps.push(CapabilityId::new("extension.services", 1, 1));
    }
    if manifest.storage_version.is_some() || !manifest.storage_migrations.is_empty() {
        caps.push(CapabilityId::new("extension.kv", 1, 1));
    }
    caps
}

fn capability_precondition(
    manifest: &Manifest,
    name: &str,
    negotiated_core: ProtocolVersion,
) -> bool {
    match name {
        "core.inputs" => {
            manifest.kind == ScriptKind::Task
                && manifest
                    .inputs
                    .as_ref()
                    .is_some_and(|inputs| !inputs.is_empty())
        }
        "ui.blocks" => negotiated_core.at_least(ProtocolVersion::new(1, 2)),
        "bridge.base" | "bridge.execution" | "bridge.watch" | "bridge.preview" => manifest
            .contributions
            .as_ref()
            .is_some_and(Contributions::has_package_iframe),
        _ => true,
    }
}

fn host_matching_capability(
    host: &HostSupport,
    name: &str,
    required: ProtocolVersion,
) -> Option<ProtocolVersion> {
    let mut best: Option<ProtocolVersion> = None;
    for capability in &host.capabilities {
        if capability.name != name
            || capability.version.major != required.major
            || capability.version.minor < required.minor
        {
            continue;
        }
        if best.is_none_or(|current| capability.version.minor > current.minor) {
            best = Some(capability.version);
        }
    }
    best
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawManifest {
    manifest_version: u8,
    protocol_version: String,
    #[serde(default)]
    min_protocol_version: Option<String>,
    #[serde(default)]
    required_capabilities: Vec<String>,
    #[serde(default)]
    optional_capabilities: Vec<String>,
    #[serde(default)]
    service_dependencies: Vec<ServiceDependency>,
    #[serde(default)]
    storage_version: Option<u16>,
    #[serde(default)]
    storage_migrations: Vec<StorageMigration>,
    id: String,
    name: String,
    version: String,
    kind: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    entry: Option<EntrySpec>,
    #[serde(default)]
    config_files: Vec<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    inputs: Option<Vec<InputSpec>>,
    #[serde(default)]
    actions: Vec<ActionSpec>,
    #[serde(default)]
    permissions: Vec<String>,
    #[serde(default)]
    contributions: Option<Contributions>,
}

fn manifest_schema() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let raw = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../schemas/pmsp/v1/manifest.schema.json"
        ));
        let document: Value =
            serde_json::from_str(raw).expect("embedded PMSP manifest schema must be valid JSON");
        jsonschema::draft202012::options()
            .should_validate_formats(true)
            .build(&document)
            .expect("embedded PMSP manifest schema must compile")
    })
}

pub fn parse_manifest_bytes(bytes: &[u8]) -> Result<Manifest, ManifestError> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(ManifestError::invalid(format!(
            "manifest.json exceeds the 256 KiB limit ({} bytes)",
            bytes.len()
        )));
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let text = std::str::from_utf8(bytes)
        .map_err(|e| ManifestError::invalid(format!("manifest.json is not valid UTF-8: {e}")))?;
    let value: Value = serde_json::from_str(text)
        .map_err(|e| ManifestError::invalid(format!("manifest.json is not valid JSON: {e}")))?;
    if !value.is_object() {
        return Err(ManifestError::invalid("manifest.json must be a JSON object"));
    }
    if let Some(error) = manifest_schema().iter_errors(&value).next() {
        return Err(ManifestError::invalid(format!(
            "manifest failed schema validation: {error}"
        )));
    }
    let raw: RawManifest = serde_json::from_value(value.clone())
        .map_err(|e| ManifestError::invalid(format!("manifest decode failed: {e}")))?;
    validate_raw_manifest(raw, value)
}

fn validate_raw_manifest(raw: RawManifest, value: Value) -> Result<Manifest, ManifestError> {
    let structure_version = raw.manifest_version;
    if structure_version != 1 && structure_version != 2 {
        return Err(ManifestError::invalid(format!(
            "unsupported manifestVersion {structure_version}"
        )));
    }
    let protocol_version = ProtocolVersion::parse(&raw.protocol_version).ok_or_else(|| {
        ManifestError::invalid(format!(
            "invalid protocolVersion `{}`",
            raw.protocol_version
        ))
    })?;
    let kind = match raw.kind.as_str() {
        "task" => ScriptKind::Task,
        "service" => ScriptKind::Service,
        "plugin" => ScriptKind::Plugin,
        other => {
            return Err(ManifestError::invalid(format!(
                "unsupported kind `{other}`"
            )))
        }
    };

    if structure_version == 1
        && (raw.min_protocol_version.is_some()
            || !raw.required_capabilities.is_empty()
            || !raw.optional_capabilities.is_empty()
            || !raw.service_dependencies.is_empty()
            || raw.storage_version.is_some()
            || !raw.storage_migrations.is_empty())
    {
        return Err(ManifestError::invalid(
            "manifestVersion 1 must not declare structure-2-only fields",
        ));
    }
    let min_protocol_version = match &raw.min_protocol_version {
        Some(raw_min) => {
            if structure_version != 2 {
                return Err(ManifestError::invalid(
                    "minProtocolVersion requires manifestVersion 2",
                ));
            }
            let min = ProtocolVersion::parse(raw_min).ok_or_else(|| {
                ManifestError::invalid(format!("invalid minProtocolVersion `{raw_min}`"))
            })?;
            if min.major != protocol_version.major || !protocol_version.at_least(min) {
                return Err(ManifestError::invalid(
                    "minProtocolVersion must share the target major and be <= protocolVersion",
                ));
            }
            min
        }
        None => ProtocolVersion::new(1, 0),
    };

    // Capability arrays: format, combined count, uniqueness across both tables.
    let mut required_capabilities = Vec::new();
    let mut optional_capabilities = Vec::new();
    let mut capability_names: HashSet<String> = HashSet::new();
    if raw.required_capabilities.len() + raw.optional_capabilities.len() > MAX_CAPABILITIES {
        return Err(ManifestError::invalid(
            "combined requiredCapabilities and optionalCapabilities exceed 64 items",
        ));
    }
    for raw_cap in &raw.required_capabilities {
        let cap = CapabilityId::parse(raw_cap).ok_or_else(|| {
            ManifestError::invalid(format!("invalid capability declaration `{raw_cap}`"))
        })?;
        if !capability_names.insert(cap.name.clone()) {
            return Err(ManifestError::invalid(format!(
                "duplicate capability name `{}`",
                cap.name
            )));
        }
        required_capabilities.push(cap);
    }
    for raw_cap in &raw.optional_capabilities {
        let cap = CapabilityId::parse(raw_cap).ok_or_else(|| {
            ManifestError::invalid(format!("invalid capability declaration `{raw_cap}`"))
        })?;
        if !capability_names.insert(cap.name.clone()) {
            return Err(ManifestError::invalid(format!(
                "duplicate capability name `{}`",
                cap.name
            )));
        }
        optional_capabilities.push(cap);
    }

    // Kind-specific declaration semantics (schema already checks most shapes;
    // these defensive checks keep pure parsing safe on its own).
    match kind {
        ScriptKind::Plugin => {
            if raw.entry.is_some() {
                return Err(ManifestError::invalid(
                    "plugin manifests must not declare entry",
                ));
            }
            if raw.inputs.is_some() {
                return Err(ManifestError::invalid(
                    "plugin manifests must not declare inputs",
                ));
            }
            if raw.contributions.is_none() {
                return Err(ManifestError::invalid(
                    "plugin manifests must declare contributions",
                ));
            }
            if !protocol_version.at_least(ProtocolVersion::new(1, 2)) {
                return Err(ManifestError::invalid(
                    "plugin manifests require protocolVersion >= 1.2",
                ));
            }
        }
        ScriptKind::Task | ScriptKind::Service => {
            if raw.entry.is_none() {
                return Err(ManifestError::invalid(
                    "task/service manifests must declare entry",
                ));
            }
            if !raw.actions.is_empty() {
                return Err(ManifestError::invalid(
                    "actions are only allowed for kind: plugin",
                ));
            }
            if !raw.service_dependencies.is_empty() {
                return Err(ManifestError::invalid(
                    "serviceDependencies are only allowed for kind: plugin",
                ));
            }
            if kind == ScriptKind::Service && raw.inputs.is_some() {
                return Err(ManifestError::invalid(
                    "inputs are only allowed for kind: task",
                ));
            }
        }
    }

    if raw.inputs.is_some() && !protocol_version.at_least(ProtocolVersion::new(1, 1)) {
        return Err(ManifestError::invalid(
            "inputs require protocolVersion >= 1.1",
        ));
    }
    if (raw.contributions.is_some() || !raw.permissions.is_empty())
        && !protocol_version.at_least(ProtocolVersion::new(1, 2))
    {
        return Err(ManifestError::invalid(
            "permissions and contributions require protocolVersion >= 1.2",
        ));
    }
    if let Some(inputs) = &raw.inputs {
        validate_inputs(inputs)?;
    }
    if let Some(entry) = &raw.entry {
        validate_command_fields(&entry.executable, &entry.args, &entry.working_directory)?;
    }

    let mut action_ids: HashSet<&str> = HashSet::new();
    for action in &raw.actions {
        if !action_ids.insert(action.id.as_str()) {
            return Err(ManifestError::invalid(format!(
                "duplicate action id `{}`",
                action.id
            )));
        }
        validate_command_fields(&action.executable, &action.args, &action.working_directory)?;
        if action.timeout_seconds == 0 || action.timeout_seconds > 3600 {
            return Err(ManifestError::invalid(format!(
                "action `{}` timeoutSeconds must be 1..=3600",
                action.id
            )));
        }
    }

    for config in &raw.config_files {
        validate_relative_path_syntax(config)
            .map_err(|e| ManifestError::invalid(format!("configFiles: {e}")))?;
    }
    if let Some(icon) = &raw.icon {
        validate_relative_path_syntax(icon)
            .map_err(|e| ManifestError::invalid(format!("icon: {e}")))?;
        let extension = Path::new(icon)
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase);
        if !matches!(
            extension.as_deref(),
            Some("png") | Some("jpg") | Some("jpeg") | Some("webp")
        ) {
            return Err(ManifestError::invalid(
                "icon must use a supported image extension (.png/.jpg/.jpeg/.webp)",
            ));
        }
    }

    if let Some(contributions) = &raw.contributions {
        validate_contributions(
            kind,
            contributions,
            &action_ids,
            &raw.permissions,
        )?;
    }

    if !raw.service_dependencies.is_empty() {
        if structure_version != 2 || kind != ScriptKind::Plugin {
            return Err(ManifestError::invalid(
                "serviceDependencies require manifestVersion 2 and kind: plugin",
            ));
        }
        validate_service_dependencies(&raw.service_dependencies)?;
    }

    validate_storage(
        structure_version,
        raw.storage_version,
        &raw.storage_migrations,
        &raw.permissions,
    )?;

    Ok(Manifest {
        structure_version,
        protocol_version,
        protocol_version_raw: raw.protocol_version,
        min_protocol_version,
        required_capabilities,
        optional_capabilities,
        id: raw.id,
        name: raw.name,
        version: raw.version,
        kind,
        description: raw.description,
        entry: raw.entry,
        config_files: raw.config_files,
        icon: raw.icon,
        inputs: raw.inputs,
        actions: raw.actions,
        permissions: raw.permissions,
        contributions: raw.contributions,
        service_dependencies: raw.service_dependencies,
        storage_version: raw.storage_version,
        storage_migrations: raw.storage_migrations,
        raw: value,
    })
}

pub fn load_manifest_file(path: &Path) -> Result<Manifest, ManifestError> {
    let bytes = std::fs::read(path)
        .map_err(|e| ManifestError::invalid(format!("cannot read {}: {e}", path.display())))?;
    parse_manifest_bytes(&bytes)
}

fn validate_inputs(inputs: &[InputSpec]) -> Result<(), ManifestError> {
    if inputs.is_empty() || inputs.len() > MAX_INPUTS {
        return Err(ManifestError::invalid("inputs must contain 1..=32 items"));
    }
    let mut keys: HashSet<&str> = HashSet::new();
    for input in inputs {
        if !keys.insert(input.key.as_str()) {
            return Err(ManifestError::invalid(format!(
                "duplicate input key `{}`",
                input.key
            )));
        }
        match input.input_type {
            InputType::String | InputType::Text => {
                let default_max = if input.input_type == InputType::String {
                    4096
                } else {
                    32_768
                };
                let min_len = input.min_length.unwrap_or(0);
                let max_len = input.max_length.unwrap_or(default_max);
                if min_len > max_len {
                    return Err(ManifestError::invalid(format!(
                        "input `{}` minLength must be <= maxLength",
                        input.key
                    )));
                }
                let regex = match &input.pattern {
                    Some(pattern) => Some(regex::Regex::new(pattern).map_err(|e| {
                        ManifestError::invalid(format!(
                            "input `{}` pattern is not a supported linear Rust regex: {e}",
                            input.key
                        ))
                    })?),
                    None => None,
                };
                if input.secret && input.default.is_some() {
                    return Err(ManifestError::invalid(format!(
                        "input `{}` secret fields must not declare a default",
                        input.key
                    )));
                }
                if let Some(default) = &input.default {
                    let Value::String(text) = default else {
                        return Err(ManifestError::invalid(format!(
                            "input `{}` default must be a string",
                            input.key
                        )));
                    };
                    let length = text.chars().count() as u64;
                    if length < min_len || length > max_len {
                        return Err(ManifestError::invalid(format!(
                            "input `{}` default length is outside {min_len}..={max_len}",
                            input.key
                        )));
                    }
                    if let Some(regex) = &regex {
                        if !regex.is_match(text) {
                            return Err(ManifestError::invalid(format!(
                                "input `{}` default does not match its pattern",
                                input.key
                            )));
                        }
                    }
                }
            }
            InputType::Number => {
                if input.secret {
                    return Err(ManifestError::invalid(format!(
                        "input `{}` secret is only allowed for string/text",
                        input.key
                    )));
                }
                if let (Some(min), Some(max)) = (input.min, input.max) {
                    if !min.is_finite() || !max.is_finite() || min > max {
                        return Err(ManifestError::invalid(format!(
                            "input `{}` min must be finite and <= max",
                            input.key
                        )));
                    }
                }
                if let Some(step) = input.step {
                    if !step.is_finite() || step <= 0.0 {
                        return Err(ManifestError::invalid(format!(
                            "input `{}` step must be > 0",
                            input.key
                        )));
                    }
                }
                if let Some(default) = &input.default {
                    let number = default.as_f64().ok_or_else(|| {
                        ManifestError::invalid(format!(
                            "input `{}` default must be a number",
                            input.key
                        ))
                    })?;
                    if !number.is_finite() {
                        return Err(ManifestError::invalid(format!(
                            "input `{}` default must be finite",
                            input.key
                        )));
                    }
                    if input.integer && number.fract() != 0.0 {
                        return Err(ManifestError::invalid(format!(
                            "input `{}` integer default must be an integer",
                            input.key
                        )));
                    }
                    if input.min.is_some_and(|min| number < min) {
                        return Err(ManifestError::invalid(format!(
                            "input `{}` default is below min",
                            input.key
                        )));
                    }
                    if input.max.is_some_and(|max| number > max) {
                        return Err(ManifestError::invalid(format!(
                            "input `{}` default is above max",
                            input.key
                        )));
                    }
                }
            }
            InputType::Boolean => {
                if input.secret {
                    return Err(ManifestError::invalid(format!(
                        "input `{}` secret is only allowed for string/text",
                        input.key
                    )));
                }
                if let Some(default) = &input.default {
                    if !default.is_boolean() {
                        return Err(ManifestError::invalid(format!(
                            "input `{}` default must be a boolean",
                            input.key
                        )));
                    }
                }
            }
            InputType::Select => {
                if input.secret {
                    return Err(ManifestError::invalid(format!(
                        "input `{}` secret is only allowed for string/text",
                        input.key
                    )));
                }
                if input.options.is_empty() || input.options.len() > 50 {
                    return Err(ManifestError::invalid(format!(
                        "input `{}` select must declare 1..=50 options",
                        input.key
                    )));
                }
                let mut values: HashSet<&str> = HashSet::new();
                for option in &input.options {
                    if !values.insert(option.value.as_str()) {
                        return Err(ManifestError::invalid(format!(
                            "input `{}` has duplicate option value `{}`",
                            input.key, option.value
                        )));
                    }
                }
                if let Some(default) = &input.default {
                    let Value::String(value) = default else {
                        return Err(ManifestError::invalid(format!(
                            "input `{}` default must be a string option value",
                            input.key
                        )));
                    };
                    if !values.contains(value.as_str()) {
                        return Err(ManifestError::invalid(format!(
                            "input `{}` default `{value}` is not one of the declared options",
                            input.key
                        )));
                    }
                }
            }
            InputType::File | InputType::Directory => {
                if input.secret {
                    return Err(ManifestError::invalid(format!(
                        "input `{}` secret is only allowed for string/text",
                        input.key
                    )));
                }
                if let Some(default) = &input.default {
                    let Value::String(path) = default else {
                        return Err(ManifestError::invalid(format!(
                            "input `{}` default must be a path string",
                            input.key
                        )));
                    };
                    validate_local_drive_absolute_path(path).map_err(|e| {
                        ManifestError::invalid(format!(
                            "input `{}` default path is invalid: {e}",
                            input.key
                        ))
                    })?;
                }
            }
        }
    }
    Ok(())
}

fn quote_windows_argument(argument: &str) -> String {
    if !argument.is_empty()
        && !argument
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '"' | '\n' | '\r'))
    {
        return argument.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for ch in argument.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                if backslashes > 0 {
                    out.push_str(&"\\".repeat(backslashes));
                    backslashes = 0;
                }
                out.push(ch);
            }
        }
    }
    if backslashes > 0 {
        out.push_str(&"\\".repeat(backslashes * 2));
    }
    out.push('"');
    out
}

fn windows_command_line_utf16_len(executable: &str, args: &[String]) -> usize {
    let mut total = quote_windows_argument(executable).encode_utf16().count();
    for argument in args {
        total += 1;
        total += quote_windows_argument(argument).encode_utf16().count();
    }
    total
}

fn validate_command_fields(
    executable: &str,
    args: &[String],
    working_directory: &str,
) -> Result<(), ManifestError> {
    classify_executable(executable)
        .map_err(|e| ManifestError::invalid(format!("invalid executable `{executable}`: {e}")))?;
    validate_relative_path_syntax(working_directory).map_err(|e| {
        ManifestError::invalid(format!("invalid workingDirectory `{working_directory}`: {e}"))
    })?;
    if args.len() > MAX_MANIFEST_ARGS {
        return Err(ManifestError::invalid("args exceed 128 items"));
    }
    for argument in args {
        if argument.chars().count() > MAX_ARG_CHARS {
            return Err(ManifestError::invalid(
                "an argument exceeds 8192 characters",
            ));
        }
        if argument.len() > MAX_ARG_UTF8_BYTES {
            return Err(ManifestError::invalid(
                "an argument exceeds 8192 UTF-8 bytes",
            ));
        }
    }
    if windows_command_line_utf16_len(executable, args) > MAX_WINDOWS_COMMAND_LINE_UTF16 {
        return Err(ManifestError::invalid(
            "resolved Windows command line exceeds 32767 UTF-16 code units",
        ));
    }
    Ok(())
}

fn validate_contributions(
    kind: ScriptKind,
    contributions: &Contributions,
    action_ids: &HashSet<&str>,
    permissions: &[String],
) -> Result<(), ManifestError> {
    if let Some(ui_root) = &contributions.ui_root {
        validate_relative_path_syntax(ui_root)
            .map_err(|e| ManifestError::invalid(format!("contributions.uiRoot: {e}")))?;
    }
    let unique_ids = |slots: &[ContributionSlot], label: &str| -> Result<HashSet<String>, ManifestError> {
        let mut seen = HashSet::new();
        for slot in slots {
            if !seen.insert(slot.id.clone()) {
                return Err(ManifestError::invalid(format!(
                    "duplicate id `{}` in contributions.{label}",
                    slot.id
                )));
            }
        }
        Ok(seen)
    };
    let sidebar_ids = unique_ids(&contributions.sidebar_pages, "sidebarPages")?;
    let dashboard_ids = unique_ids(&contributions.dashboard_widgets, "dashboardWidgets")?;
    let detail_tab_ids = unique_ids(&contributions.detail_tabs, "detailTabs")?;
    let _detail_action_ids = unique_ids(&contributions.detail_actions, "detailActions")?;
    let _ = dashboard_ids;

    let mut theme_ids: HashSet<&str> = HashSet::new();
    for theme in &contributions.themes {
        if !theme_ids.insert(theme.id.as_str()) {
            return Err(ManifestError::invalid(format!(
                "duplicate theme id `{}`",
                theme.id
            )));
        }
        validate_relative_path_syntax(&theme.file)
            .map_err(|e| ManifestError::invalid(format!("theme `{}` file: {e}", theme.id)))?;
    }

    if kind == ScriptKind::Plugin && !contributions.has_any_slot() {
        return Err(ManifestError::invalid(
            "plugin contributions must declare at least one non-empty slot",
        ));
    }
    if kind != ScriptKind::Plugin && !contributions.themes.is_empty() {
        return Err(ManifestError::invalid(
            "themes are only allowed for kind: plugin",
        ));
    }

    let has_actions_permission = permissions.iter().any(|p| p == "actions");
    for slot in contributions.all_slots() {
        if slot.is_declarative() {
            if kind != ScriptKind::Plugin {
                return Err(ManifestError::invalid(
                    "declarative views are only allowed for plugins",
                ));
            }
            let action_id = slot.action_id.as_deref().ok_or_else(|| {
                ManifestError::invalid(format!(
                    "declarative slot `{}` must reference an actionId",
                    slot.id
                ))
            })?;
            if !action_ids.contains(action_id) {
                return Err(ManifestError::invalid(format!(
                    "declarative slot `{}` references unknown action `{action_id}`",
                    slot.id
                )));
            }
            if !has_actions_permission {
                return Err(ManifestError::invalid(format!(
                    "declarative slot `{}` requires the `actions` permission",
                    slot.id
                )));
            }
        }
        if slot.is_iframe() {
            if slot.source.as_deref() == Some("service_ready_url") {
                if kind != ScriptKind::Service {
                    return Err(ManifestError::invalid(
                        "service_ready_url iframe is only allowed for kind: service",
                    ));
                }
                if slot.entry.is_some() {
                    return Err(ManifestError::invalid(
                        "service_ready_url iframe must not declare entry",
                    ));
                }
            } else {
                let entry = slot.entry.as_deref().ok_or_else(|| {
                    ManifestError::invalid(format!(
                        "iframe slot `{}` must declare entry",
                        slot.id
                    ))
                })?;
                validate_relative_path_syntax(entry).map_err(|e| {
                    ManifestError::invalid(format!("iframe slot `{}` entry: {e}", slot.id))
                })?;
            }
        }
    }

    for action in &contributions.detail_actions {
        match action.kind.as_deref() {
            Some("open_view") => {
                let view_id = action.view_id.as_deref().ok_or_else(|| {
                    ManifestError::invalid(format!(
                        "detailAction `{}` open_view must reference viewId",
                        action.id
                    ))
                })?;
                if !sidebar_ids.contains(view_id) && !detail_tab_ids.contains(view_id) {
                    return Err(ManifestError::invalid(format!(
                        "detailAction `{}` references unknown view `{view_id}`",
                        action.id
                    )));
                }
            }
            Some("invoke_action") => {
                if kind != ScriptKind::Plugin {
                    return Err(ManifestError::invalid(
                        "detailAction invoke_action is only allowed for plugins",
                    ));
                }
                let action_id = action.action_id.as_deref().ok_or_else(|| {
                    ManifestError::invalid(format!(
                        "detailAction `{}` invoke_action must reference actionId",
                        action.id
                    ))
                })?;
                if !action_ids.contains(action_id) {
                    return Err(ManifestError::invalid(format!(
                        "detailAction `{}` references unknown action `{action_id}`",
                        action.id
                    )));
                }
                if !has_actions_permission {
                    return Err(ManifestError::invalid(format!(
                        "detailAction `{}` requires the `actions` permission",
                        action.id
                    )));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_strict_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let mut parts = raw.split('.');
    let mut out = [0u64; 3];
    for slot in &mut out {
        let part = parts.next()?;
        if part.is_empty()
            || !part.bytes().all(|b| b.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some((out[0], out[1], out[2]))
}

fn validate_service_dependencies(dependencies: &[ServiceDependency]) -> Result<(), ManifestError> {
    if dependencies.is_empty() || dependencies.len() > 8 {
        return Err(ManifestError::invalid(
            "serviceDependencies must contain 1..=8 items",
        ));
    }
    let mut ids: HashSet<&str> = HashSet::new();
    for dependency in dependencies {
        if !ids.insert(dependency.manifest_id.as_str()) {
            return Err(ManifestError::invalid(format!(
                "duplicate serviceDependencies manifestId `{}`",
                dependency.manifest_id
            )));
        }
        let min = dependency
            .min_version
            .as_deref()
            .map(|raw| {
                parse_strict_semver(raw).ok_or_else(|| {
                    ManifestError::invalid(format!("invalid minVersion `{raw}`"))
                })
            })
            .transpose()?;
        let max = dependency
            .max_version_exclusive
            .as_deref()
            .map(|raw| {
                parse_strict_semver(raw).ok_or_else(|| {
                    ManifestError::invalid(format!("invalid maxVersionExclusive `{raw}`"))
                })
            })
            .transpose()?;
        if let (Some(min), Some(max)) = (min, max) {
            if min >= max {
                return Err(ManifestError::invalid(format!(
                    "serviceDependencies `{}` minVersion must be < maxVersionExclusive",
                    dependency.manifest_id
                )));
            }
        }
    }
    Ok(())
}

fn validate_storage(
    structure_version: u8,
    storage_version: Option<u16>,
    migrations: &[StorageMigration],
    permissions: &[String],
) -> Result<(), ManifestError> {
    if storage_version.is_none() && migrations.is_empty() {
        return Ok(());
    }
    if structure_version != 2 {
        return Err(ManifestError::invalid(
            "storageVersion/storageMigrations require manifestVersion 2",
        ));
    }
    if !permissions.iter().any(|p| p == "storage") {
        return Err(ManifestError::invalid(
            "storageVersion/storageMigrations require the `storage` permission",
        ));
    }
    let target_version = storage_version.ok_or_else(|| {
        ManifestError::invalid("storageMigrations require an explicit storageVersion")
    })?;
    if migrations.len() > 32 {
        return Err(ManifestError::invalid(
            "storageMigrations exceed 32 steps",
        ));
    }
    let mut from_values: HashSet<u32> = HashSet::new();
    for migration in migrations {
        if migration.from == 0 || migration.from >= target_version as u32 {
            return Err(ManifestError::invalid(format!(
                "storageMigrations from {} must be positive and < storageVersion {target_version}",
                migration.from
            )));
        }
        if !from_values.insert(migration.from) {
            return Err(ManifestError::invalid(format!(
                "duplicate storageMigrations from {}",
                migration.from
            )));
        }
        if migration.rename.is_empty() || migration.rename.len() > 64 {
            return Err(ManifestError::invalid(
                "storageMigrations rename must contain 1..=64 entries",
            ));
        }
        let sources: HashSet<&str> = migration.rename.keys().map(String::as_str).collect();
        let mut targets: HashSet<&str> = HashSet::new();
        for (source, target) in &migration.rename {
            if source.is_empty()
                || source.chars().count() > 128
                || target.is_empty()
                || target.chars().count() > 128
            {
                return Err(ManifestError::invalid(format!(
                    "storageMigrations keys/targets must be 1..=128 characters (source `{source}`)"
                )));
            }
            if !targets.insert(target.as_str()) {
                return Err(ManifestError::invalid(format!(
                    "storageMigrations rename targets must be distinct (`{target}` repeated)"
                )));
            }
            if sources.contains(target.as_str()) {
                return Err(ManifestError::invalid(format!(
                    "storageMigrations rename target `{target}` collides with a source key"
                )));
            }
        }
    }
    Ok(())
}

pub fn load_manifest_from_dir(package_dir: &Path) -> Result<Manifest, ManifestError> {
    let manifest = load_manifest_file(&package_dir.join("manifest.json"))?;
    manifest.validate_package(package_dir)?;
    Ok(manifest)
}

pub fn prepare_manifest(
    package_dir: &Path,
    host: &HostSupport,
) -> Result<PreparedManifest, ManifestError> {
    let manifest = load_manifest_from_dir(package_dir)?;
    let negotiated = manifest.negotiate(host)?;
    Ok(PreparedManifest {
        manifest,
        negotiated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    struct TempPackage {
        root: PathBuf,
    }

    impl TempPackage {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "pm-protocol-manifest-test-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&root).unwrap();
            Self { root }
        }
        fn write(&self, rel: &str, content: &str) {
            let path = self.root.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, content).unwrap();
        }
        fn mkdir(&self, rel: &str) {
            std::fs::create_dir_all(self.root.join(rel)).unwrap();
        }
    }

    impl Drop for TempPackage {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn parse(v: Value) -> Result<Manifest, ManifestError> {
        parse_manifest_bytes(v.to_string().as_bytes())
    }

    fn parse_ok(v: Value) -> Manifest {
        parse(v.clone()).unwrap_or_else(|e| panic!("expected valid manifest {v}: {e}"))
    }

    fn err(v: Value) -> ManifestError {
        parse(v.clone()).expect_err(&format!("expected invalid manifest: {v}"))
    }

    fn task() -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.0",
            "id": "home.example.backup",
            "name": "Backup",
            "version": "1.0.0",
            "kind": "task",
            "entry": {
                "executable": "powershell.exe",
                "args": ["-NoProfile", "-File", "run.ps1"],
                "workingDirectory": "."
            }
        })
    }

    fn service() -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.0",
            "id": "home.example.media-server",
            "name": "Media Server",
            "version": "1.2.0",
            "kind": "service",
            "entry": {
                "executable": "powershell.exe",
                "args": ["-File", "server.ps1"],
                "workingDirectory": "."
            }
        })
    }

    fn plugin() -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.2",
            "id": "work.internal.media-studio",
            "name": "Media Studio",
            "version": "1.0.0",
            "kind": "plugin",
            "permissions": ["actions", "storage", "ai.gateway"],
            "actions": [{
                "id": "list_recent",
                "label": "List recent",
                "executable": "powershell.exe",
                "args": ["-File", "list.ps1"],
                "workingDirectory": ".",
                "timeoutSeconds": 30
            }],
            "contributions": {
                "uiRoot": "ui",
                "sidebarPages": [{
                    "id": "studio",
                    "title": "Studio",
                    "icon": "sparkles",
                    "renderer": "iframe",
                    "source": "package",
                    "entry": "index.html"
                }],
                "dashboardWidgets": [{
                    "id": "recent-gallery",
                    "title": "Recent",
                    "size": "md",
                    "renderer": "declarative",
                    "actionId": "list_recent"
                }]
            }
        })
    }

    fn structure2_plugin() -> Value {
        json!({
            "manifestVersion": 2,
            "protocolVersion": "1.4",
            "minProtocolVersion": "1.3",
            "requiredCapabilities": [
                "extension.slots@1.0",
                "extension.services@1.1",
                "extension.kv@1.1",
                "theme.colors@1.0"
            ],
            "optionalCapabilities": ["ui.blocks@1.0", "bridge.new@1.0"],
            "id": "work.internal.studio",
            "name": "Studio",
            "version": "2.0.0",
            "kind": "plugin",
            "permissions": ["actions", "storage", "capabilities"],
            "actions": [{
                "id": "render",
                "label": "Render",
                "executable": "powershell.exe",
                "args": ["-File", "render.ps1"]
            }],
            "serviceDependencies": [{
                "manifestId": "home.example.media-server",
                "minVersion": "1.2.0",
                "maxVersionExclusive": "2.0.0"
            }],
            "storageVersion": 2,
            "storageMigrations": [{
                "from": 1,
                "rename": {"oldKey": "newKey"}
            }],
            "contributions": {
                "themes": [{
                    "id": "nord-dark",
                    "name": "Nord",
                    "appearance": "dark",
                    "extends": "notion-linear",
                    "file": "themes/nord.json"
                }]
            }
        })
    }

    #[test]
    fn structure_version_is_separate_from_target_and_package_version() {
        let m = parse_ok(task());
        assert_eq!(m.structure_version, 1);
        assert_eq!(m.protocol_version, ProtocolVersion::new(1, 0));
        assert_eq!(m.min_protocol_version, ProtocolVersion::new(1, 0));
        assert_eq!(m.version, "1.0.0");
        assert_eq!(m.kind, ScriptKind::Task);
        assert!(m.required_capabilities.is_empty());

        let mut value = structure2_plugin();
        value["futureTopLevelField"] = json!({"keep": true});
        let m = parse_ok(value);
        assert_eq!(m.structure_version, 2);
        assert_eq!(m.protocol_version, ProtocolVersion::new(1, 4));
        assert_eq!(m.min_protocol_version, ProtocolVersion::new(1, 3));
        assert_eq!(m.required_capabilities.len(), 4);
        assert_eq!(
            m.optional_capabilities[0],
            CapabilityId::new("ui.blocks", 1, 0)
        );
        assert_eq!(m.raw["futureTopLevelField"]["keep"], json!(true));
        assert!(m.raw.get("entry").is_none());
    }

    #[test]
    fn unknown_structure_version_and_structure_1_new_fields_are_rejected() {
        let mut v = task();
        v["manifestVersion"] = json!(3);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        for field in [
            ("minProtocolVersion", json!("1.0")),
            ("requiredCapabilities", json!([])),
            ("optionalCapabilities", json!([])),
            ("serviceDependencies", json!([])),
            ("storageVersion", json!(2)),
            ("storageMigrations", json!([])),
        ] {
            let mut v = task();
            v[field.0] = field.1;
            assert_eq!(
                err(v).code,
                ManifestErrorCode::InvalidManifest,
                "field={}",
                field.0
            );
        }
    }

    #[test]
    fn bom_utf8_and_size_limits_are_enforced() {
        let raw = task().to_string();
        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(raw.as_bytes());
        let m = parse_manifest_bytes(&with_bom).unwrap();
        assert_eq!(m.id, "home.example.backup");

        let invalid_utf8 = vec![b'{', 0xFF, b'}'];
        assert_eq!(
            parse_manifest_bytes(&invalid_utf8).unwrap_err().code,
            ManifestErrorCode::InvalidManifest
        );

        let mut oversized = vec![b' '; MAX_MANIFEST_BYTES + 1];
        oversized[0] = b'{';
        let last = oversized.len() - 1;
        oversized[last] = b'}';
        assert_eq!(
            parse_manifest_bytes(&oversized).unwrap_err().code,
            ManifestErrorCode::InvalidManifest
        );
    }

    #[test]
    fn input_declaration_semantics_and_validation() {
        let mut v = task();
        v["protocolVersion"] = json!("1.1");
        v["inputs"] = json!([
            {"key": "targetUrl", "label": "URL", "type": "string", "required": true, "maxLength": 2048, "pattern": "^https?://", "placeholder": "https://..."},
            {"key": "notes", "label": "Notes", "type": "text", "maxLength": 2000},
            {"key": "quality", "label": "Quality", "type": "select", "default": "1080p", "options": [{"label": "HD", "value": "1080p"}, {"label": "4K", "value": "2160p"}]},
            {"key": "maxConcurrency", "label": "Concurrency", "type": "number", "integer": true, "min": 1, "max": 16, "default": 4, "unit": "threads"},
            {"key": "cookieFile", "label": "Cookies", "type": "file", "mustExist": true, "extensions": [".txt", ".json"]},
            {"key": "outputDir", "label": "Output", "type": "directory", "required": true, "mustExist": true},
            {"key": "overwrite", "label": "Overwrite", "type": "boolean", "default": false},
            {"key": "authToken", "label": "Token", "type": "string", "secret": true}
        ]);
        let m = parse_ok(v);
        assert_eq!(m.inputs.as_ref().unwrap().len(), 8);
        assert!(m.inputs.as_ref().unwrap()[7].secret);
        assert_eq!(m.inputs.as_ref().unwrap()[3].min, Some(1.0));
        assert_eq!(m.inputs.as_ref().unwrap()[4].must_exist, Some(true));

        // protocolVersion 1.0 with inputs is rejected.
        let mut v = task();
        v["inputs"] = json!([{"key": "x", "label": "X", "type": "string"}]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // service with inputs is rejected.
        let mut v = service();
        v["protocolVersion"] = json!("1.1");
        v["inputs"] = json!([{"key": "x", "label": "X", "type": "string"}]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // empty inputs array is rejected.
        let mut v = task();
        v["protocolVersion"] = json!("1.1");
        v["inputs"] = json!([]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        let base = || {
            let mut v = task();
            v["protocolVersion"] = json!("1.1");
            v
        };

        // duplicate key
        let mut v = base();
        v["inputs"] = json!([
            {"key": "x", "label": "X", "type": "string"},
            {"key": "x", "label": "Y", "type": "string"}
        ]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // secret + default
        let mut v = base();
        v["inputs"] = json!([{"key": "x", "label": "X", "type": "string", "secret": true, "default": "plain"}]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // lookaround and backreference patterns
        for pattern in ["(?=a)", "(a)\\1"] {
            let mut v = base();
            v["inputs"] = json!([{"key": "x", "label": "X", "type": "string", "pattern": pattern}]);
            assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest, "pattern={pattern}");
        }

        // number min > max
        let mut v = base();
        v["inputs"] = json!([{"key": "n", "label": "N", "type": "number", "min": 5, "max": 1}]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // integer default fractional
        let mut v = base();
        v["inputs"] = json!([{"key": "n", "label": "N", "type": "number", "integer": true, "default": 1.5}]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // select duplicate option value / default not in options
        let mut v = base();
        v["inputs"] = json!([{"key": "s", "label": "S", "type": "select", "options": [
            {"label": "A", "value": "a"}, {"label": "B", "value": "a"}
        ]}]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);
        let mut v = base();
        v["inputs"] = json!([{"key": "s", "label": "S", "type": "select", "default": "c", "options": [
            {"label": "A", "value": "a"}
        ]}]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // default file UNC / relative path
        for bad in ["\\\\server\\share\\x", "relative\\x.txt", "\\\\?\\C:\\x"] {
            let mut v = base();
            v["inputs"] = json!([{"key": "f", "label": "F", "type": "file", "default": bad}]);
            assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest, "default={bad}");
        }
        // default string length / pattern mismatch
        let mut v = base();
        v["inputs"] = json!([{"key": "s", "label": "S", "type": "string", "maxLength": 2, "default": "abc"}]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);
        let mut v = base();
        v["inputs"] = json!([{"key": "s", "label": "S", "type": "string", "pattern": "^a+$", "default": "b"}]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);
    }

    #[test]
    fn plugin_declaration_semantics_and_references() {
        let m = parse_ok(plugin());
        assert_eq!(m.kind, ScriptKind::Plugin);
        assert!(m.entry.is_none());
        let contrib = m.contributions.as_ref().unwrap();
        assert_eq!(contrib.ui_root.as_deref(), Some("ui"));
        assert_eq!(contrib.sidebar_pages.len(), 1);
        assert_eq!(
            m.actions[0].timeout_seconds,
            30
        );

        // plugin requires protocolVersion >= 1.2
        let mut v = plugin();
        v["protocolVersion"] = json!("1.1");
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // plugin forbids entry
        let mut v = plugin();
        v["entry"] = json!({"executable": "powershell.exe"});
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // plugin requires contributions with at least one slot
        let mut v = plugin();
        v.as_object_mut().unwrap().remove("contributions");
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);
        let mut v = plugin();
        v["contributions"] = json!({});
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // task/service forbid actions
        let mut v = task();
        v["actions"] = json!([{"id": "a", "label": "A", "executable": "powershell.exe"}]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // duplicate action id
        let mut v = plugin();
        v["actions"] = json!([
            {"id": "a", "label": "A", "executable": "powershell.exe"},
            {"id": "a", "label": "B", "executable": "powershell.exe"}
        ]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // declarative view referencing unknown action id
        let mut v = plugin();
        v["contributions"]["dashboardWidgets"][0]["actionId"] = json!("missing");
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // declarative view requires actions permission
        let mut v = plugin();
        v["permissions"] = json!(["storage"]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // duplicate slot id within one array
        let mut v = plugin();
        v["contributions"]["sidebarPages"] = json!([
            {"id": "same", "title": "A", "renderer": "iframe", "entry": "a.html"},
            {"id": "same", "title": "B", "renderer": "iframe", "entry": "b.html"}
        ]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // duplicate theme id
        let mut v = plugin();
        v["contributions"]["themes"] = json!([
            {"id": "t", "name": "T1", "appearance": "dark", "extends": "notion-linear", "file": "themes/t1.json"},
            {"id": "t", "name": "T2", "appearance": "light", "extends": "notion-linear", "file": "themes/t2.json"}
        ]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // detailAction open_view must reference a declared view
        let mut v = plugin();
        v["contributions"]["detailActions"] = json!([{
            "id": "open",
            "label": "Open",
            "kind": "open_view",
            "viewId": "missing",
            "target": {"kinds": ["task"]}
        }]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // task contributions cannot use themes/declarative/invoke_action
        let mut v = task();
        v["protocolVersion"] = json!("1.2");
        v["contributions"] = json!({"themes": [{"id": "t", "name": "T", "appearance": "dark", "extends": "notion-linear", "file": "t.json"}]});
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);
        let mut v = task();
        v["protocolVersion"] = json!("1.2");
        v["contributions"] = json!({"sidebarPages": [{"id": "s", "title": "S", "renderer": "declarative", "actionId": "x"}]});
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);
    }

    #[test]
    fn service_dependencies_and_storage_migrations_are_validated() {
        let m = parse_ok(structure2_plugin());
        assert_eq!(m.service_dependencies.len(), 1);
        assert_eq!(m.storage_version, Some(2));
        assert_eq!(m.storage_migrations.len(), 1);

        // duplicate manifestId
        let mut v = structure2_plugin();
        v["serviceDependencies"] = json!([
            {"manifestId": "a.b.c"},
            {"manifestId": "a.b.c"}
        ]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // minVersion must be < maxVersionExclusive
        let mut v = structure2_plugin();
        v["serviceDependencies"] = json!([{
            "manifestId": "a.b.c", "minVersion": "2.0.0", "maxVersionExclusive": "2.0.0"
        }]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);
        let mut v = structure2_plugin();
        v["serviceDependencies"] = json!([{
            "manifestId": "a.b.c", "minVersion": "02.0.0"
        }]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // serviceDependencies require capabilities permission and structure 2
        let mut v = structure2_plugin();
        v["permissions"] = json!(["actions", "storage"]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // storage version requires storage permission
        let mut v = structure2_plugin();
        v["permissions"] = json!(["actions", "capabilities"]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // migration from >= storageVersion
        let mut v = structure2_plugin();
        v["storageMigrations"] = json!([{"from": 2, "rename": {"a": "b"}}]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);
        // migrations with omitted storageVersion default target 1 -> from 1 invalid
        let mut v = structure2_plugin();
        v.as_object_mut().unwrap().remove("storageVersion");
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // duplicate from
        let mut v = structure2_plugin();
        v["storageVersion"] = json!(4);
        v["storageMigrations"] = json!([
            {"from": 1, "rename": {"a": "b"}},
            {"from": 1, "rename": {"c": "d"}}
        ]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // rename targets must be distinct and disjoint from source keys
        let mut v = structure2_plugin();
        v["storageMigrations"] = json!([{"from": 1, "rename": {"a": "b", "c": "b"}}]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);
        let mut v = structure2_plugin();
        v["storageMigrations"] = json!([{"from": 1, "rename": {"a": "b", "b": "c"}}]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);
    }

    #[test]
    fn major_version_and_min_version_are_negotiated_against_host() {
        let host = HostSupport::v1_3_default();
        let m = parse_ok(task());
        let n = m.negotiate(&host).unwrap();
        assert_eq!(n.core, ProtocolVersion::new(1, 0));
        assert_eq!(n.core_string(), "1.0");

        // major mismatch rejected
        let mut v = task();
        v["protocolVersion"] = json!("2.0");
        let m = parse_ok(v);
        let e = m.negotiate(&host).unwrap_err();
        assert_eq!(e.code, ManifestErrorCode::IncompatibleProtocol);

        // min > target is invalid manifest
        let mut v = task();
        v["manifestVersion"] = json!(2);
        v["protocolVersion"] = json!("1.2");
        v["minProtocolVersion"] = json!("1.3");
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // min major mismatch is invalid manifest
        let mut v = task();
        v["manifestVersion"] = json!(2);
        v["protocolVersion"] = json!("1.2");
        v["minProtocolVersion"] = json!("2.0");
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // target 1.4, min 1.3, host core 1.3 -> 1.3
        let mut v = task();
        v["manifestVersion"] = json!(2);
        v["protocolVersion"] = json!("1.4");
        v["minProtocolVersion"] = json!("1.3");
        let m = parse_ok(v);
        assert_eq!(m.negotiate(&host).unwrap().core, ProtocolVersion::new(1, 3));
        let host_12 = HostSupport::new(ProtocolVersion::new(1, 2));
        assert_eq!(
            m.negotiate(&host_12).unwrap_err().code,
            ManifestErrorCode::IncompatibleProtocol
        );

        // Host newer than target negotiates down to target.
        let m = parse_ok(task());
        let mut v = task();
        v["protocolVersion"] = json!("1.1");
        let m2 = parse_ok(v);
        assert_eq!(m2.negotiate(&host).unwrap().core, ProtocolVersion::new(1, 1));
        assert_eq!(m.negotiate(&host).unwrap().core, ProtocolVersion::new(1, 0));
    }

    #[test]
    fn implicit_core_floor_blocks_old_hosts() {
        let mut v = task();
        v["protocolVersion"] = json!("1.1");
        v["inputs"] = json!([{"key": "x", "label": "X", "type": "string"}]);
        let m = parse_ok(v);
        let host_10 = HostSupport::new(ProtocolVersion::new(1, 0))
            .with_capability("core.inputs", 1, 1);
        assert_eq!(
            m.negotiate(&host_10).unwrap_err().code,
            ManifestErrorCode::IncompatibleProtocol
        );
        let host_11 = HostSupport::new(ProtocolVersion::new(1, 1))
            .with_capability("core.inputs", 1, 1);
        assert_eq!(
            m.negotiate(&host_11).unwrap().core,
            ProtocolVersion::new(1, 1)
        );

        let plugin = parse_ok(plugin());
        let host_11 = HostSupport::new(ProtocolVersion::new(1, 1))
            .with_capability("extension.slots", 1, 0)
            .with_capability("ui.blocks", 1, 0)
            .with_capability("bridge.base", 1, 0);
        assert_eq!(
            plugin.negotiate(&host_11).unwrap_err().code,
            ManifestErrorCode::IncompatibleProtocol
        );

        let mut v = task();
        v["protocolVersion"] = json!("1.2");
        v["contributions"] = json!({"sidebarPages": [{
            "id": "s", "title": "S", "renderer": "iframe", "entry": "index.html"
        }]});
        let m = parse_ok(v);
        let host_11 = HostSupport::new(ProtocolVersion::new(1, 1))
            .with_capability("extension.slots", 1, 0)
            .with_capability("bridge.base", 1, 0);
        assert_eq!(
            m.negotiate(&host_11).unwrap_err().code,
            ManifestErrorCode::IncompatibleProtocol
        );
    }

    #[test]
    fn capability_negotiation_reports_actual_versions_and_missing_items() {
        let host = HostSupport::v1_3_default();
        let mut v = task();
        v["manifestVersion"] = json!(2);
        v["protocolVersion"] = json!("1.3");
        v["requiredCapabilities"] = json!(["ai.gateway@1.0"]);
        v["optionalCapabilities"] = json!(["ui.blocks@1.0", "bridge.new@1.0"]);
        let m = parse_ok(v);
        let n = m.negotiate(&host).unwrap();
        assert_eq!(n.core, ProtocolVersion::new(1, 3));
        assert!(n.capability_strings().contains(&"ai.gateway@1.0".to_string()));
        assert!(n.capability_strings().contains(&"ui.blocks@1.0".to_string()));
        assert_eq!(n.missing_optional, vec!["bridge.new@1.0"]);

        // host provides a newer same-major minor; negotiated reports actual.
        let host_newer = host.clone().with_capability("ai.gateway", 1, 2);
        let n = m.negotiate(&host_newer).unwrap();
        assert!(n.capability_strings().contains(&"ai.gateway@1.2".to_string()));

        // required capability missing, all missing listed
        let mut v = task();
        v["manifestVersion"] = json!(2);
        v["protocolVersion"] = json!("1.3");
        v["requiredCapabilities"] = json!(["ai.gateway@1.0", "ui.blocks@1.0"]);
        let m = parse_ok(v);
        let host_min = HostSupport::v1_3_default()
            .without_capability("ai.gateway")
            .without_capability("ui.blocks");
        let e = m.negotiate(&host_min).unwrap_err();
        assert_eq!(e.code, ManifestErrorCode::MissingCapability);
        assert!(e.missing.contains(&"ai.gateway@1.0".to_string()));
        assert!(e.missing.contains(&"ui.blocks@1.0".to_string()));
        assert_eq!(e.missing.len(), 2);

        // too-low or wrong-major capability is missing.
        let host_old = HostSupport::v1_3_default().with_capability("ai.gateway", 1, 0);
        let mut v = task();
        v["manifestVersion"] = json!(2);
        v["protocolVersion"] = json!("1.3");
        v["requiredCapabilities"] = json!(["ai.gateway@1.1"]);
        let m = parse_ok(v);
        assert_eq!(
            m.negotiate(&host_old).unwrap_err().code,
            ManifestErrorCode::MissingCapability
        );
        let host_wrong_major = HostSupport::v1_3_default().with_capability("ai.gateway", 2, 0);
        assert_eq!(
            m.negotiate(&host_wrong_major).unwrap_err().code,
            ManifestErrorCode::MissingCapability
        );

        // invalid format, duplicates, cross-table duplicates, >64 combined
        for caps in [
            json!(["AI.gateway@1.0"]),
            json!(["ai@1.0"]),
            json!(["ai.gateway@1"]),
            json!(["ai.gateway@1.0", "ai.gateway@1.1"]),
        ] {
            let mut v = task();
            v["manifestVersion"] = json!(2);
            v["requiredCapabilities"] = caps;
            assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);
        }
        let mut v = task();
        v["manifestVersion"] = json!(2);
        v["requiredCapabilities"] = json!(["ai.gateway@1.0"]);
        v["optionalCapabilities"] = json!(["ai.gateway@1.0"]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        let names: Vec<String> = (0..70)
            .map(|i| format!("cap.{i}@1.0"))
            .collect();
        let mut v = task();
        v["manifestVersion"] = json!(2);
        v["requiredCapabilities"] = json!(names[..35]);
        v["optionalCapabilities"] = json!(names[35..]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);
    }

    #[test]
    fn implicit_capabilities_are_required_and_cannot_be_downgraded() {
        // task inputs -> core.inputs@1.1
        let mut v = task();
        v["protocolVersion"] = json!("1.1");
        v["inputs"] = json!([{"key": "x", "label": "X", "type": "string"}]);
        let m = parse_ok(v);
        let host = HostSupport::new(ProtocolVersion::new(1, 3))
            .without_capability("core.inputs");
        let e = m.negotiate(&host).unwrap_err();
        assert_eq!(e.code, ManifestErrorCode::MissingCapability);
        assert!(e.missing.contains(&"core.inputs@1.1".to_string()));

        // Explicit required raises but cannot lower the implicit floor.
        let mut v = task();
        v["manifestVersion"] = json!(2);
        v["protocolVersion"] = json!("1.3");
        v["requiredCapabilities"] = json!(["core.inputs@1.2"]);
        let m = parse_ok(v);
        let e = m.negotiate(&HostSupport::v1_3_default().with_capability("core.inputs", 1, 1))
            .unwrap_err();
        assert_eq!(e.code, ManifestErrorCode::MissingCapability);
        // explicit core.inputs without declared inputs fails the precondition
        let e = m.negotiate(&HostSupport::v1_3_default()).unwrap_err();
        assert_eq!(e.code, ManifestErrorCode::MissingCapability);
        assert!(e.missing.contains(&"core.inputs@1.2".to_string()));

        // plugin slots/actions -> extension.slots@1.0, declarative -> ui.blocks@1.0,
        // package iframe -> bridge.base@1.0
        let m = parse_ok(plugin());
        let e = m
            .negotiate(
                &HostSupport::v1_3_default().without_capability("extension.slots"),
            )
            .unwrap_err();
        assert_eq!(e.code, ManifestErrorCode::MissingCapability);
        assert!(e.missing.contains(&"extension.slots@1.0".to_string()));

        let e = m
            .negotiate(&HostSupport::v1_3_default().without_capability("ui.blocks"))
            .unwrap_err();
        assert_eq!(e.code, ManifestErrorCode::MissingCapability);
        assert!(e.missing.contains(&"ui.blocks@1.0".to_string()));

        let e = m
            .negotiate(&HostSupport::v1_3_default().without_capability("bridge.base"))
            .unwrap_err();
        assert_eq!(e.code, ManifestErrorCode::MissingCapability);
        assert!(e.missing.contains(&"bridge.base@1.0".to_string()));

        // task without UI but explicit required ui.blocks on a host that lacks it
        let mut v = task();
        v["manifestVersion"] = json!(2);
        v["protocolVersion"] = json!("1.3");
        v["requiredCapabilities"] = json!(["ui.blocks@1.0"]);
        let m = parse_ok(v);
        let e = m
            .negotiate(&HostSupport::v1_3_default().without_capability("ui.blocks"))
            .unwrap_err();
        assert_eq!(e.code, ManifestErrorCode::MissingCapability);
        // host supports capability but negotiated core < 1.2 -> missing
        let host_low_core = HostSupport::new(ProtocolVersion::new(1, 1))
            .with_capability("ui.blocks", 1, 0);
        let e = m.negotiate(&host_low_core).unwrap_err();
        assert_eq!(e.code, ManifestErrorCode::MissingCapability);
        assert!(e.missing.contains(&"ui.blocks@1.0".to_string()));

        // bridge.watch automatically requires bridge.execution
        let mut v = task();
        v["manifestVersion"] = json!(2);
        v["protocolVersion"] = json!("1.3");
        v["requiredCapabilities"] = json!(["bridge.watch@1.1"]);
        let m = parse_ok(v);
        let e = m
            .negotiate(
                &HostSupport::v1_3_default()
                    .with_capability("bridge.watch", 1, 1)
                    .without_capability("bridge.execution"),
            )
            .unwrap_err();
        assert_eq!(e.code, ManifestErrorCode::MissingCapability);
        assert!(e.missing.contains(&"bridge.execution@1.1".to_string()));

        // structure 2 plugin implicit services/kv/theme capabilities
        let m = parse_ok(structure2_plugin());
        let e = m
            .negotiate(
                &HostSupport::v1_3_default().without_capability("extension.services"),
            )
            .unwrap_err();
        assert_eq!(e.code, ManifestErrorCode::MissingCapability);
        let e = m
            .negotiate(&HostSupport::v1_3_default().without_capability("extension.kv"))
            .unwrap_err();
        assert_eq!(e.code, ManifestErrorCode::MissingCapability);
        let e = m
            .negotiate(&HostSupport::v1_3_default().without_capability("theme.colors"))
            .unwrap_err();
        assert_eq!(e.code, ManifestErrorCode::MissingCapability);

        // optional capability that matches is reported in capabilities too
        let mut v = task();
        v["manifestVersion"] = json!(2);
        v["protocolVersion"] = json!("1.3");
        v["optionalCapabilities"] = json!(["ui.blocks@1.0"]);
        let m = parse_ok(v);
        let n = m.negotiate(&HostSupport::v1_3_default()).unwrap();
        assert!(n.capability_strings().contains(&"ui.blocks@1.0".to_string()));
        assert!(n.missing_optional.is_empty());
        // missing optional surfaces in missingOptional
        let n = m
            .negotiate(&HostSupport::v1_3_default().without_capability("ui.blocks"))
            .unwrap();
        assert_eq!(n.missing_optional, vec!["ui.blocks@1.0"]);
    }

    #[test]
    fn command_line_and_argument_limits_are_enforced() {
        // each arg must be <= 8192 UTF-8 bytes even when chars <= 8192
        let mut v = task();
        v["entry"]["args"] = json!(["中".repeat(3000)]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // each arg max chars
        let mut v = task();
        v["entry"]["args"] = json!(["a".repeat(MAX_ARG_CHARS + 1)]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // combined command line > 32767 UTF-16 code units
        let mut v = task();
        v["entry"]["args"] = json!(vec!["a".repeat(8192); 4]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);

        // action args use the same limits
        let mut v = plugin();
        v["actions"][0]["args"] = json!(["中".repeat(3000)]);
        assert_eq!(err(v).code, ManifestErrorCode::InvalidManifest);
    }

    #[test]
    fn package_paths_are_validated_with_containment_and_working_directory() {
        let pkg = TempPackage::new();
        pkg.write("bin/tool.exe", "x");
        pkg.mkdir("work");
        pkg.write("config.json", "{}");
        pkg.write("icon.png", "x");

        let manifest = json!({
            "manifestVersion": 1,
            "protocolVersion": "1.0",
            "id": "home.example.local",
            "name": "Local",
            "version": "1.0.0",
            "kind": "task",
            "entry": {
                "executable": "bin\\tool.exe",
                "args": ["run"],
                "workingDirectory": "work"
            },
            "configFiles": ["config.json"],
            "icon": "icon.png"
        });
        pkg.write("manifest.json", &manifest.to_string());
        let loaded = load_manifest_from_dir(&pkg.root).unwrap();
        assert_eq!(loaded.id, "home.example.local");

        // missing executable
        let mut bad = manifest.clone();
        bad["entry"]["executable"] = json!("bin\\missing.exe");
        pkg.write("manifest.json", &bad.to_string());
        assert_eq!(
            load_manifest_from_dir(&pkg.root).unwrap_err().code,
            ManifestErrorCode::PackagePathInvalid
        );

        // working directory must exist
        let mut bad = manifest.clone();
        bad["entry"]["workingDirectory"] = json!("missing-work");
        pkg.write("manifest.json", &bad.to_string());
        assert_eq!(
            load_manifest_from_dir(&pkg.root).unwrap_err().code,
            ManifestErrorCode::PackagePathInvalid
        );

        // working directory escape
        let mut bad = manifest.clone();
        bad["entry"]["workingDirectory"] = json!("..\\escape");
        pkg.write("manifest.json", &bad.to_string());
        assert_eq!(
            load_manifest_from_dir(&pkg.root).unwrap_err().code,
            ManifestErrorCode::PackagePathInvalid
        );

        // executable escape
        let mut bad = manifest.clone();
        bad["entry"]["executable"] = json!("..\\outside.exe");
        pkg.write("manifest.json", &bad.to_string());
        assert_eq!(
            load_manifest_from_dir(&pkg.root).unwrap_err().code,
            ManifestErrorCode::PackagePathInvalid
        );

        // configFiles / icon containment
        let mut bad = manifest.clone();
        bad["configFiles"] = json!(["../secret.json"]);
        pkg.write("manifest.json", &bad.to_string());
        assert_eq!(
            load_manifest_from_dir(&pkg.root).unwrap_err().code,
            ManifestErrorCode::PackagePathInvalid
        );
        let mut bad = manifest.clone();
        bad["icon"] = json!("../icon.png");
        pkg.write("manifest.json", &bad.to_string());
        assert_eq!(
            load_manifest_from_dir(&pkg.root).unwrap_err().code,
            ManifestErrorCode::PackagePathInvalid
        );
    }

    #[test]
    fn plugin_iframe_entries_must_stay_inside_ui_root() {
        let pkg = TempPackage::new();
        pkg.write("ui/index.html", "<html></html>");
        pkg.write("outside.html", "<html></html>");
        pkg.mkdir("themes");
        pkg.write("themes/nord.json", "{}");

        let manifest = json!({
            "manifestVersion": 1,
            "protocolVersion": "1.2",
            "id": "work.internal.plugin",
            "name": "Plugin",
            "version": "1.0.0",
            "kind": "plugin",
            "permissions": ["actions"],
            "actions": [{"id": "a", "label": "A", "executable": "bin\\tool.exe"}],
            "contributions": {
                "uiRoot": "ui",
                "sidebarPages": [{
                    "id": "main", "title": "Main", "renderer": "iframe", "entry": "index.html"
                }],
                "themes": [{
                    "id": "t", "name": "T", "appearance": "dark",
                    "extends": "notion-linear", "file": "themes/nord.json"
                }]
            }
        });
        pkg.write("bin/tool.exe", "x");
        pkg.write("manifest.json", &manifest.to_string());
        assert!(load_manifest_from_dir(&pkg.root).is_ok());

        // iframe entry escaping uiRoot (`../outside.html`)
        let mut bad = manifest.clone();
        bad["contributions"]["sidebarPages"][0]["entry"] = json!("../outside.html");
        pkg.write("manifest.json", &bad.to_string());
        assert_eq!(
            load_manifest_from_dir(&pkg.root).unwrap_err().code,
            ManifestErrorCode::PackagePathInvalid
        );

        // missing iframe entry file
        let mut bad = manifest.clone();
        bad["contributions"]["sidebarPages"][0]["entry"] = json!("missing.html");
        pkg.write("manifest.json", &bad.to_string());
        assert_eq!(
            load_manifest_from_dir(&pkg.root).unwrap_err().code,
            ManifestErrorCode::PackagePathInvalid
        );

        // theme file escape
        let mut bad = manifest.clone();
        bad["contributions"]["themes"][0]["file"] = json!("../themes/nord.json");
        pkg.write("manifest.json", &bad.to_string());
        assert_eq!(
            load_manifest_from_dir(&pkg.root).unwrap_err().code,
            ManifestErrorCode::PackagePathInvalid
        );
    }

    #[test]
    fn prepare_manifest_rejects_incompatibility_for_registration_import_and_run() {
        let pkg = TempPackage::new();
        pkg.write("run.exe", "x");
        pkg.write(
            "manifest.json",
            &json!({
                "manifestVersion": 2,
                "protocolVersion": "1.4",
                "minProtocolVersion": "1.3",
                "requiredCapabilities": ["ai.gateway@1.0"],
                "id": "home.example.prepare",
                "name": "Prepare",
                "version": "1.0.0",
                "kind": "task",
                "entry": {"executable": ".\\run.exe"}
            })
            .to_string(),
        );

        let host = HostSupport::v1_3_default();
        let prepared = prepare_manifest(&pkg.root, &host).unwrap();
        assert_eq!(prepared.negotiated.core, ProtocolVersion::new(1, 3));
        assert!(prepared
            .negotiated
            .capability_strings()
            .contains(&"ai.gateway@1.0".to_string()));

        let host_no_ai = HostSupport::v1_3_default().without_capability("ai.gateway");
        assert_eq!(
            prepare_manifest(&pkg.root, &host_no_ai).unwrap_err().code,
            ManifestErrorCode::MissingCapability
        );

        let host_old = HostSupport::new(ProtocolVersion::new(1, 2))
            .with_capability("ai.gateway", 1, 0);
        assert_eq!(
            prepare_manifest(&pkg.root, &host_old).unwrap_err().code,
            ManifestErrorCode::IncompatibleProtocol
        );
    }
}
