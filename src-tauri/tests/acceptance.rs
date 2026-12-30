//! v1.3 acceptance integration suite (doc/01 §12.3–12.4, doc/02 §22,
//! doc/04 §15, external plugin protocol examples).
//!
//! These are black-box tests over the public module seams of the library.
//! They complement the focused `#[cfg(test)]` suites (cited in
//! `docs/acceptance-v1.3.md`) and cover the cross-module scenarios requested
//! by Task 8.3: offline plugin registration, shared service degradation and
//! re-registration, immediate revocation, queue replacement / idempotency /
//! restart recovery, and the two external plugin example manifests.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use personal_manager_lib::testing_facade::application::plugins::{
    BoundServiceAction, PluginActionManager, PluginErrorCode, PluginHostService, PluginSlotKind,
    ServiceDependencyState, StartPluginActionRequest,
};
use personal_manager_lib::testing_facade::application::read_models::ReadModels;
use personal_manager_lib::testing_facade::application::registration_service::{
    RegisterRequest, RegistrationService, ServicePolicy, TaskPolicy,
};
use personal_manager_lib::testing_facade::application::request_repository::{Principal, RequestReason};
use personal_manager_lib::testing_facade::application::service_service::{ServiceComponents, ServiceService};
use personal_manager_lib::testing_facade::application::task_service::{
    AllowAllAuthorizer, AttemptJob, ExecutorError, ExecutorOutcome, RunControl, ScriptExecutor,
    SubmitRequest, TaskAuthorizer, TaskComponents, TaskError, TaskService,
};
use personal_manager_lib::testing_facade::bootstrap::lifecycle::{
    Lifecycle, LifecycleComponents, LifecycleConfig, StartupOutcome,
};
use personal_manager_lib::testing_facade::domain::request_state::{RequestOutcome, RequestStatus};
use personal_manager_lib::testing_facade::domain::types::{ExecutionState, FailureReason, OverlapPolicy};
use personal_manager_lib::testing_facade::infrastructure::db::Database;
use personal_manager_lib::testing_facade::platform::windows::credentials::RequestKeyStore;
use personal_manager_lib::testing_facade::platform::windows::notifications::{
    DesktopNotification, DesktopNotificationSink,
};
use personal_manager_lib::testing_facade::protocol::event_parser::ProtocolVersion;
use personal_manager_lib::testing_facade::protocol::manifest_loader::{
    prepare_manifest, HostSupport, ManifestErrorCode,
};
use personal_manager_lib::testing_facade::runtime::media_token::{
    MediaFileIdentity, MediaKind, MediaTokenError, MediaTokenSpec, MediaTokenStore,
};
use serde_json::{json, Map, Value};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Fixture helpers
// ---------------------------------------------------------------------------

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("pm-acceptance-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn write(&self, rel: &str, content: &str) {
        let target = self.path.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(target, content).unwrap();
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Locate the sibling `PersonalManager-Plugins` repository (overridable via
/// `PM_PLUGINS_REPO`). Both fixture manifests must be read from the real
/// external repository, never copied into host source.
fn plugins_repo_root() -> PathBuf {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(raw) = std::env::var_os("PM_PLUGINS_REPO") {
        candidates.push(PathBuf::from(raw));
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    candidates.push(manifest_dir.join("..").join("..").join("PersonalManager-Plugins"));
    candidates.push(manifest_dir.join("..").join("PersonalManager-Plugins"));
    candidates.push(PathBuf::from(r"G:\Github\My\PersonalManager-Plugins"));
    for candidate in &candidates {
        if candidate.join("examples").join("declarative-hello").join("manifest.json").is_file()
            && candidate.join("examples").join("theme-aurora").join("manifest.json").is_file()
        {
            return candidate.clone();
        }
    }
    panic!(
        "PersonalManager-Plugins repository not found; set PM_PLUGINS_REPO. Tried: {:?}",
        candidates
    );
}

fn repo_schema(rel: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("schemas")
        .join(rel);
    let raw = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read schema {}: {e}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parse schema {}: {e}", path.display()))
}

fn validate_with_schema(rel: &str, instance: &Value) -> Result<(), String> {
    let document = repo_schema(rel);
    let validator = jsonschema::draft202012::options()
        .should_validate_formats(true)
        .build(&document)
        .unwrap_or_else(|e| panic!("compile schema {rel}: {e}"));
    validator.validate(instance).map_err(|e| e.to_string())
}

fn task_manifest(id: &str, structure: u64, protocol: &str, with_inputs: bool) -> Value {
    let mut manifest = json!({
        "manifestVersion": structure,
        "protocolVersion": protocol,
        "id": id,
        "name": format!("Acceptance Task {id}"),
        "version": "1.0.0",
        "kind": "task",
        "entry": {
            "executable": "./run.exe",
            "args": ["--fixture"],
            "workingDirectory": "."
        }
    });
    if with_inputs {
        manifest["inputs"] = json!([
            {"key": "name", "label": "Name", "type": "string"},
            {"key": "count", "label": "Count", "type": "number", "integer": true, "min": 0, "max": 10},
            {"key": "secretToken", "label": "Token", "type": "string", "secret": true}
        ]);
    }
    manifest
}

fn write_package(dir: &TempDir, manifest: &Value, extra_files: &[(&str, &str)]) {
    dir.write("manifest.json", &manifest.to_string());
    dir.write("run.exe", "");
    for (rel, content) in extra_files {
        dir.write(rel, content);
    }
}

fn register_task(db: &Database, dir: &Path, policy: TaskPolicy) -> String {
    RegistrationService::new(db)
        .register(
            RegisterRequest::new(dir)
                .with_trust_confirmed(true)
                .with_task_policy(policy),
        )
        .unwrap_or_else(|e| panic!("register task {}: {e:?}", dir.display()))
        .id
}

fn register_service(db: &Database, dir: &Path) -> String {
    RegistrationService::new(db)
        .register(
            RegisterRequest::new(dir)
                .with_trust_confirmed(true)
                .with_service_policy(ServicePolicy::default()),
        )
        .unwrap_or_else(|e| panic!("register service {}: {e:?}", dir.display()))
        .id
}

fn plugin_manifest(id: &str, version: &str, max_version_exclusive: &str) -> Value {
    json!({
        "manifestVersion": 2,
        "protocolVersion": "1.2",
        "id": id,
        "name": format!("Acceptance Plugin {id}"),
        "version": version,
        "kind": "plugin",
        "permissions": ["actions", "capabilities"],
        "actions": [{
            "id": "act",
            "label": "Act",
            "executable": "./run.exe",
            "args": [],
            "workingDirectory": ".",
            "timeoutSeconds": 30
        }],
        "serviceDependencies": [{
            "manifestId": "pm.acceptance.media-service",
            "minVersion": "1.0.0",
            "maxVersionExclusive": max_version_exclusive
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

fn register_plugin(db: &Database, dir: &Path) -> String {
    RegistrationService::new(db)
        .register(RegisterRequest::new(dir).with_trust_confirmed(true))
        .unwrap_or_else(|e| panic!("register plugin {}: {e:?}", dir.display()))
        .id
}

fn service_manifest(id: &str, version: &str) -> Value {
    json!({
        "manifestVersion": 1,
        "protocolVersion": "1.0",
        "id": id,
        "name": format!("Acceptance Service {id}"),
        "version": version,
        "kind": "service",
        "entry": {
            "executable": "./run.exe",
            "args": ["serve"],
            "workingDirectory": "."
        }
    })
}

fn table_count(db: &Database, table: &str) -> i64 {
    let rows = db
        .read_json(&format!("SELECT COUNT(*) AS n FROM {table}"), &[])
        .unwrap();
    rows[0]["n"].as_i64().unwrap()
}

fn wait_for<T>(timeout: Duration, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = probe() {
            return value;
        }
        if Instant::now() >= deadline {
            panic!("condition not reached within {timeout:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

// ---------------------------------------------------------------------------
// Executors and authorizer for deterministic acceptance runs
// ---------------------------------------------------------------------------

struct ImmediateExecutor {
    jobs: Mutex<Vec<AttemptJob>>,
}

impl ImmediateExecutor {
    fn new() -> Self {
        Self { jobs: Mutex::new(Vec::new()) }
    }

    fn jobs(&self) -> Vec<AttemptJob> {
        self.jobs.lock().unwrap().clone()
    }
}

impl ScriptExecutor for ImmediateExecutor {
    fn execute(
        &self,
        job: AttemptJob,
        _control: Arc<RunControl>,
        on_started: &(dyn Fn() + Send + Sync),
    ) -> Result<ExecutorOutcome, ExecutorError> {
        self.jobs.lock().unwrap().push(job);
        on_started();
        Ok(ExecutorOutcome::Exited { exit_code: 0 })
    }
}

struct GateExecutor {
    calls: AtomicUsize,
    jobs: Mutex<Vec<AttemptJob>>,
    waiting: Mutex<HashMap<String, Sender<ExecutorOutcome>>>,
}

impl GateExecutor {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            jobs: Mutex::new(Vec::new()),
            waiting: Mutex::new(HashMap::new()),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn jobs(&self) -> Vec<AttemptJob> {
        self.jobs.lock().unwrap().clone()
    }

    fn wait_started(&self, count: usize) {
        wait_for(Duration::from_secs(10), || {
            (self.jobs.lock().unwrap().len() >= count).then_some(())
        });
    }

    fn release(&self, execution_id: &str, outcome: ExecutorOutcome) {
        let sender = self
            .waiting
            .lock()
            .unwrap()
            .remove(execution_id)
            .unwrap_or_else(|| panic!("no gated attempt for {execution_id}"));
        sender.send(outcome).unwrap();
    }
}

impl ScriptExecutor for GateExecutor {
    fn execute(
        &self,
        job: AttemptJob,
        control: Arc<RunControl>,
        on_started: &(dyn Fn() + Send + Sync),
    ) -> Result<ExecutorOutcome, ExecutorError> {
        let (sender, receiver): (Sender<ExecutorOutcome>, Receiver<ExecutorOutcome>) = mpsc::channel();
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.waiting
            .lock()
            .unwrap()
            .insert(job.execution_id.clone(), sender);
        self.jobs.lock().unwrap().push(job.clone());
        on_started();
        loop {
            match receiver.recv_timeout(Duration::from_millis(10)) {
                Ok(outcome) => return Ok(outcome),
                Err(RecvTimeoutError::Timeout) => {
                    if control.is_cancelled() {
                        self.waiting.lock().unwrap().remove(&job.execution_id);
                        return Ok(ExecutorOutcome::Exited { exit_code: 0 });
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Ok(ExecutorOutcome::Exited { exit_code: 0 })
                }
            }
        }
    }
}

struct SwitchAuthorizer {
    allowed: AtomicBool,
}

impl SwitchAuthorizer {
    fn new() -> Self {
        Self { allowed: AtomicBool::new(true) }
    }

    fn revoke(&self) {
        self.allowed.store(false, Ordering::SeqCst);
    }
}

impl TaskAuthorizer for SwitchAuthorizer {
    fn authorize(&self, _principal: &Principal, _registration_id: &str) -> Result<(), TaskError> {
        if self.allowed.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(TaskError::forbidden("acceptance authorizer revoked the principal"))
        }
    }
}

struct NoopSink;

impl DesktopNotificationSink for NoopSink {
    fn show(&self, _notification: &DesktopNotification) -> Result<(), String> {
        Ok(())
    }
}

fn service_for(
    db: Arc<Database>,
    data_dir: &Path,
    authorizer: Arc<dyn TaskAuthorizer>,
    executor: Arc<dyn ScriptExecutor>,
) -> TaskService {
    TaskService::with_components(
        db,
        data_dir,
        Arc::new(RequestKeyStore::dpapi(data_dir.join("request_dedup.key"))),
        TaskComponents::new()
            .with_authorizer(authorizer)
            .with_executor(executor),
    )
}

fn wait_terminal(service: &TaskService, execution_id: &str) -> personal_manager_lib::testing_facade::application::task_service::ExecutionSnapshot {
    wait_for(Duration::from_secs(10), || {
        service
            .get_execution(execution_id)
            .unwrap()
            .filter(|snapshot| snapshot.status.is_terminal())
    })
}

fn wait_request_terminal(
    service: &TaskService,
    request_id: &str,
) -> personal_manager_lib::testing_facade::application::request_repository::RequestView {
    wait_for(Duration::from_secs(10), || {
        service
            .get_request(request_id)
            .unwrap()
            .filter(|view| view.status != RequestStatus::Queued)
    })
}

// ---------------------------------------------------------------------------
// External plugin examples (doc/01 §12.3 #1/#6, doc/04 §15.7)
// ---------------------------------------------------------------------------

#[test]
fn external_plugin_examples_validate_against_host_schema_and_loader() {
    let repo = plugins_repo_root();
    let host = HostSupport::v1_3_default();

    let declarative = repo.join("examples").join("declarative-hello");
    let raw = fs::read_to_string(declarative.join("manifest.json")).unwrap();
    let value: Value = serde_json::from_str(&raw).unwrap();
    validate_with_schema("pmsp/v1/manifest.schema.json", &value)
        .unwrap_or_else(|e| panic!("declarative-hello manifest must pass host schema: {e}"));
    let prepared = prepare_manifest(&declarative, &host)
        .unwrap_or_else(|e| panic!("declarative-hello loader validation failed: {e}"));
    assert_eq!(prepared.manifest.kind, personal_manager_lib::testing_facade::protocol::event_parser::ScriptKind::Plugin);
    assert_eq!(prepared.manifest.id, "pm.example.declarative.hello");
    assert_eq!(prepared.manifest.actions.len(), 1);
    assert_eq!(prepared.manifest.actions[0].id, "render");
    let contributions = prepared.manifest.contributions.as_ref().expect("contributions");
    assert_eq!(contributions.sidebar_pages.len(), 1);
    assert_eq!(contributions.sidebar_pages[0].id, "hello");
    assert!(contributions.sidebar_pages[0].is_declarative());
    personal_manager_lib::testing_facade::application::plugins::validate_manifest_extensions(
        &prepared.manifest,
        &declarative,
    )
    .unwrap_or_else(|e| panic!("declarative-hello host extension validation failed: {e}"));

    let aurora = repo.join("examples").join("theme-aurora");
    let raw = fs::read_to_string(aurora.join("manifest.json")).unwrap();
    let value: Value = serde_json::from_str(&raw).unwrap();
    validate_with_schema("pmsp/v1/manifest.schema.json", &value)
        .unwrap_or_else(|e| panic!("theme-aurora manifest must pass host schema: {e}"));
    let prepared = prepare_manifest(&aurora, &host)
        .unwrap_or_else(|e| panic!("theme-aurora loader validation failed: {e}"));
    assert_eq!(prepared.manifest.id, "pm.example.theme.aurora");
    let contributions = prepared.manifest.contributions.as_ref().expect("contributions");
    assert_eq!(contributions.themes.len(), 1);
    assert_eq!(contributions.themes[0].id, "aurora");
    assert_eq!(contributions.themes[0].extends, "cyberpunk-2077");
    personal_manager_lib::testing_facade::application::plugins::validate_manifest_extensions(
        &prepared.manifest,
        &aurora,
    )
    .unwrap_or_else(|e| panic!("theme-aurora host extension validation failed: {e}"));
}

#[test]
fn external_plugin_examples_register_offline_and_project_sidebar_and_theme() {
    let repo = plugins_repo_root();
    let db = Arc::new(Database::open_in_memory().unwrap());
    let declarative_dir = repo.join("examples").join("declarative-hello");
    let aurora_dir = repo.join("examples").join("theme-aurora");

    // Registering references the external package directories in place: no
    // host source changes and no network access are involved.
    let hello = RegistrationService::new(&db)
        .register(RegisterRequest::new(&declarative_dir).with_trust_confirmed(true))
        .unwrap_or_else(|e| panic!("offline plugin registration failed: {e:?}"));
    assert_eq!(hello.kind, personal_manager_lib::testing_facade::protocol::event_parser::ScriptKind::Plugin);
    assert!(hello.trusted && hello.available);
    assert_eq!(hello.manifest_id, "pm.example.declarative.hello");
    let canonical = std::fs::canonicalize(&declarative_dir).unwrap();
    let canonical_text = canonical.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    assert_eq!(hello.path.replace('/', "\\"), canonical_text.replace('/', "\\"));

    let host = PluginHostService::new(&db);
    let detail = host.package_detail(&hello.id).unwrap();
    assert_eq!(detail.action_ids, vec!["render".to_string()]);
    assert_eq!(detail.declared_permissions, vec!["actions".to_string()]);
    assert_eq!(detail.contributions.sidebar_pages.len(), 1);
    let page = &detail.contributions.sidebar_pages[0];
    assert_eq!(page.id, "hello");
    assert_eq!(page.renderer.as_deref(), Some("declarative"));
    assert_eq!(page.action_id.as_deref(), Some("render"));

    let models = ReadModels::new(db.clone());
    let navigation = models.shell_navigation().unwrap();
    let entry = navigation
        .plugin_sidebar_entries
        .iter()
        .find(|entry| entry.registration_id == hello.id)
        .expect("registered plugin sidebar page must be projected");
    assert_eq!(entry.view_id, "hello");
    assert_eq!(entry.title, "声明式面板");
    assert_eq!(entry.icon.as_deref(), Some("sparkles"));
    assert_eq!(entry.order, Some(10));
    assert!(entry.available);

    let aurora = RegistrationService::new(&db)
        .register(RegisterRequest::new(&aurora_dir).with_trust_confirmed(true))
        .unwrap_or_else(|e| panic!("offline theme plugin registration failed: {e:?}"));
    assert_eq!(aurora.kind, personal_manager_lib::testing_facade::protocol::event_parser::ScriptKind::Plugin);
    let detail = host.package_detail(&aurora.id).unwrap();
    assert_eq!(detail.declared_permissions, Vec::<String>::new());
    assert_eq!(detail.themes.len(), 1);
    let theme = &detail.themes[0];
    assert_eq!(theme.id, "aurora");
    assert_eq!(theme.appearance, "dark");
    assert_eq!(theme.extends, "cyberpunk-2077");
    assert!(theme.enabled);
    assert!(
        !theme.diagnostics.contrast.is_empty(),
        "host must run WCAG contrast diagnostics on plugin themes"
    );
    assert!(
        !theme.diagnostics.warnings.iter().any(|warning| warning.contains("cannot read")),
        "theme file must be readable from the external package: {:?}",
        theme.diagnostics.warnings
    );

    let catalog = host.theme_catalog().unwrap();
    assert!(catalog.themes.iter().any(|entry| entry.id == "cyberpunk-2077"));
    assert!(catalog.themes.iter().any(|entry| entry.id == "notion-linear"));
    let plugin_theme = catalog
        .themes
        .iter()
        .find(|entry| entry.id == "plugin:pm.example.theme.aurora:aurora")
        .expect("registered plugin theme must join the catalog");
    assert_eq!(
        plugin_theme.tokens.get("--bg-canvas").map(String::as_str),
        Some("#0B1020")
    );
}

#[test]
fn host_core_surfaces_are_not_plugin_override_slots() {
    let slots: Vec<&str> = PluginSlotKind::all().iter().map(|kind| kind.as_str()).collect();
    assert_eq!(
        slots,
        vec!["sidebarPages", "dashboardWidgets", "detailTabs", "detailActions", "themes"]
    );
    for core in ["settings", "permissions", "audit", "stop", "logs", "gateway"] {
        assert!(!slots.contains(&core), "core surface `{core}` must not be a plugin slot");
    }
}

// ---------------------------------------------------------------------------
// doc/01 §12.4 #1 legacy task, negotiation gates, optional UI
// ---------------------------------------------------------------------------

#[test]
fn legacy_task_runs_and_forced_negotiation_blocks_while_optional_ui_only_degrades() {
    let host = HostSupport::v1_3_default();
    let host_without_ui = host.clone().without_capability("ui.blocks");

    // 1. Legacy structure-1 manifest with no inputs still runs on the host.
    let legacy_pkg = TempDir::new("legacy-task");
    write_package(
        &legacy_pkg,
        &task_manifest("pm.acceptance.legacy", 1, "1.0", false),
        &[],
    );
    let prepared =
        prepare_manifest(legacy_pkg.path(), &host).expect("legacy manifest must negotiate on v1.3 host");
    assert!(prepared.manifest.inputs.is_none());

    let mut optional_ui_manifest = task_manifest("pm.acceptance.optional-ui", 2, "1.2", false);
    optional_ui_manifest["optionalCapabilities"] = json!(["ui.blocks@1.0"]);
    let optional_pkg = TempDir::new("optional-ui-task");
    write_package(&optional_pkg, &optional_ui_manifest, &[]);
    let prepared = prepare_manifest(optional_pkg.path(), &host_without_ui)
        .expect("missing optional UI capability must not block manifest negotiation");
    assert!(
        prepared.negotiated.missing_optional.iter().any(|cap| cap == "ui.blocks@1.0"),
        "missing optional UI must be reported: {:?}",
        prepared.negotiated.missing_optional
    );

    // 2. Forced packages fail on an old host, a too-low negotiated Core, or a
    //    missing required capability.
    let too_new = TempDir::new("too-new-task");
    let mut forced = task_manifest("pm.acceptance.too-new", 2, "1.2", false);
    forced["minProtocolVersion"] = json!("1.1");
    write_package(&too_new, &forced, &[]);
    let old_host = HostSupport::new(ProtocolVersion::new(1, 0));
    let error = prepare_manifest(too_new.path(), &old_host).unwrap_err();
    assert_eq!(error.code, ManifestErrorCode::IncompatibleProtocol);

    let min_version = TempDir::new("min-version-task");
    let mut forced = task_manifest("pm.acceptance.min-version", 2, "1.3", false);
    forced["minProtocolVersion"] = json!("1.3");
    write_package(&min_version, &forced, &[]);
    let host_1_2 = HostSupport::v1_3_default();
    let host_1_2 = HostSupport {
        core: ProtocolVersion::new(1, 2),
        capabilities: host_1_2.capabilities,
    };
    let error = prepare_manifest(min_version.path(), &host_1_2).unwrap_err();
    assert_eq!(error.code, ManifestErrorCode::IncompatibleProtocol);

    let missing_cap = TempDir::new("missing-cap-task");
    let mut forced = task_manifest("pm.acceptance.missing-cap", 2, "1.2", false);
    forced["requiredCapabilities"] = json!(["ai.gateway@1.0"]);
    write_package(&missing_cap, &forced, &[]);
    let host_without_ai = host.clone().without_capability("ai.gateway");
    let error = prepare_manifest(missing_cap.path(), &host_without_ai).unwrap_err();
    assert_eq!(error.code, ManifestErrorCode::MissingCapability);
    assert!(error.missing.iter().any(|cap| cap == "ai.gateway@1.0"));

    let old_structure = TempDir::new("old-structure-task");
    let mut bad_structure = task_manifest("pm.acceptance.bad-structure", 3, "1.2", false);
    bad_structure["manifestVersion"] = json!(3);
    write_package(&old_structure, &bad_structure, &[]);
    let error = prepare_manifest(old_structure.path(), &host).unwrap_err();
    assert_eq!(error.code, ManifestErrorCode::InvalidManifest);

    // 3. Both the legacy task and the optional-UI task still complete a full
    //    local run with closed gateways.
    let db = Arc::new(Database::open_in_memory().unwrap());
    let data_dir = TempDir::new("acceptance-task-data");
    let legacy_id = register_task(&db, legacy_pkg.path(), TaskPolicy::default());
    let optional_id = RegistrationService::with_host(&db, host_without_ui.clone())
        .register(
            RegisterRequest::new(optional_pkg.path())
                .with_trust_confirmed(true)
                .with_task_policy(TaskPolicy::default()),
        )
        .unwrap()
        .id;

    let executor = Arc::new(ImmediateExecutor::new());
    let mut components = TaskComponents::new()
        .with_authorizer(Arc::new(AllowAllAuthorizer))
        .with_executor(executor.clone());
    components.host = host_without_ui.clone();
    let service = TaskService::with_components(
        db.clone(),
        data_dir.path(),
        Arc::new(RequestKeyStore::dpapi(data_dir.path().join("request_dedup.key"))),
        components,
    );

    for registration_id in [&legacy_id, &optional_id] {
        let receipt = service
            .submit(SubmitRequest::new(registration_id, Principal::user("alice")))
            .unwrap();
        assert_eq!(receipt.outcome, RequestOutcome::Started);
        let snapshot = wait_terminal(&service, receipt.execution_id.as_deref().unwrap());
        assert_eq!(snapshot.status, ExecutionState::Succeeded);
        assert_eq!(snapshot.attempt, 1);
    }
    let jobs = executor.jobs();
    assert_eq!(jobs.len(), 2);
    let contexts: Vec<Value> = jobs
        .iter()
        .map(|job| serde_json::from_str(&job.context_json).unwrap())
        .collect();
    let legacy_ctx = contexts
        .iter()
        .find(|ctx| ctx["packageId"] == "pm.acceptance.legacy")
        .expect("legacy task context");
    assert_eq!(legacy_ctx["protocolVersion"], "1.0");
    assert!(legacy_ctx.get("inputs").is_none());
    let optional_ctx = contexts
        .iter()
        .find(|ctx| ctx["packageId"] == "pm.acceptance.optional-ui")
        .expect("optional-ui task context");
    assert_eq!(optional_ctx["protocolVersion"], "1.2");
    assert!(jobs
        .iter()
        .all(|job| !job.environment.keys().any(|key| key.starts_with("PM_AI_"))));
    assert_eq!(table_count(&db, "executions"), 2);
}

// ---------------------------------------------------------------------------
// doc/01 §12.4 #4 shared service degradation, control ACL and re-registration
// ---------------------------------------------------------------------------

#[test]
fn shared_service_binding_degrades_per_plugin_scopes_control_and_rebinds_cleanly() {
    let db = Arc::new(Database::open_in_memory().unwrap());
    let data_dir = TempDir::new("acceptance-service-data");
    let service_pkg = TempDir::new("acceptance-service-pkg");
    write_package(&service_pkg, &service_manifest("pm.acceptance.media-service", "1.5.0"), &[]);
    let service = register_service(&db, service_pkg.path());

    let plugin_a_pkg = TempDir::new("acceptance-plugin-a");
    write_package(
        &plugin_a_pkg,
        &plugin_manifest("pm.acceptance.plugin-a", "1.0.0", "2.0.0"),
        &[],
    );
    let plugin_a = register_plugin(&db, plugin_a_pkg.path());

    let plugin_b_pkg = TempDir::new("acceptance-plugin-b");
    write_package(
        &plugin_b_pkg,
        &plugin_manifest("pm.acceptance.plugin-b", "1.0.0", "1.6.0"),
        &[],
    );
    let plugin_b = register_plugin(&db, plugin_b_pkg.path());

    let host = PluginHostService::new(&db);
    assert_eq!(
        host.service_dependency_view(&plugin_a, "pm.acceptance.media-service", None)
            .unwrap()
            .state,
        ServiceDependencyState::Unbound
    );

    let bound_a = host.bind_service(&plugin_a, &service).unwrap();
    assert_eq!(bound_a.state, ServiceDependencyState::Stopped);
    assert!(!bound_a.shared);
    let bound_b = host.bind_service(&plugin_b, &service).unwrap();
    assert!(bound_b.shared);
    assert_eq!(bound_b.other_plugin_registration_ids, vec![plugin_a.clone()]);
    let bound_a = host
        .service_dependency_view(&plugin_a, "pm.acceptance.media-service", None)
        .unwrap();
    assert!(bound_a.shared);
    assert_eq!(bound_a.other_plugin_registration_ids, vec![plugin_b.clone()]);

    // Late-ready and session replacement project honestly from persisted
    // session state without requiring a live supervisor in this process.
    let service_def_id = db
        .read_json(
            "SELECT id FROM service_definitions WHERE registration_id = ?1",
            &[&service],
        )
        .unwrap()[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let now = "2026-01-01T00:00:00.000Z";
    db.with_write_txn(|tx| {
        tx.execute(
            "INSERT INTO service_sessions
                 (id, service_id, trigger_type, state, pid, started_at, created_at, updated_at)
             VALUES ('sess-1', ?1, 'plugin', 'running_not_ready', 4001, ?2, ?2, ?2)",
            rusqlite::params![service_def_id, now],
        )?;
        Ok(())
    })
    .unwrap();
    let view = host
        .service_dependency_view(&plugin_a, "pm.acceptance.media-service", None)
        .unwrap();
    assert_eq!(view.state, ServiceDependencyState::RunningNotReady);
    assert_eq!(view.session_id.as_deref(), Some("sess-1"));
    db.with_write_txn(|tx| {
        tx.execute(
            "UPDATE service_sessions SET state = 'ready' WHERE id = 'sess-1'",
            [],
        )?;
        tx.execute(
            "INSERT INTO service_sessions
                 (id, service_id, trigger_type, state, pid, started_at, created_at, updated_at)
             VALUES ('sess-2', ?1, 'plugin', 'ready', 4002, ?2, ?2, ?2)",
            rusqlite::params![service_def_id, "2026-01-01T00:00:05.000Z"],
        )?;
        Ok(())
    })
    .unwrap();
    let view = host
        .service_dependency_view(&plugin_a, "pm.acceptance.media-service", None)
        .unwrap();
    assert_eq!(view.state, ServiceDependencyState::Ready);
    assert_eq!(view.session_id.as_deref(), Some("sess-2"));

    // Version bump within plugin B's exclusive max downgrades only B.
    db.with_write_txn(|tx| {
        tx.execute(
            "UPDATE registered_scripts SET version = '1.7.0' WHERE id = ?1",
            rusqlite::params![service],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        host.service_dependency_view(&plugin_a, "pm.acceptance.media-service", None)
            .unwrap()
            .state,
        ServiceDependencyState::Ready
    );
    assert_eq!(
        host.service_dependency_view(&plugin_b, "pm.acceptance.media-service", None)
            .unwrap()
            .state,
        ServiceDependencyState::Incompatible
    );

    // Real services are still registered: plugin control is ACL-gated, a
    // shared stop/restart needs host confirmation, and trigger-only cannot
    // restart.
    let services = ServiceService::new(
        db.clone(),
        data_dir.path(),
        ServiceComponents::new(),
    );
    assert_eq!(
        host.control_bound_service(
            &services,
            &plugin_a,
            &service,
            BoundServiceAction::Start,
            false,
        )
        .unwrap_err()
        .code,
        PluginErrorCode::PermissionDenied
    );
    db.with_write_txn(|tx| {
        tx.execute(
            "INSERT INTO caller_script_permissions
                 (principal_type, principal_id, registration_id, can_read, can_trigger,
                  can_stop, created_at, updated_at)
             VALUES ('plugin', ?1, ?2, 0, 1, 1, ?3, ?3)",
            rusqlite::params![plugin_a, service, now],
        )?;
        Ok(())
    })
    .unwrap();
    let error = host
        .control_bound_service(
            &services,
            &plugin_a,
            &service,
            BoundServiceAction::Stop,
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, PluginErrorCode::SharedServiceConfirmationRequired);
    assert_eq!(
        error.detail.as_ref().unwrap()["otherPluginRegistrationIds"],
        json!([plugin_b])
    );
    db.with_write_txn(|tx| {
        tx.execute(
            "UPDATE caller_script_permissions SET can_stop = 0
             WHERE principal_type = 'plugin' AND principal_id = ?1",
            rusqlite::params![plugin_a],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        host.control_bound_service(
            &services,
            &plugin_a,
            &service,
            BoundServiceAction::Restart,
            true,
        )
        .unwrap_err()
        .code,
        PluginErrorCode::PermissionDenied
    );
    assert_eq!(
        host.control_bound_service(
            &services,
            &plugin_b,
            &service,
            BoundServiceAction::Start,
            false,
        )
        .unwrap_err()
        .code,
        PluginErrorCode::ServiceVersionIncompatible
    );

    // Archiving/closing a plugin removes only its binding; the shared service
    // registration stays live for the remaining plugin.
    RegistrationService::new(&db).archive(&plugin_a).unwrap();
    assert!(db
        .read_json(
            "SELECT removed_at FROM registered_scripts WHERE id = ?1",
            &[&service],
        )
        .unwrap()[0]["removed_at"]
        .is_null());
    let remaining = host
        .service_dependency_view(&plugin_b, "pm.acceptance.media-service", None)
        .unwrap();
    assert_eq!(remaining.state, ServiceDependencyState::Incompatible);
    assert!(!remaining.shared);
    assert!(remaining.other_plugin_registration_ids.is_empty());

    // Re-registering a service yields a new registration UUID; the old ACL
    // grant does not carry over to the new registration.
    let rebind_pkg = TempDir::new("acceptance-rebind-service");
    write_package(&rebind_pkg, &service_manifest("pm.acceptance.rebind-service", "1.0.0"), &[]);
    let rebind_manifest_id = "pm.acceptance.rebind-service";
    let mut rebind_plugin_manifest = plugin_manifest("pm.acceptance.rebind-plugin", "1.0.0", "2.0.0");
    rebind_plugin_manifest["serviceDependencies"][0]["manifestId"] = json!(rebind_manifest_id);
    let rebind_plugin_pkg = TempDir::new("acceptance-rebind-plugin");
    write_package(&rebind_plugin_pkg, &rebind_plugin_manifest, &[]);
    let rebind_plugin = register_plugin(&db, rebind_plugin_pkg.path());
    let old_service = register_service(&db, rebind_pkg.path());
    host.bind_service(&rebind_plugin, &old_service).unwrap();
    db.with_write_txn(|tx| {
        tx.execute(
            "INSERT INTO caller_script_permissions
                 (principal_type, principal_id, registration_id, can_read, can_trigger,
                  can_stop, created_at, updated_at)
             VALUES ('plugin', ?1, ?2, 1, 1, 1, ?3, ?3)",
            rusqlite::params![rebind_plugin, old_service, now],
        )?;
        Ok(())
    })
    .unwrap();
    RegistrationService::new(&db).archive(&old_service).unwrap();
    let new_service = register_service(&db, rebind_pkg.path());
    assert_ne!(old_service, new_service);
    let bound = host.bind_service(&rebind_plugin, &new_service).unwrap();
    assert_eq!(bound.state, ServiceDependencyState::Stopped);
    assert_eq!(
        host.control_bound_service(
            &services,
            &rebind_plugin,
            &new_service,
            BoundServiceAction::Start,
            false,
        )
        .unwrap_err()
        .code,
        PluginErrorCode::PermissionDenied,
        "old service authorization must not apply to the re-registered UUID"
    );
}

// ---------------------------------------------------------------------------
// doc/01 §12.4 #2 queue replacement, idempotency and restart recovery
// ---------------------------------------------------------------------------

#[test]
fn queue_replacement_idempotency_and_cancel_scope_end_to_end() {
    let db = Arc::new(Database::open_in_memory().unwrap());
    let data_dir = TempDir::new("acceptance-queue-data");
    let pkg = TempDir::new("acceptance-queue-task");
    write_package(
        &pkg,
        &task_manifest("pm.acceptance.queue", 1, "1.1", true),
        &[],
    );
    let policy = TaskPolicy {
        max_retries: 0,
        retry_interval_seconds: 30,
        stop_grace_seconds: 10,
        overlap_policy: OverlapPolicy::QueueOne,
        max_parallel_executions: 4,
        ..TaskPolicy::default()
    };
    let registration = register_task(&db, pkg.path(), policy);
    let executor = Arc::new(GateExecutor::new());
    let service = service_for(
        db.clone(),
        data_dir.path(),
        Arc::new(AllowAllAuthorizer),
        executor.clone(),
    );
    let alice = Principal::user("alice");

    // Idempotency: equivalent inputs in a different insertion order replay
    // the original receipt without starting another run; different inputs
    // conflict.
    let mut inputs_a = Map::new();
    inputs_a.insert("name".to_string(), json!("alpha"));
    inputs_a.insert("count".to_string(), json!(3));
    let first = service
        .submit(
            SubmitRequest::new(&registration, alice.clone())
                .with_inputs(inputs_a)
                .with_idempotency_key("acceptance-key"),
        )
        .unwrap();
    assert_eq!(first.outcome, RequestOutcome::Started);
    let first_exec = first.execution_id.clone().unwrap();
    executor.wait_started(1);

    let mut inputs_b = Map::new();
    inputs_b.insert("count".to_string(), json!(3));
    inputs_b.insert("name".to_string(), json!("alpha"));
    let replay = service
        .submit(
            SubmitRequest::new(&registration, alice.clone())
                .with_inputs(inputs_b)
                .with_idempotency_key("acceptance-key"),
        )
        .unwrap();
    assert_eq!(replay, first);
    assert_eq!(table_count(&db, "task_requests"), 1);
    assert_eq!(executor.calls(), 1);

    let conflict = service
        .submit(
            SubmitRequest::new(&registration, alice.clone())
                .with_input("name", json!("different"))
                .with_idempotency_key("acceptance-key"),
        )
        .unwrap_err();
    assert_eq!(conflict.code, personal_manager_lib::testing_facade::application::task_service::TaskErrorCode::Conflict);
    assert_eq!(table_count(&db, "task_requests"), 1);
    assert_eq!(executor.calls(), 1);

    // A queued request is replaced by the next queued request; A only ever
    // sees its own replaced outcome, and cancelling A does not touch B.
    let queued_a = service
        .submit(
            SubmitRequest::new(&registration, alice.clone())
                .with_input("name", json!("request-a")),
        )
        .unwrap();
    assert_eq!(queued_a.outcome, RequestOutcome::Queued);
    let queued_b = service
        .submit(
            SubmitRequest::new(&registration, alice.clone())
                .with_input("name", json!("request-b")),
        )
        .unwrap();
    assert_eq!(queued_b.outcome, RequestOutcome::Queued);
    let view_a = service.get_request(&queued_a.request_id).unwrap().unwrap();
    assert_eq!(view_a.status, RequestStatus::Replaced);
    assert_eq!(view_a.reason, None);
    assert_eq!(view_a.execution_id, None);
    let view_b = service.get_request(&queued_b.request_id).unwrap().unwrap();
    assert_eq!(view_b.status, RequestStatus::Queued);
    let cancel_a = service.cancel_request(&queued_a.request_id).unwrap_err();
    assert_eq!(
        cancel_a.code,
        personal_manager_lib::testing_facade::application::task_service::TaskErrorCode::Conflict
    );
    assert_eq!(
        service.get_request(&queued_b.request_id).unwrap().unwrap().status,
        RequestStatus::Queued
    );
    assert_eq!(
        service.get_execution(&first_exec).unwrap().unwrap().status,
        ExecutionState::Running
    );

    // When the active execution ends, B dequeues with its frozen inputs.
    executor.release(&first_exec, ExecutorOutcome::Exited { exit_code: 0 });
    let first_done = wait_terminal(&service, &first_exec);
    assert_eq!(first_done.status, ExecutionState::Succeeded);
    let started_b = wait_for(Duration::from_secs(10), || {
        let view = service.get_request(&queued_b.request_id).unwrap();
        view.filter(|view| view.status == RequestStatus::Started && view.execution_id.is_some())
    });
    let second_exec = started_b.execution_id.clone().unwrap();
    executor.wait_started(2);
    let jobs = executor.jobs();
    assert!(jobs[1].context_json.contains("request-b"));
    assert_eq!(
        service.get_request(&queued_a.request_id).unwrap().unwrap().status,
        RequestStatus::Replaced
    );

    // Cancelling B's execution only affects B.
    service.stop_execution(&second_exec).unwrap();
    let second_done = wait_terminal(&service, &second_exec);
    assert_eq!(second_done.status, ExecutionState::Cancelled);
    assert_eq!(second_done.failure_reason(), Some(FailureReason::UserCancelled));
    assert_eq!(executor.calls(), 2);
    assert_eq!(table_count(&db, "task_requests"), 3);
    assert_eq!(table_count(&db, "executions"), 2);
    assert_eq!(
        service.get_request(&queued_a.request_id).unwrap().unwrap().status,
        RequestStatus::Replaced
    );

    // Replaying the original idempotency key after later queue activity still
    // returns the original receipt and never starts another attempt.
    let late_replay = service
        .submit(
            SubmitRequest::new(&registration, alice)
                .with_input("count", json!(3))
                .with_input("name", json!("alpha"))
                .with_idempotency_key("acceptance-key"),
        )
        .unwrap();
    assert_eq!(late_replay, first);
    assert_eq!(table_count(&db, "task_requests"), 3);
    assert_eq!(executor.calls(), 2);
}

#[test]
fn revocation_cancels_queued_request_while_host_can_still_stop_running_execution() {
    let db = Arc::new(Database::open_in_memory().unwrap());
    let data_dir = TempDir::new("acceptance-revoke-data");
    let pkg = TempDir::new("acceptance-revoke-task");
    write_package(&pkg, &task_manifest("pm.acceptance.revoke", 1, "1.0", false), &[]);
    let other_pkg = TempDir::new("acceptance-revoke-other");
    write_package(
        &other_pkg,
        &task_manifest("pm.acceptance.revoke-other", 1, "1.0", false),
        &[],
    );
    let policy = TaskPolicy {
        overlap_policy: OverlapPolicy::QueueOne,
        ..TaskPolicy::default()
    };
    let registration = register_task(&db, pkg.path(), policy.clone());
    let other_registration = register_task(&db, other_pkg.path(), policy);
    let executor = Arc::new(GateExecutor::new());
    let authorizer = Arc::new(SwitchAuthorizer::new());
    let service = service_for(
        db.clone(),
        data_dir.path(),
        authorizer.clone(),
        executor.clone(),
    );
    let alice = Principal::user("alice");

    let running = service
        .submit(SubmitRequest::new(&registration, alice.clone()))
        .unwrap();
    let running_exec = running.execution_id.clone().unwrap();
    executor.wait_started(1);
    let running_other = service
        .submit(SubmitRequest::new(&other_registration, alice.clone()))
        .unwrap();
    let other_exec = running_other.execution_id.clone().unwrap();
    executor.wait_started(2);
    let queued = service
        .submit(SubmitRequest::new(&registration, alice.clone()))
        .unwrap();
    assert_eq!(queued.outcome, RequestOutcome::Queued);

    // Revoke authorization while one request is queued and one execution is
    // already running.
    authorizer.revoke();

    // Host stop remains available for an already-running independent task.
    service.stop_execution(&other_exec).unwrap();
    let stopped = wait_terminal(&service, &other_exec);
    assert_eq!(stopped.status, ExecutionState::Cancelled);
    assert_eq!(stopped.failure_reason(), Some(FailureReason::UserCancelled));

    // When the active execution ends, the queued request must not start under
    // the revoked authorization; it is cancelled with authorization_changed.
    executor.release(&running_exec, ExecutorOutcome::Exited { exit_code: 0 });
    let finished = wait_terminal(&service, &running_exec);
    assert_eq!(finished.status, ExecutionState::Succeeded);
    let cancelled = wait_request_terminal(&service, &queued.request_id);
    assert_eq!(cancelled.status, RequestStatus::Cancelled);
    assert_eq!(cancelled.reason, Some(RequestReason::AuthorizationChanged));
    assert_eq!(cancelled.execution_id, None);
    assert_eq!(executor.calls(), 2);
    assert_eq!(table_count(&db, "executions"), 2);
}

#[test]
fn restart_recovers_interrupted_execution_without_rerunning() {
    let root = TempDir::new("acceptance-restart");
    let data_dir = root.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let package = TempDir::new("acceptance-restart-pkg");
    write_package(
        &package,
        &task_manifest("pm.acceptance.restart", 1, "1.0", false),
        &[],
    );

    let task_definition_id;
    {
        let db = Database::open_file(&data_dir.join("app.db")).unwrap();
        let registration = register_task(&db, package.path(), TaskPolicy::default());
        task_definition_id = db
            .read_json(
                "SELECT id FROM task_definitions WHERE registration_id = ?1",
                &[&registration],
            )
            .unwrap()[0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let now = "2026-01-01T00:00:00.000Z";
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO task_requests
                     (id, registration_id, trigger_type, principal_type, principal_id,
                      package_generation, scheduled_at, inputs_digest, outcome, status,
                      reason, execution_id, created_at, updated_at)
                 VALUES ('req-queued', ?1, 'manual', 'user', 'alice', 1, NULL, NULL,
                         'queued', 'queued', NULL, NULL, ?2, ?2)",
                rusqlite::params![registration, now],
            )?;
            tx.execute(
                "INSERT INTO task_requests
                     (id, registration_id, trigger_type, principal_type, principal_id,
                      package_generation, scheduled_at, inputs_digest, outcome, status,
                      reason, execution_id, created_at, updated_at)
                 VALUES ('req-run', ?1, 'manual', 'user', 'alice', 1, NULL, NULL,
                         'started', 'started', NULL, NULL, ?2, ?2)",
                rusqlite::params![registration, now],
            )?;
            tx.execute(
                "INSERT INTO executions
                     (id, task_id, request_id, state, attempt_count, started_at,
                      finished_at, next_retry_at, exit_code, failure_reason, summary,
                      created_at, updated_at)
                 VALUES ('exec-run', ?1, 'req-run', 'running', 1, ?2, NULL, NULL,
                         NULL, NULL, NULL, ?2, ?2)",
                rusqlite::params![task_definition_id, now],
            )?;
            tx.execute(
                "UPDATE task_requests SET execution_id = 'exec-run' WHERE id = 'req-run'",
                [],
            )?;
            tx.execute(
                "INSERT INTO attempts
                     (id, execution_id, attempt_no, state, exit_code, failure_reason,
                      started_at, finished_at, log_path, summary, created_at, updated_at)
                 VALUES ('attempt-1', 'exec-run', 1, 'running', NULL, NULL, ?1,
                         NULL, NULL, NULL, ?1, ?1)",
                rusqlite::params![now],
            )?;
            Ok(())
        })
        .unwrap();
    }
    for run in ["exec-run", "orphan"] {
        let dir = data_dir.join("runs").join(run);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("context.json"), b"secret-context").unwrap();
    }

    let config = LifecycleConfig::new(&data_dir)
        .with_scheduler_auto_tick(false)
        .with_activation_auto_poll(false);
    let components = LifecycleComponents::production(&data_dir)
        .with_notification_sink(Arc::new(NoopSink));
    let lifecycle = match Lifecycle::start(config, components, None).unwrap() {
        StartupOutcome::Started(lifecycle) => lifecycle,
        StartupOutcome::AlreadyRunning { .. } => panic!("isolated data dir must start primary"),
    };
    let report = lifecycle.startup_report();
    assert_eq!(report.repaired_executions, 1);
    assert_eq!(report.repaired_attempts, 1);
    assert_eq!(report.cancelled_queued_requests, 1);
    assert_eq!(report.scrubbed_runs, 2);
    assert!(report.revalidation.failed.is_empty());
    assert_eq!(report.auto_started_services.len(), 0);

    let service = lifecycle.task_service();
    let execution = service.get_execution("exec-run").unwrap().expect("execution row");
    assert_eq!(execution.status, ExecutionState::Interrupted);
    assert_eq!(execution.failure_reason(), Some(FailureReason::ClientInterrupted));
    let queued = service.get_request("req-queued").unwrap().expect("queued request");
    assert_eq!(queued.status, RequestStatus::Cancelled);
    assert_eq!(queued.reason, Some(RequestReason::Recovery));

    let db = lifecycle.database();
    assert_eq!(table_count(&db, "executions"), 1, "restart must not rerun the task");
    assert_eq!(table_count(&db, "attempts"), 1, "restart must not create a new attempt");
    assert!(!data_dir.join("runs").join("exec-run").exists());
    assert!(!data_dir.join("runs").join("orphan").exists());
    lifecycle.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// doc/01 §12.3 #3 / §12.4 #5 revocation primitives
// ---------------------------------------------------------------------------

#[test]
fn media_tokens_and_plugin_action_permissions_revoke_immediately() {
    // Media token store: revoking a registration invalidates its tokens at once.
    let store = MediaTokenStore::new();
    let spec = |registration: &str, name: &str| MediaTokenSpec {
        registration_id: registration.to_string(),
        path: PathBuf::from(format!(r"C:\media\{name}.png")),
        kind: MediaKind::Png,
        size_bytes: 8,
        identity: MediaFileIdentity {
            size_bytes: 8,
            modified_nanos: 1,
            created_nanos: 1,
        },
    };
    let a = store.issue(spec("reg-a", "a"));
    let a_other = store.issue(spec("reg-a", "a2"));
    let b = store.issue(spec("reg-b", "b"));
    assert!(store.lookup(&a.token, "reg-a").is_ok());
    assert!(store.revoke_token(&a.token));
    assert_eq!(store.lookup(&a.token, "reg-a").unwrap_err(), MediaTokenError::Unknown);
    assert!(store.lookup(&a_other.token, "reg-a").is_ok());
    assert_eq!(store.revoke_registration("reg-a"), 1);
    assert_eq!(store.lookup(&a_other.token, "reg-a").unwrap_err(), MediaTokenError::Unknown);
    // Cross-registration use is rejected even for a live token.
    assert_eq!(store.lookup(&b.token, "reg-a").unwrap_err(), MediaTokenError::WrongRegistration);

    // Removing the `actions` permission blocks new plugin actions immediately.
    let db = Arc::new(Database::open_in_memory().unwrap());
    let data_dir = TempDir::new("acceptance-revoke-plugin-data");
    let plugin_pkg = TempDir::new("acceptance-revoke-plugin-pkg");
    let manifest = json!({
        "manifestVersion": 1,
        "protocolVersion": "1.2",
        "id": "pm.acceptance.action-revoke",
        "name": "Acceptance Action Revoke",
        "version": "1.0.0",
        "kind": "plugin",
        "permissions": ["actions", "media.read"],
        "actions": [{
            "id": "act",
            "label": "Act",
            "executable": "./run.exe",
            "args": [],
            "workingDirectory": ".",
            "timeoutSeconds": 30
        }],
        "contributions": {
            "sidebarPages": [{
                "id": "main",
                "title": "Main",
                "renderer": "declarative",
                "actionId": "act"
            }]
        }
    });
    write_package(&plugin_pkg, &manifest, &[]);
    let plugin = register_plugin(&db, plugin_pkg.path());
    let host = PluginHostService::new(&db);
    let manager = PluginActionManager::new(db.clone(), data_dir.path().to_path_buf());

    let updated = host
        .set_permissions(&plugin, &["media.read".to_string()], false)
        .unwrap();
    assert_eq!(updated.permissions, vec!["media.read".to_string()]);
    let error = manager
        .start(StartPluginActionRequest::new(&plugin, "act", "sidebarPage:main"))
        .unwrap_err();
    assert_eq!(error.code, PluginErrorCode::PermissionRequired);
    assert_eq!(
        db.read_json("SELECT COUNT(*) AS n FROM plugin_action_runs", &[]).unwrap()[0]["n"]
            .as_i64(),
        Some(0),
        "denied action must not leave a run row"
    );
}
