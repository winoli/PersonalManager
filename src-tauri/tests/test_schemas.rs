//! JSON Schema validation tests for the PMSP v1.0 protocol schemas and the
//! config-export v1 schema.
//!
//! The schemas live in the repository-root `schemas/` directory, while this
//! crate is `src-tauri/`, hence the `../schemas/...` path relative to
//! `CARGO_MANIFEST_DIR`.

use serde_json::{json, Value};

const MANIFEST: &str = "pmsp/v1/manifest.schema.json";
const RUNTIME_CONTEXT: &str = "pmsp/v1/runtime-context.schema.json";
const EVENT_STATUS: &str = "pmsp/v1/events/status.schema.json";
const EVENT_PROGRESS: &str = "pmsp/v1/events/progress.schema.json";
const EVENT_RESULT: &str = "pmsp/v1/events/result.schema.json";
const EVENT_LINK: &str = "pmsp/v1/events/link.schema.json";
const EVENT_ARTIFACT: &str = "pmsp/v1/events/artifact.schema.json";
const EVENT_NOTIFY: &str = "pmsp/v1/events/notify.schema.json";
const EVENT_SERVICE_READY: &str = "pmsp/v1/events/service-ready.schema.json";
const CONFIG_EXPORT: &str = "config-export/v1.schema.json";

/// Load a schema file located under the repository `schemas/` directory.
fn schema(rel: &str) -> Value {
    let path = format!("{}/../schemas/{}", env!("CARGO_MANIFEST_DIR"), rel);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read schema {path}: {e}"));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("failed to parse schema {path}: {e}"))
}

fn assert_valid(rel: &str, instance: &Value) {
    if let Err(err) = jsonschema::validate(&schema(rel), instance) {
        panic!("expected {rel} to VALIDATE {instance}, got error: {err}");
    }
}

fn assert_invalid(rel: &str, instance: &Value) {
    if jsonschema::validate(&schema(rel), instance).is_ok() {
        panic!("expected {rel} to REJECT {instance}");
    }
}

// ---------------------------------------------------------------------------
// Fixtures (doc/03-脚本接入与输出协议.md examples)
// ---------------------------------------------------------------------------

fn valid_task_manifest() -> Value {
    json!({
        "manifestVersion": 1,
        "protocolVersion": "1.0",
        "id": "home.example.backup",
        "name": "家庭文件备份",
        "version": "1.0.0",
        "kind": "task",
        "description": "执行一次文件备份",
        "entry": {
            "executable": "powershell.exe",
            "args": ["-NoProfile", "-File", "run.ps1"],
            "workingDirectory": "."
        },
        "configFiles": ["config.json"],
        "icon": "icon.png"
    })
}

fn valid_service_manifest() -> Value {
    json!({
        "manifestVersion": 1,
        "protocolVersion": "1.0",
        "id": "home.example.media-server",
        "name": "家庭媒体服务",
        "version": "1.2.0",
        "kind": "service",
        "description": "启动局域网媒体网页",
        "entry": {
            "executable": ".venv/Scripts/python.exe",
            "args": ["server.py"],
            "workingDirectory": "."
        },
        "configFiles": ["server.yaml"]
    })
}

/// Shared parts of the runtime context (doc/03 §7 example).
fn task_runtime_context() -> Value {
    json!({
        "protocolVersion": "1.0",
        "clientVersion": "0.1.0",
        "registrationId": "019ac19c-6544-7d52-a3dc-58d3aa0841c2",
        "packageId": "home.example.backup",
        "kind": "task",
        "runId": "019ac19c-8cbb-72c1-804f-a0a7af713878",
        "execution": {
            "id": "019ac19c-7f43-70ea-8177-67510f9bb454",
            "attempt": 1
        },
        "trigger": {
            "type": "schedule",
            "scheduledAt": "2026-11-12T04:00:00Z"
        },
        "startedAt": "2026-11-12T04:00:00.125Z",
        "locale": "zh-CN",
        "timeZone": "Asia/Shanghai",
        "paths": {
            "packageDir": "D:\\Scripts\\backup",
            "runDir": "C:\\Users\\user\\AppData\\Local\\PersonalManager\\runs\\019ac19c-8cbb-72c1-804f-a0a7af713878",
            "logDir": "C:\\Users\\user\\AppData\\Local\\PersonalManager\\logs\\tasks\\019ac19c-7f43-70ea-8177-67510f9bb454\\019ac19c-8cbb-72c1-804f-a0a7af713878",
            "cancelFile": "C:\\Users\\user\\AppData\\Local\\PersonalManager\\runs\\019ac19c-8cbb-72c1-804f-a0a7af713878\\cancel.requested"
        },
        "cancellation": {
            "gracePeriodSeconds": 10
        }
    })
}

fn service_runtime_context() -> Value {
    json!({
        "protocolVersion": "1.0",
        "clientVersion": "0.1.0",
        "registrationId": "019ac19c-6544-7d52-a3dc-58d3aa0841c2",
        "packageId": "home.example.media-server",
        "kind": "service",
        "runId": "019ac19c-8cbb-72c1-804f-a0a7af713878",
        "service": {
            "sessionId": "019ac19c-8cbb-72c1-804f-a0a7af713878",
            "recoveryChainId": "019ac19c-a4b0-76b1-ab4b-e59c2f90181a",
            "restartAttempt": 0
        },
        "trigger": {
            "type": "manual"
        },
        "startedAt": "2026-11-12T04:00:00.125Z",
        "locale": "zh-CN",
        "timeZone": "Asia/Shanghai",
        "paths": {
            "packageDir": "D:\\Scripts\\media",
            "runDir": "C:\\Users\\user\\AppData\\Local\\PersonalManager\\runs\\019ac19c-8cbb-72c1-804f-a0a7af713878",
            "logDir": "C:\\Users\\user\\AppData\\Local\\PersonalManager\\logs\\services\\019ac19c-8cbb-72c1-804f-a0a7af713878",
            "cancelFile": "C:\\Users\\user\\AppData\\Local\\PersonalManager\\runs\\019ac19c-8cbb-72c1-804f-a0a7af713878\\cancel.requested"
        },
        "cancellation": {
            "gracePeriodSeconds": 10
        }
    })
}

fn valid_config_export() -> Value {
    json!({
        "formatVersion": 1,
        "exportedAt": "2026-11-15T08:00:00Z",
        "settings": {
            "theme": "tokyo-night",
            "logRetentionDays": 30,
            "logTotalCapacityBytes": 1073741824,
            "defaultStopGraceSeconds": 15,
            "defaultTaskTimeoutSeconds": 3600,
            "defaultTaskMaxRetries": 3,
            "defaultTaskRetryIntervalSeconds": 30,
            "defaultServiceReadyTimeoutSeconds": 60,
            "defaultServiceMaxRestarts": 3,
            "windowsNotifications": true
        },
        "registrations": [
            {
                "manifestId": "home.example.backup",
                "directory": "D:\\Scripts\\backup",
                "displayName": "家庭文件备份",
                "kind": "task",
                "enabledSchedule": true,
                "schedule": {
                    "type": "daily",
                    "timeZone": "Asia/Shanghai",
                    "time": "04:00"
                },
                "taskPolicy": {
                    "timeoutSeconds": 3600,
                    "maxRetries": 3,
                    "retryIntervalSeconds": 30,
                    "stopGraceSeconds": 15,
                    "overlapPolicy": "skip"
                },
                "sortIndex": 0
            },
            {
                "manifestId": "home.example.media-server",
                "directory": "D:\\Scripts\\media",
                "displayName": "家庭媒体服务",
                "kind": "service",
                "servicePolicy": {
                    "autoStart": false,
                    "readyTimeoutSeconds": 60,
                    "maxRestarts": 3,
                    "restartBackoffSeconds": [5, 10, 30],
                    "stableResetSeconds": 300,
                    "stopGraceSeconds": 15,
                    "autoRestart": true
                },
                "sortIndex": 1
            }
        ]
    })
}

// ---------------------------------------------------------------------------
// manifest.schema.json
// ---------------------------------------------------------------------------

#[test]
fn manifest_valid_task_example() {
    assert_valid(MANIFEST, &valid_task_manifest());
}

#[test]
fn manifest_valid_service_example() {
    assert_valid(MANIFEST, &valid_service_manifest());
}

#[test]
fn manifest_rejects_manifest_version_2() {
    let mut m = valid_task_manifest();
    m["manifestVersion"] = json!(2);
    assert_invalid(MANIFEST, &m);
}

#[test]
fn manifest_rejects_unknown_kind() {
    let mut m = valid_task_manifest();
    m["kind"] = json!("workflow");
    assert_invalid(MANIFEST, &m);
}

#[test]
fn manifest_rejects_invalid_id() {
    // Too short and uppercase: violates both minLength and the lowercase pattern.
    let mut m = valid_task_manifest();
    m["id"] = json!("AB");
    assert_invalid(MANIFEST, &m);
}

#[test]
fn manifest_rejects_missing_entry() {
    let mut m = valid_task_manifest();
    m.as_object_mut().unwrap().remove("entry");
    assert_invalid(MANIFEST, &m);
}

#[test]
fn manifest_accepts_unknown_top_level_fields() {
    // doc/03 §4.4: unknown fields in the same manifest version must be
    // ignored, not rejected.
    let mut m = valid_task_manifest();
    m["futureExtension"] = json!({"anything": true});
    assert_valid(MANIFEST, &m);
}

// ---------------------------------------------------------------------------
// runtime-context.schema.json
// ---------------------------------------------------------------------------

#[test]
fn runtime_context_valid_task_example() {
    assert_valid(RUNTIME_CONTEXT, &task_runtime_context());
}

#[test]
fn runtime_context_valid_service_example() {
    assert_valid(RUNTIME_CONTEXT, &service_runtime_context());
}

#[test]
fn runtime_context_task_missing_execution_fails() {
    let mut ctx = task_runtime_context();
    ctx.as_object_mut().unwrap().remove("execution");
    assert_invalid(RUNTIME_CONTEXT, &ctx);
}

#[test]
fn runtime_context_task_with_service_object_fails() {
    // task and service fields must not mix (doc/03 §7.3).
    let mut ctx = task_runtime_context();
    ctx["service"] = json!({
        "sessionId": "019ac19c-8cbb-72c1-804f-a0a7af713878",
        "recoveryChainId": "019ac19c-a4b0-76b1-ab4b-e59c2f90181a",
        "restartAttempt": 0
    });
    assert_invalid(RUNTIME_CONTEXT, &ctx);
}

#[test]
fn runtime_context_service_with_execution_fails() {
    // Reverse of the mixing rule: a service context must not carry execution.
    let mut ctx = service_runtime_context();
    ctx["execution"] = json!({
        "id": "019ac19c-7f43-70ea-8177-67510f9bb454",
        "attempt": 1
    });
    assert_invalid(RUNTIME_CONTEXT, &ctx);
}

// ---------------------------------------------------------------------------
// events/*.schema.json
// ---------------------------------------------------------------------------

#[test]
fn events_valid_examples() {
    // doc/03 §11–17 examples.
    assert_valid(
        EVENT_STATUS,
        &json!({"type": "status", "phase": "scanning", "message": "正在扫描备份目录"}),
    );
    assert_valid(
        EVENT_PROGRESS,
        &json!({"type": "progress", "current": 30, "total": 100, "message": "已处理 30 个文件"}),
    );
    assert_valid(
        EVENT_RESULT,
        &json!({
            "type": "result",
            "title": "备份结果",
            "items": [
                {"label": "文件数", "value": 1250},
                {"label": "总大小", "value": "4.8 GB"},
                {"label": "校验通过", "value": true}
            ]
        }),
    );
    assert_valid(
        EVENT_LINK,
        &json!({
            "type": "link",
            "label": "查看报告",
            "url": "https://example.local/report/123",
            "description": "本次执行的完整报告"
        }),
    );
    assert_valid(
        EVENT_ARTIFACT,
        &json!({
            "type": "artifact",
            "kind": "file",
            "label": "本次备份",
            "path": "D:\\Backups\\2026-11-12.zip",
            "description": "完整备份压缩包"
        }),
    );
    assert_valid(
        EVENT_NOTIFY,
        &json!({
            "type": "notify",
            "level": "warning",
            "title": "磁盘空间不足",
            "message": "备份盘剩余空间低于 10 GB"
        }),
    );
    assert_valid(
        EVENT_SERVICE_READY,
        &json!({
            "type": "service.ready",
            "url": "http://192.168.1.10:8080",
            "message": "媒体服务已启动",
            "links": [
                {"label": "管理页面", "url": "http://192.168.1.10:8080/admin"}
            ]
        }),
    );
}

#[test]
fn events_reject_wrong_field_types() {
    // progress.current must be a number.
    assert_invalid(
        EVENT_PROGRESS,
        &json!({"type": "progress", "current": "30", "total": 100}),
    );
}

#[test]
fn events_reject_invalid_notify_level() {
    assert_invalid(
        EVENT_NOTIFY,
        &json!({"type": "notify", "level": "fatal", "title": "标题", "message": "内容"}),
    );
}

#[test]
fn events_reject_oversized_status_message() {
    assert_invalid(
        EVENT_STATUS,
        &json!({"type": "status", "message": "x".repeat(1001)}),
    );
}

#[test]
fn events_reject_oversized_status_phase() {
    assert_invalid(
        EVENT_STATUS,
        &json!({"type": "status", "phase": "p".repeat(65), "message": "扫描"}),
    );
}

#[test]
fn events_reject_result_with_too_many_items() {
    let items: Vec<Value> = (0..51)
        .map(|i| json!({"label": format!("item-{i}"), "value": i}))
        .collect();
    assert_invalid(EVENT_RESULT, &json!({"type": "result", "items": items}));
}

#[test]
fn events_reject_result_item_object_value() {
    // Values must be flat scalars; nested objects are rejected.
    assert_invalid(
        EVENT_RESULT,
        &json!({"type": "result", "items": [{"label": "嵌套", "value": {}}]}),
    );
}

#[test]
fn events_reject_non_http_link_url() {
    // Only http/https absolute URLs are allowed.
    assert_invalid(
        EVENT_LINK,
        &json!({"type": "link", "label": "报告", "url": "ftp://example.com/x"}),
    );
}

#[test]
fn events_reject_oversized_link_label() {
    assert_invalid(
        EVENT_LINK,
        &json!({"type": "link", "label": "l".repeat(101), "url": "https://example.com"}),
    );
}

#[test]
fn events_reject_unknown_artifact_kind() {
    assert_invalid(
        EVENT_ARTIFACT,
        &json!({"type": "artifact", "kind": "script", "label": "脚本", "path": "D:\\x.ps1"}),
    );
}

#[test]
fn events_reject_artifact_missing_path() {
    assert_invalid(
        EVENT_ARTIFACT,
        &json!({"type": "artifact", "kind": "file", "label": "本次备份"}),
    );
}

#[test]
fn events_reject_service_ready_too_many_links() {
    let links: Vec<Value> = (0..21)
        .map(|i| json!({"label": format!("link-{i}"), "url": format!("http://192.168.1.10:8080/l{i}")}))
        .collect();
    assert_invalid(
        EVENT_SERVICE_READY,
        &json!({"type": "service.ready", "url": "http://192.168.1.10:8080", "links": links}),
    );
}

#[test]
fn events_reject_non_http_service_ready_url() {
    assert_invalid(
        EVENT_SERVICE_READY,
        &json!({"type": "service.ready", "url": "ftp://192.168.1.10:8080"}),
    );
}

// ---------------------------------------------------------------------------
// config-export/v1.schema.json
// ---------------------------------------------------------------------------

#[test]
fn config_export_valid_example() {
    assert_valid(CONFIG_EXPORT, &valid_config_export());
}

#[test]
fn config_export_rejects_format_version_2() {
    let mut export = valid_config_export();
    export["formatVersion"] = json!(2);
    assert_invalid(CONFIG_EXPORT, &export);
}

#[test]
fn config_export_rejects_max_retries_above_limit() {
    let mut export = valid_config_export();
    export["registrations"][0]["taskPolicy"]["maxRetries"] = json!(11);
    assert_invalid(CONFIG_EXPORT, &export);
}
