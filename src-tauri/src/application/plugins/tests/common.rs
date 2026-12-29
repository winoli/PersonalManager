use crate::application::ai_gateway::{AiGateway, GatewaySettings, ScriptAiPolicy};
use crate::application::plugins::*;
use crate::application::registration_service::{
    RegisterRequest, RegistrationService, ServicePolicy,
};
use crate::infrastructure::channels::{HttpRequest, HttpResponse, HttpTransport, TransportError};
use crate::infrastructure::db::Database;
use crate::platform::windows::credentials::{CredentialError, SecretProtector};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) struct TempPackage {
    pub(super) root: PathBuf,
}

impl TempPackage {
    pub(super) fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!("pm-plugin-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    pub(super) fn write_manifest(&self, manifest: &Value) {
        fs::write(
            self.root.join("manifest.json"),
            serde_json::to_string_pretty(manifest).unwrap(),
        )
        .unwrap();
    }

    pub(super) fn write_file(&self, relative: &str, contents: &str) {
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }
}

impl Drop for TempPackage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub(super) fn task_manifest(id: &str, version: &str) -> Value {
    json!({
        "manifestVersion": 1,
        "protocolVersion": "1.0",
        "id": id,
        "name": format!("Task {id}"),
        "version": version,
        "kind": "task",
        "entry": {
            "executable": "./run.exe",
            "args": [],
            "workingDirectory": "."
        }
    })
}

pub(super) fn service_manifest(id: &str, version: &str) -> Value {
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

pub(super) fn base_plugin_manifest(id: &str, version: &str) -> Value {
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
            "args": ["--act"],
            "workingDirectory": ".",
            "timeoutSeconds": 30
        }],
        "contributions": {
            "uiRoot": "ui",
            "sidebarPages": [
                {"id": "main", "title": "Main", "icon": "sparkles",
                 "renderer": "declarative", "actionId": "act", "order": 5},
                {"id": "second", "title": "Second", "renderer": "declarative",
                 "actionId": "act", "order": 9}
            ],
            "dashboardWidgets": [
                {"id": "stats", "title": "Stats", "size": "sm",
                 "renderer": "declarative", "actionId": "act", "refreshSeconds": 60},
                {"id": "recent", "title": "Recent", "size": "md",
                 "renderer": "declarative", "actionId": "act"}
            ],
            "detailTabs": [
                {"id": "ext-tab", "title": "Extension", "renderer": "declarative",
                 "actionId": "act",
                 "target": {"manifestIds": ["home.example.task"]}}
            ],
            "detailActions": [
                {"id": "ext-action", "label": "Analyze", "kind": "invoke_action",
                 "actionId": "act", "target": {"kinds": ["task"]}}
            ]
        }
    })
}

pub(super) fn plugin_package(id: &str, _version: &str, manifest: &Value) -> TempPackage {
    let pkg = TempPackage::new(id);
    pkg.write_manifest(manifest);
    pkg.write_file("run.exe", "");
    pkg
}

pub(super) fn register(
    db: &Database,
    package: &TempPackage,
) -> crate::application::registration_service::RegistrationRecord {
    RegistrationService::new(db)
        .register(RegisterRequest::new(&package.root).with_trust_confirmed(true))
        .unwrap()
}

pub(super) fn register_service(
    db: &Database,
    package: &TempPackage,
) -> crate::application::registration_service::RegistrationRecord {
    RegistrationService::new(db)
        .register(
            RegisterRequest::new(&package.root)
                .with_trust_confirmed(true)
                .with_service_policy(ServicePolicy::default()),
        )
        .unwrap()
}

pub(super) fn activity_count(db: &Database, kind: &str) -> i64 {
    let rows = db
        .read_json(
            "SELECT COUNT(*) AS n FROM activities WHERE kind = ?1",
            &[&kind],
        )
        .unwrap();
    rows[0]["n"].as_i64().unwrap()
}

pub(super) fn wait_until<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = f() {
            return value;
        }
        if Instant::now() >= deadline {
            panic!("condition not reached within {timeout:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(super) struct ControlledExecutor {
    pub(super) started: AtomicUsize,
    pub(super) gate: Arc<(Mutex<bool>, Condvar)>,
    pub(super) outcome: Mutex<PluginActionOutcome>,
    pub(super) saw_payload: Mutex<Option<Value>>,
    pub(super) saw_environment: Mutex<Option<BTreeMap<String, String>>>,
    pub(super) saw_context: Mutex<Option<Value>>,
}

impl ControlledExecutor {
    pub(super) fn new(outcome: PluginActionOutcome) -> Arc<Self> {
        Arc::new(Self {
            started: AtomicUsize::new(0),
            gate: Arc::new((Mutex::new(false), Condvar::new())),
            outcome: Mutex::new(outcome),
            saw_payload: Mutex::new(None),
            saw_environment: Mutex::new(None),
            saw_context: Mutex::new(None),
        })
    }

    pub(super) fn release(&self) {
        let (lock, cv) = &*self.gate;
        if let Ok(mut released) = lock.lock() {
            *released = true;
            cv.notify_all();
        }
    }

    pub(super) fn started_count(&self) -> usize {
        self.started.load(Ordering::SeqCst)
    }
}

impl PluginActionExecutor for ControlledExecutor {
    fn execute(
        &self,
        job: PluginActionJob,
        control: Arc<PluginActionControl>,
    ) -> Result<PluginActionOutcome, PluginActionExecError> {
        *self.saw_environment.lock().unwrap() = Some(job.environment.clone());
        if let Ok(context) = serde_json::from_str::<Value>(&job.context_json) {
            *self.saw_payload.lock().unwrap() = context.get("action").cloned();
            *self.saw_context.lock().unwrap() = Some(context);
        }
        self.started.fetch_add(1, Ordering::SeqCst);
        // Prove the context file exists while the action runs.
        assert!(job.context.path().is_file());
        let (lock, cv) = &*self.gate;
        let mut released = lock.lock().unwrap();
        while !*released {
            if control.is_cancelled() {
                break;
            }
            let (guard, _timeout) = cv
                .wait_timeout(released, Duration::from_millis(20))
                .unwrap();
            released = guard;
        }
        Ok(self.outcome.lock().unwrap().clone())
    }
}

struct OfflineTransport;

impl HttpTransport for OfflineTransport {
    fn send(&self, _request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        Err(TransportError::Other("offline test transport".to_string()))
    }
}

struct PlainProtector;

impl SecretProtector for PlainProtector {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
        Ok(plaintext.to_vec())
    }

    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
        Ok(ciphertext.to_vec())
    }
}

pub(super) fn plugin_test_gateway(db: &Arc<Database>, enabled: bool) -> AiGateway {
    let gateway = AiGateway::new(
        db.clone(),
        Arc::new(crate::application::task_service::SystemClock),
        Arc::new(OfflineTransport),
        Arc::new(PlainProtector),
    );
    gateway
        .update_gateway_settings(GatewaySettings {
            enabled,
            auto_start: false,
            port: 18080,
            listen_host: "127.0.0.1".to_string(),
        })
        .unwrap();
    gateway
}

pub(super) fn enable_plugin_ai_policy(gateway: &AiGateway, registration_id: &str) {
    let mut policy = ScriptAiPolicy::disabled(registration_id);
    policy.enabled = true;
    policy.default_model = Some("fast".to_string());
    policy.allowed_models = vec!["fast".to_string()];
    gateway.save_script_ai_policy(policy).unwrap();
}

pub(super) fn ai_plugin_manifest(id: &str, permissions: &[&str]) -> Value {
    let mut manifest = base_plugin_manifest(id, "1.0.0");
    manifest["permissions"] = json!(permissions);
    manifest
}

pub(super) fn start_ai_fixture(
    db: &Arc<Database>,
    label: &str,
    id: &str,
    permissions: &[&str],
    gateway: AiGateway,
) -> (
    TempPackage,
    TempPackage,
    crate::application::registration_service::RegistrationRecord,
    Arc<ControlledExecutor>,
    PluginActionManager,
) {
    let pkg = plugin_package(id, "1.0.0", &ai_plugin_manifest(id, permissions));
    let plugin = register(db, &pkg);
    let data_dir = TempPackage::new(label);
    let executor = ControlledExecutor::new(PluginActionOutcome::exited(0));
    let manager = PluginActionManager::with_executor(
        db.clone(),
        data_dir.root.clone(),
        executor.clone(),
        17890,
    )
    .with_ai_gateway(gateway);
    (pkg, data_dir, plugin, executor, manager)
}
