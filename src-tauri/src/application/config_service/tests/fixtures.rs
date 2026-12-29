use super::*;
pub(crate) struct TempRoot {
    pub(crate) path: PathBuf,
}

impl TempRoot {
    pub(crate) fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("pm-config-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    pub(crate) fn dir(&self, label: &str) -> PathBuf {
        let path = self.path.join(label);
        fs::create_dir_all(&path).unwrap();
        path
    }

    pub(crate) fn missing(&self, label: &str) -> PathBuf {
        self.path.join(label)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(crate) fn task_manifest(id: &str, name: &str, version: &str) -> Value {
    json!({
        "manifestVersion": 1,
        "protocolVersion": "1.0",
        "id": id,
        "name": name,
        "version": version,
        "kind": "task",
        "entry": {
            "executable": "./run.exe",
            "args": ["--fixture"],
            "workingDirectory": "."
        }
    })
}

pub(crate) fn service_manifest(id: &str, name: &str, version: &str) -> Value {
    json!({
        "manifestVersion": 1,
        "protocolVersion": "1.0",
        "id": id,
        "name": name,
        "version": version,
        "kind": "service",
        "entry": {
            "executable": "./run.exe",
            "args": ["--fixture"],
            "workingDirectory": "."
        }
    })
}

pub(crate) fn plugin_manifest(id: &str, name: &str, version: &str) -> Value {
    json!({
        "manifestVersion": 1,
        "protocolVersion": "1.2",
        "id": id,
        "name": name,
        "version": version,
        "kind": "plugin",
        "permissions": ["actions"],
        "actions": [{
            "id": "act",
            "label": "Act",
            "executable": "./run.exe",
            "args": ["--fixture"],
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

pub(crate) fn write_package(dir: &Path, manifest: &Value) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    fs::write(dir.join("run.exe"), b"").unwrap();
}

pub(crate) fn task_package(root: &TempRoot, label: &str, id: &str, name: &str) -> PathBuf {
    let dir = root.dir(label);
    write_package(&dir, &task_manifest(id, name, "1.0.0"));
    dir
}

pub(crate) fn service_package(root: &TempRoot, label: &str, id: &str, name: &str) -> PathBuf {
    let dir = root.dir(label);
    write_package(&dir, &service_manifest(id, name, "1.0.0"));
    dir
}

pub(crate) fn plugin_package(root: &TempRoot, label: &str, id: &str, name: &str) -> PathBuf {
    let dir = root.dir(label);
    write_package(&dir, &plugin_manifest(id, name, "1.0.0"));
    dir
}

pub(crate) fn input_task_manifest(id: &str, name: &str, version: &str) -> Value {
    json!({
        "manifestVersion": 1,
        "protocolVersion": "1.1",
        "id": id,
        "name": name,
        "version": version,
        "kind": "task",
        "entry": {
            "executable": "./run.exe",
            "args": ["--fixture"],
            "workingDirectory": "."
        },
        "inputs": [
            { "key": "query", "label": "Query", "type": "string", "required": true },
            { "key": "count", "label": "Count", "type": "number", "min": 1, "max": 5 },
            { "key": "secretToken", "label": "Secret", "type": "string", "secret": true }
        ]
    })
}

pub(crate) fn input_task_package(root: &TempRoot, label: &str, id: &str, name: &str) -> PathBuf {
    let dir = root.dir(label);
    write_package(&dir, &input_task_manifest(id, name, "1.0.0"));
    dir
}

pub(crate) fn config_plugin_manifest(id: &str, name: &str, version: &str) -> Value {
    json!({
        "manifestVersion": 1,
        "protocolVersion": "1.2",
        "id": id,
        "name": name,
        "version": version,
        "kind": "plugin",
        "permissions": ["actions", "storage", "notify", "media.read"],
        "actions": [{
            "id": "act",
            "label": "Act",
            "executable": "./run.exe",
            "args": ["--fixture"],
            "workingDirectory": "."
        }],
        "contributions": {
            "sidebarPages": [{
                "id": "main",
                "title": "Main",
                "renderer": "declarative",
                "actionId": "act"
            }],
            "dashboardWidgets": [{
                "id": "w1",
                "title": "Widget",
                "size": "sm",
                "renderer": "declarative",
                "actionId": "act"
            }],
            "detailTabs": [{
                "id": "tab1",
                "title": "Tab",
                "renderer": "iframe",
                "source": "package",
                "entry": "index.html",
                "target": { "manifestIds": ["home.example.cfg"] }
            }],
            "detailActions": [{
                "id": "analyze",
                "label": "Analyze",
                "kind": "invoke_action",
                "actionId": "act",
                "target": { "manifestIds": ["home.example.cfg"] }
            }]
        }
    })
}

pub(crate) fn config_plugin_package(root: &TempRoot, label: &str, id: &str, name: &str) -> PathBuf {
    let dir = root.dir(label);
    write_package(&dir, &config_plugin_manifest(id, name, "1.0.0"));
    fs::create_dir_all(dir.join("ui")).unwrap();
    fs::write(dir.join("ui").join("index.html"), "<!doctype html><html></html>").unwrap();
    dir
}

pub(crate) fn db() -> Arc<Database> {
    Arc::new(Database::open_in_memory().unwrap())
}

pub(crate) fn register_task(
    db: &Database,
    dir: &Path,
    display_name: &str,
    policy: TaskPolicy,
) -> crate::application::registration_service::RegistrationRecord {
    RegistrationService::new(db)
        .register(
            RegisterRequest::new(dir)
                .with_trust_confirmed(true)
                .with_display_name(display_name)
                .with_task_policy(policy),
        )
        .unwrap()
}

pub(crate) fn register_service(
    db: &Database,
    dir: &Path,
    display_name: &str,
    policy: ServicePolicy,
) -> crate::application::registration_service::RegistrationRecord {
    RegistrationService::new(db)
        .register(
            RegisterRequest::new(dir)
                .with_trust_confirmed(true)
                .with_display_name(display_name)
                .with_service_policy(policy),
        )
        .unwrap()
}

pub(crate) fn insert_daily_schedule(db: &Database, task_definition_id: &str, enabled: bool) {
    let spec = ScheduleSpec::Daily {
        local_time: NaiveTime::from_hms_opt(4, 0, 0).unwrap(),
        time_zone: "Asia/Shanghai".to_string(),
    };
    db.with_write_txn(|tx| {
        tx.execute(
            "INSERT INTO schedules
                (id, task_id, spec_json, enabled, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
            rusqlite::params![
                Uuid::now_v7().to_string(),
                task_definition_id,
                serde_json::to_string(&spec).unwrap(),
                if enabled { 1 } else { 0 },
            ],
        )?;
        Ok(())
    })
    .unwrap();
}

pub(crate) fn count(db: &Database, table: &str) -> i64 {
    let rows = db
        .read_json(&format!("SELECT COUNT(*) AS n FROM {table}"), &[])
        .unwrap();
    rows[0]["n"].as_i64().unwrap()
}

pub(crate) fn validate_v3(doc: &Value) -> Result<(), String> {
    let schema: Value = serde_json::from_str(include_str!(
        "../../../../../schemas/config-export/v3.schema.json"
    ))
    .unwrap();
    let validator = jsonschema::draft202012::options()
        .should_validate_formats(true)
        .build(&schema)
        .unwrap();
    validator.validate(doc).map_err(|error| error.to_string())
}

pub(crate) fn canonical(dir: &Path) -> String {
    let raw = fs::canonicalize(dir).unwrap().to_string_lossy().into_owned();
    raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string()
}

pub(crate) fn decision(
    index: usize,
    action: ConfigImportAction,
    directory: Option<&str>,
    trust_confirmed: bool,
    auto_start_confirmed: bool,
) -> ConfigImportDecision {
    ConfigImportDecision {
        index,
        action,
        directory: directory.map(str::to_string),
        trust_confirmed,
        auto_start_confirmed,
    }
}

