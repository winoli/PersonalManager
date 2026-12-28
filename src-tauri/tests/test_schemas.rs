//! JSON Schema validation tests for the PMSP v1 protocol schemas
//! (manifest structure 1/2, runtime context, events incl. ui.blocks) and the
//! config-export schemas (v1 legacy read path and v3 redacted export).
//!
//! The schemas live in the repository-root `schemas/` directory, while this
//! crate is `src-tauri/`, hence the `../schemas/...` path relative to
//! `CARGO_MANIFEST_DIR`.
//!
//! Format validation (RFC 3339 `date-time`, `uuid`, `uri`) is explicitly
//! enabled. Checks that JSON Schema cannot express (unique keys, `min <= max`,
//! linear regex subset, canonicalized path containment, protocol version
//! ordering, capability total count, actionId references, trigger / manifest
//! consistency) are deferred to the loader and semantic validation layer.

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
const EVENT_UI_BLOCKS: &str = "pmsp/v1/events/ui-blocks.schema.json";
const CONFIG_EXPORT_V1: &str = "config-export/v1.schema.json";
const CONFIG_EXPORT_V3: &str = "config-export/v3.schema.json";

/// Load a schema file located under the repository `schemas/` directory.
fn schema(rel: &str) -> Value {
    let path = format!("{}/../schemas/{}", env!("CARGO_MANIFEST_DIR"), rel);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read schema {path}: {e}"));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("failed to parse schema {path}: {e}"))
}

/// Validate with Draft 2020-12 and format assertions enabled.
fn validate(rel: &str, instance: &Value) -> Result<(), String> {
    let document = schema(rel);
    let validator = jsonschema::draft202012::options()
        .should_validate_formats(true)
        .build(&document)
        .unwrap_or_else(|e| panic!("failed to compile schema {rel}: {e}"));
    validator.validate(instance).map_err(|e| e.to_string())
}

fn assert_valid(rel: &str, instance: &Value) {
    if let Err(err) = validate(rel, instance) {
        panic!("expected {rel} to VALIDATE {instance}, got error: {err}");
    }
}

fn assert_invalid(rel: &str, instance: &Value) {
    if validate(rel, instance).is_ok() {
        panic!("expected {rel} to REJECT {instance}");
    }
}

// ---------------------------------------------------------------------------
// Fixtures (doc/03 and doc/external examples)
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

fn valid_plugin_manifest() -> Value {
    json!({
        "manifestVersion": 1,
        "protocolVersion": "1.2",
        "id": "work.internal.media-studio",
        "name": "本地 AI 媒体工作台",
        "version": "1.0.0",
        "kind": "plugin",
        "description": "离线独立目录插件：提供侧栏创作页、概览统计卡片及按需生成动作",
        "permissions": ["actions", "storage", "media.read", "ai.gateway", "notify"],
        "actions": [
            {
                "id": "list_recent",
                "label": "查询最近生成记录",
                "executable": ".venv/Scripts/python.exe",
                "args": ["-u", "actions/list_recent.py"],
                "workingDirectory": ".",
                "timeoutSeconds": 30
            },
            {
                "id": "generate",
                "label": "生成本地媒体",
                "executable": ".venv/Scripts/python.exe",
                "args": ["-u", "actions/generate.py"],
                "workingDirectory": ".",
                "timeoutSeconds": 300
            }
        ],
        "contributions": {
            "uiRoot": "ui",
            "sidebarPages": [
                {
                    "id": "studio",
                    "title": "媒体工作台",
                    "icon": "sparkles",
                    "renderer": "iframe",
                    "source": "package",
                    "entry": "index.html"
                }
            ],
            "dashboardWidgets": [
                {
                    "id": "recent-gallery",
                    "title": "最近生成",
                    "size": "md",
                    "renderer": "declarative",
                    "actionId": "list_recent"
                }
            ]
        }
    })
}

/// External script protocol §3.6: parameterized task declaring all 7 input types.
fn valid_params_task_manifest() -> Value {
    json!({
        "manifestVersion": 1,
        "protocolVersion": "1.1",
        "id": "home.example.downloader",
        "name": "媒体下载与归档任务",
        "version": "1.0.0",
        "kind": "task",
        "description": "按指定参数下载并归档资源",
        "entry": {
            "executable": ".venv/Scripts/python.exe",
            "args": ["-u", "run.py"],
            "workingDirectory": "."
        },
        "configFiles": ["config.json"],
        "icon": "icon.png",
        "inputs": [
            {
                "key": "targetUrl",
                "label": "资源地址",
                "type": "string",
                "required": true,
                "maxLength": 2048,
                "pattern": "^https?://",
                "placeholder": "https://example.com/file.zip"
            },
            {
                "key": "extraNotes",
                "label": "附加备注",
                "type": "text",
                "required": false,
                "maxLength": 2000
            },
            {
                "key": "quality",
                "label": "画质",
                "type": "select",
                "required": true,
                "default": "1080p",
                "options": [
                    { "label": "1080P 高清", "value": "1080p" },
                    { "label": "4K 原画", "value": "2160p" }
                ]
            },
            {
                "key": "maxConcurrency",
                "label": "并发数",
                "type": "number",
                "integer": true,
                "min": 1,
                "max": 16,
                "default": 4,
                "unit": "线程"
            },
            {
                "key": "cookieFile",
                "label": "Cookies 文件",
                "type": "file",
                "required": false,
                "mustExist": true,
                "extensions": [".txt", ".json"]
            },
            {
                "key": "outputDir",
                "label": "保存目录",
                "type": "directory",
                "required": true,
                "mustExist": true
            },
            {
                "key": "overwrite",
                "label": "覆盖同名文件",
                "type": "boolean",
                "default": false
            },
            {
                "key": "authToken",
                "label": "临时访问令牌",
                "type": "string",
                "required": false,
                "secret": true
            }
        ]
    })
}

/// doc/03 §23.3 example: structure 2 with lower bound and optional capability.
fn valid_structure2_task_manifest() -> Value {
    json!({
        "manifestVersion": 2,
        "protocolVersion": "1.3",
        "minProtocolVersion": "1.3",
        "optionalCapabilities": ["ui.blocks@1.0"],
        "id": "home.example.render",
        "name": "本地渲染",
        "version": "1.0.0",
        "kind": "task",
        "entry": { "executable": "python.exe", "args": ["-u", "render.py"] }
    })
}

fn valid_structure2_plugin_manifest() -> Value {
    let mut m = valid_plugin_manifest();
    m["manifestVersion"] = json!(2);
    m["protocolVersion"] = json!("1.3");
    m["minProtocolVersion"] = json!("1.2");
    m["requiredCapabilities"] = json!(["extension.slots@1.0", "bridge.base@1.0", "theme.colors@1.0"]);
    m["optionalCapabilities"] = json!(["ai.gateway@1.0"]);
    m["permissions"] = json!([
        "actions",
        "storage",
        "notify",
        "media.read",
        "ai.gateway",
        "capabilities"
    ]);
    m["serviceDependencies"] = json!([
        {
            "manifestId": "home.example.media-server",
            "minVersion": "1.2.0",
            "maxVersionExclusive": "2.0.0"
        }
    ]);
    m["storageVersion"] = json!(2);
    m["storageMigrations"] = json!([
        { "from": 1, "rename": { "lastQuery": "search.lastQuery" } }
    ]);
    m["contributions"]["themes"] = json!([
        {
            "id": "nord-dark",
            "name": "Nord 极夜",
            "appearance": "dark",
            "extends": "cyberpunk-2077",
            "file": "themes/nord-dark.json"
        }
    ]);
    m
}

fn valid_server_contributions_manifest() -> Value {
    json!({
        "manifestVersion": 1,
        "protocolVersion": "1.2",
        "id": "home.example.media-server",
        "name": "家庭媒体服务",
        "version": "1.2.0",
        "kind": "service",
        "entry": {
            "executable": ".venv/Scripts/python.exe",
            "args": ["server.py"],
            "workingDirectory": "."
        },
        "permissions": ["storage", "notify"],
        "contributions": {
            "uiRoot": "ui",
            "sidebarPages": [
                {
                    "id": "webui",
                    "title": "管理控制台",
                    "renderer": "iframe",
                    "source": "service_ready_url",
                    "path": "/admin"
                }
            ],
            "detailTabs": [
                {
                    "id": "webui-tab",
                    "title": "管理控制台",
                    "renderer": "iframe",
                    "source": "service_ready_url"
                }
            ],
            "detailActions": [
                {
                    "id": "open-tab",
                    "label": "打开控制台",
                    "kind": "open_view",
                    "viewId": "webui"
                }
            ]
        }
    })
}

/// Legacy 1.0 task context. External/plugin triggers degrade to manual here.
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

/// doc/03 §7 negotiated 1.1 task context with inputs and aiGateway.
fn task_runtime_context_11() -> Value {
    json!({
        "protocolVersion": "1.1",
        "clientVersion": "0.2.0",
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
        "inputs": {
            "targetUrl": "https://example.com/archive.zip",
            "quality": "1080p",
            "maxConcurrency": 4
        },
        "aiGateway": {
            "baseUrl": "http://127.0.0.1:17890/v1",
            "defaultModel": "fast",
            "allowedModels": ["fast", "smart"]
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

fn task_runtime_context_12_mcp() -> Value {
    let mut ctx = task_runtime_context_11();
    ctx["protocolVersion"] = json!("1.2");
    ctx["trigger"] = json!({
        "type": "mcp",
        "caller": {
            "type": "external_caller",
            "id": "caller_019ac200",
            "name": "QQ 机器人主实例"
        }
    });
    ctx
}

fn task_runtime_context_13() -> Value {
    let mut ctx = task_runtime_context_12_mcp();
    ctx["protocolVersion"] = json!("1.3");
    ctx["execution"] = json!({
        "requestId": "req_A",
        "id": "019ac19c-7f43-70ea-8177-67510f9bb454",
        "attempt": 2
    });
    ctx["negotiated"] = json!({
        "core": "1.3",
        "capabilities": ["core.inputs@1.1", "ai.gateway@1.0"],
        "missingOptional": ["ui.blocks@1.0"]
    });
    ctx
}

fn service_runtime_context_13() -> Value {
    let mut ctx = service_runtime_context();
    ctx["protocolVersion"] = json!("1.3");
    ctx["negotiated"] = json!({
        "core": "1.3",
        "capabilities": [],
        "missingOptional": []
    });
    ctx
}

/// External plugin protocol §4.2: plugin action context.
fn plugin_action_context() -> Value {
    json!({
        "protocolVersion": "1.2",
        "clientVersion": "0.2.0",
        "runId": "019ac2a0-4c91-7000-8a11-3f2b1c9d0e11",
        "registrationId": "019ac200-1122-7000-8000-000000000001",
        "packageId": "work.internal.media-studio",
        "kind": "plugin",
        "trigger": {
            "type": "plugin-action"
        },
        "action": {
            "id": "generate",
            "slot": "iframe:sidebarPage:studio",
            "payload": { "prompt": "cyberpunk neon city", "count": 2 },
            "targetRegistrationId": null
        },
        "aiGateway": {
            "baseUrl": "http://127.0.0.1:17890/v1",
            "defaultModel": "fast",
            "allowedModels": ["fast", "smart"]
        },
        "startedAt": "2026-11-12T04:00:00.125Z",
        "locale": "zh-CN",
        "timeZone": "Asia/Shanghai",
        "paths": {
            "packageDir": "D:\\Plugins\\media-studio",
            "runDir": "C:\\Users\\user\\AppData\\Local\\PersonalManager\\runs\\019ac2a0-4c91-7000-8a11-3f2b1c9d0e11",
            "logDir": "C:\\Users\\user\\AppData\\Local\\PersonalManager\\logs\\plugins\\019ac200-1122-7000-8000-000000000001\\019ac2a0-4c91-7000-8a11-3f2b1c9d0e11",
            "cancelFile": "C:\\Users\\user\\AppData\\Local\\PersonalManager\\runs\\019ac2a0-4c91-7000-8a11-3f2b1c9d0e11\\cancel.requested"
        },
        "cancellation": {
            "gracePeriodSeconds": 10
        }
    })
}

fn valid_config_export_v1() -> Value {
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

fn valid_config_export_v3() -> Value {
    json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": {
            "theme": "system",
            "preferredLightTheme": "notion-linear",
            "preferredDarkTheme": "plugin:work.internal.media-studio:nord-dark",
            "density": "comfortable",
            "logRetentionDays": 30,
            "logTotalCapacityBytes": 1073741824,
            "defaultStopGraceSeconds": 15,
            "defaultTaskTimeoutSeconds": 3600,
            "defaultTaskMaxRetries": 3,
            "defaultTaskRetryIntervalSeconds": 30,
            "defaultServiceReadyTimeoutSeconds": 60,
            "defaultServiceMaxRestarts": 3,
            "windowsNotifications": true,
            "quietHours": {
                "enabled": false,
                "start": "22:00",
                "end": "07:00",
                "allowError": true
            },
            "gateway": {
                "port": 17890,
                "autoStart": true,
                "listenHost": "127.0.0.1"
            },
            "notificationChannels": [
                {
                    "name": "系统桌面",
                    "type": "windows_native",
                    "enabled": true,
                    "followQuietHours": true,
                    "credentialsRedacted": true
                },
                {
                    "name": "家庭群机器人",
                    "type": "onebot_v11",
                    "enabled": false,
                    "timeoutSeconds": 10,
                    "rateLimitPerMinute": 5,
                    "followQuietHours": true,
                    "params": {
                        "endpoint": "http://127.0.0.1:3000"
                    },
                    "credentialsRedacted": true
                }
            ],
            "notificationRoutes": [
                {
                    "name": "任务失败",
                    "minLevel": "error",
                    "channelNames": ["系统桌面", "家庭群机器人"]
                }
            ],
            "aiProviders": [
                {
                    "name": "本地 Ollama",
                    "baseUrl": "http://127.0.0.1:11434/v1",
                    "enabled": false,
                    "credentialsRedacted": true
                }
            ],
            "modelRoutes": [
                {
                    "alias": "fast",
                    "targets": [
                        { "providerName": "本地 Ollama", "model": "qwen2.5:7b" }
                    ]
                }
            ],
            "externalCallers": [
                {
                    "name": "QQ 机器人主实例",
                    "enabled": false,
                    "controlRpmLimit": 60,
                    "tokenPrefix": "pm_ab12",
                    "credentialsRedacted": true
                }
            ]
        },
        "registrations": [
            {
                "manifestId": "home.example.downloader",
                "directory": "D:\\Scripts\\downloader",
                "displayName": "媒体下载与归档任务",
                "kind": "task",
                "sortOrder": 0,
                "enabledSchedule": true,
                "schedule": {
                    "type": "daily",
                    "timeZone": "Asia/Shanghai",
                    "time": "04:00"
                },
                "scheduledInputs": {
                    "targetUrl": "https://example.com/file.zip",
                    "quality": "1080p",
                    "maxConcurrency": 4,
                    "overwrite": false
                },
                "allowedInputRoots": ["D:\\Downloads"],
                "taskPolicy": {
                    "timeoutSeconds": 3600,
                    "maxRetries": 3,
                    "retryIntervalSeconds": 30,
                    "stopGraceSeconds": 15,
                    "overlapPolicy": "parallel",
                    "maxParallelExecutions": 4
                },
                "aiPolicy": {
                    "enabled": true,
                    "defaultModel": "fast",
                    "allowedModels": ["fast", "smart"],
                    "maxConcurrentStreams": 4,
                    "rpmLimit": 60,
                    "dailyRequestLimit": 1000,
                    "dailyTokenLimit": 2000000,
                    "maxTokensPerRequest": 4096
                },
                "notificationRouteRefs": ["任务失败"],
                "grants": [
                    {
                        "principalType": "external_caller",
                        "externalCallerName": "QQ 机器人主实例",
                        "grants": { "read": true, "trigger": true, "stop": false }
                    },
                    {
                        "principalType": "plugin",
                        "principalManifestId": "work.internal.media-studio",
                        "grants": { "read": true, "trigger": true, "stop": false }
                    }
                ]
            },
            {
                "manifestId": "work.internal.media-studio",
                "directory": "D:\\Plugins\\media-studio",
                "displayName": "本地 AI 媒体工作台",
                "kind": "plugin",
                "sortOrder": 1,
                "widgetOrder": ["recent-gallery"],
                "enabledSlots": [
                    "sidebarPage:studio",
                    "dashboardWidget:recent-gallery",
                    "theme:nord-dark"
                ],
                "grantedPermissions": [
                    "actions",
                    "storage",
                    "media.read",
                    "ai.gateway",
                    "notify"
                ],
                "authorizedTargets": [
                    {
                        "slotType": "detailTab",
                        "slotId": "artifact-preview",
                        "target": {
                            "manifestIds": ["home.example.downloader"]
                        }
                    }
                ],
                "allowedMediaRoots": ["D:\\Outputs"],
                "aiPolicy": {
                    "enabled": true,
                    "defaultModel": "fast",
                    "allowedModels": ["fast"],
                    "maxConcurrentStreams": 2,
                    "rpmLimit": 30,
                    "dailyRequestLimit": 500,
                    "dailyTokenLimit": 1000000,
                    "maxTokensPerRequest": 4096
                },
                "grants": []
            }
        ]
    })
}

fn valid_ui_blocks_event() -> Value {
    json!({
        "type": "ui.blocks",
        "sectionId": "gallery",
        "mode": "replace",
        "blocks": [
            { "kind": "heading", "level": 2, "text": "本次生成结果" },
            { "kind": "text", "text": "纯文本段落内容", "tone": "muted" },
            { "kind": "markdown", "content": "### 摘要\n- 支持 **加粗**、`代码`、[链接](https://example.com)" },
            { "kind": "alert", "level": "warning", "title": "注意", "message": "本地目录空间不足 5 GB" },
            {
                "kind": "kv",
                "title": "环境信息",
                "items": [
                    { "label": "处理文件数", "value": 128 },
                    { "label": "输出目录", "value": "D:\\Outputs" },
                    { "label": "全部通过", "value": true }
                ]
            },
            {
                "kind": "stats",
                "items": [
                    { "label": "今日完成", "value": 42, "unit": "次", "tone": "success" },
                    { "label": "平均耗时", "value": "1.8", "unit": "s", "tone": "info" }
                ]
            },
            {
                "kind": "table",
                "searchable": true,
                "columns": [
                    { "key": "name", "label": "文件名", "align": "left" },
                    { "key": "sizeMb", "label": "大小 (MB)", "align": "right" },
                    { "key": "ok", "label": "状态", "align": "center" }
                ],
                "rows": [
                    { "name": "demo.mp4", "sizeMb": 14.2, "ok": true },
                    { "name": "cover.png", "sizeMb": 0.8, "ok": true }
                ]
            },
            {
                "kind": "chart",
                "chartType": "bar",
                "title": "近 5 日处理量",
                "labels": ["周一", "周二", "周三", "周四", "周五"],
                "series": [
                    { "name": "成功", "values": [12, 18, 15, 22, 19] },
                    { "name": "失败", "values": [1, 0, 2, 0, 1] }
                ]
            },
            {
                "kind": "media-gallery",
                "columns": 3,
                "items": [
                    { "mediaType": "image", "path": "D:\\Outputs\\01.png", "label": "方案 A", "caption": "1024x1024" },
                    { "mediaType": "video", "path": "D:\\Outputs\\preview.mp4", "label": "成片预览" }
                ]
            },
            {
                "kind": "form",
                "formId": "gen_form",
                "submitLabel": "开始生成",
                "fields": [
                    { "key": "prompt", "label": "提示词", "type": "text", "required": true, "placeholder": "输入画面描述" },
                    { "key": "count", "label": "张数", "type": "number", "integer": true, "min": 1, "max": 8, "default": 4 },
                    {
                        "key": "style",
                        "label": "风格",
                        "type": "select",
                        "required": true,
                        "default": "cinematic",
                        "options": [
                            { "label": "电影感", "value": "cinematic" },
                            { "label": "写实", "value": "realistic" }
                        ]
                    },
                    { "key": "outputDir", "label": "保存目录", "type": "directory", "required": true, "mustExist": true }
                ],
                "onSubmit": { "kind": "invoke_action", "targetId": "generate" }
            },
            {
                "kind": "actions",
                "items": [
                    {
                        "label": "重新扫描",
                        "variant": "primary",
                        "action": { "kind": "invoke_action", "actionId": "scan", "payload": { "force": true } }
                    },
                    { "label": "复制摘要", "variant": "secondary", "action": { "kind": "copy_text", "text": "汇总文本" } },
                    { "label": "打开工作台", "variant": "ghost", "action": { "kind": "open_view", "viewId": "studio" } },
                    { "label": "打开文档", "variant": "ghost", "action": { "kind": "open_url", "url": "https://example.local/docs" } },
                    {
                        "label": "运行任务",
                        "variant": "danger",
                        "action": { "kind": "run_task", "targetId": "home.example.backup", "inputs": { "quality": "1080p" } }
                    }
                ]
            }
        ]
    })
}

// ---------------------------------------------------------------------------
// manifest.schema.json — structure 1/2 and protocol axes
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
fn manifest_valid_plugin_example() {
    assert_valid(MANIFEST, &valid_plugin_manifest());
}

#[test]
fn manifest_valid_parameterized_task_example() {
    assert_valid(MANIFEST, &valid_params_task_manifest());
}

#[test]
fn manifest_valid_structure2_capability_example() {
    assert_valid(MANIFEST, &valid_structure2_task_manifest());
}

#[test]
fn manifest_valid_structure2_plugin_with_dependencies_and_storage() {
    assert_valid(MANIFEST, &valid_structure2_plugin_manifest());
}

#[test]
fn manifest_valid_service_contributions_with_service_ready_url() {
    assert_valid(MANIFEST, &valid_server_contributions_manifest());
}

#[test]
fn manifest_rejects_unknown_structure_version() {
    let mut m = valid_task_manifest();
    m["manifestVersion"] = json!(3);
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
    let mut m = valid_task_manifest();
    m["id"] = json!("AB");
    assert_invalid(MANIFEST, &m);
}

#[test]
fn manifest_rejects_missing_entry_for_task_and_service() {
    let mut m = valid_task_manifest();
    m.as_object_mut().unwrap().remove("entry");
    assert_invalid(MANIFEST, &m);

    let mut s = valid_service_manifest();
    s.as_object_mut().unwrap().remove("entry");
    assert_invalid(MANIFEST, &s);
}

#[test]
fn manifest_accepts_unknown_top_level_fields_in_structure1() {
    // doc/03 §4.4: unknown fields in the same manifest version are ignored.
    let mut m = valid_task_manifest();
    m["futureExtension"] = json!({"anything": true});
    assert_valid(MANIFEST, &m);
}

#[test]
fn manifest_accepts_unknown_top_level_fields_in_structure2() {
    let mut m = valid_structure2_task_manifest();
    m["futureExtension"] = json!({"anything": true});
    assert_valid(MANIFEST, &m);
}

#[test]
fn manifest_rejects_structure2_fields_in_structure1() {
    // minProtocolVersion and friends are only legal in manifestVersion 2.
    let mut m = valid_task_manifest();
    m["minProtocolVersion"] = json!("1.0");
    assert_invalid(MANIFEST, &m);

    let mut c = valid_task_manifest();
    c["requiredCapabilities"] = json!(["core.inputs@1.1"]);
    assert_invalid(MANIFEST, &c);

    let mut p = valid_plugin_manifest();
    p["storageVersion"] = json!(2);
    assert_invalid(MANIFEST, &p);

    let mut p2 = valid_plugin_manifest();
    p2["serviceDependencies"] = json!([{ "manifestId": "home.example.media-server" }]);
    assert_invalid(MANIFEST, &p2);
}

#[test]
fn manifest_rejects_plugin_with_process_entry_or_inputs() {
    // Plugins have no top-level process entry or task inputs.
    let mut m = valid_plugin_manifest();
    m["entry"] = json!({ "executable": "python.exe", "args": ["run.py"] });
    assert_invalid(MANIFEST, &m);

    let mut m2 = valid_plugin_manifest();
    m2["inputs"] = json!([]);
    assert_invalid(MANIFEST, &m2);
}

#[test]
fn manifest_plugin_requires_contributions_and_at_least_one_slot() {
    let mut missing = valid_plugin_manifest();
    missing.as_object_mut().unwrap().remove("contributions");
    assert_invalid(MANIFEST, &missing);

    let mut empty = valid_plugin_manifest();
    empty["contributions"] = json!({});
    assert_invalid(MANIFEST, &empty);

    let mut empty_slot = valid_plugin_manifest();
    empty_slot["contributions"] = json!({ "sidebarPages": [] });
    assert_invalid(MANIFEST, &empty_slot);
}

#[test]
fn manifest_rejects_protocol_incompatible_declarations() {
    // inputs need >= 1.1
    let mut inputs_10 = valid_params_task_manifest();
    inputs_10["protocolVersion"] = json!("1.0");
    assert_invalid(MANIFEST, &inputs_10);

    // plugin, contributions, actions and permissions need >= 1.2
    let mut plugin_11 = valid_plugin_manifest();
    plugin_11["protocolVersion"] = json!("1.1");
    assert_invalid(MANIFEST, &plugin_11);

    let mut contrib_11 = valid_server_contributions_manifest();
    contrib_11["protocolVersion"] = json!("1.1");
    assert_invalid(MANIFEST, &contrib_11);

    let mut perms_11 = valid_task_manifest();
    perms_11["protocolVersion"] = json!("1.1");
    perms_11["permissions"] = json!(["notify"]);
    assert_invalid(MANIFEST, &perms_11);

    // numeric minor comparison: 1.10 is >= 1.2
    let mut plugin_110 = valid_plugin_manifest();
    plugin_110["protocolVersion"] = json!("1.10");
    assert_valid(MANIFEST, &plugin_110);
}

#[test]
fn manifest_rejects_inputs_on_service_and_empty_or_oversized_inputs() {
    let mut service = valid_server_contributions_manifest();
    service["inputs"] = json!([]);
    assert_invalid(MANIFEST, &service);

    let mut empty_task = valid_params_task_manifest();
    empty_task["inputs"] = json!([]);
    assert_invalid(MANIFEST, &empty_task);

    let field = json!({ "key": "f", "label": "字段", "type": "string" });
    let too_many: Vec<Value> = (0..33)
        .map(|i| json!({ "key": format!("f{i}"), "label": "字段", "type": "string" }))
        .collect();
    let mut m = valid_params_task_manifest();
    m["inputs"] = json!(too_many);
    assert_invalid(MANIFEST, &m);

    let mut one = valid_params_task_manifest();
    one["inputs"] = json!([field]);
    assert_valid(MANIFEST, &one);
}

#[test]
fn manifest_rejects_invalid_input_constraints() {
    let base = valid_params_task_manifest();
    let with_input = |input: Value| {
        let mut m = base.clone();
        m["inputs"] = json!([input]);
        m
    };

    // key cannot contain hyphen
    assert_invalid(
        MANIFEST,
        &with_input(json!({"key": "bad-key", "label": "x", "type": "string"})),
    );
    // secret true requires string/text and forbids default
    assert_invalid(
        MANIFEST,
        &with_input(json!({"key": "token", "label": "令牌", "type": "string", "secret": true, "default": "abc"})),
    );
    assert_invalid(
        MANIFEST,
        &with_input(json!({"key": "count", "label": "数", "type": "number", "secret": true})),
    );
    // default must match type
    assert_invalid(
        MANIFEST,
        &with_input(json!({"key": "count", "label": "数", "type": "number", "default": "4"})),
    );
    assert_invalid(
        MANIFEST,
        &with_input(json!({"key": "flag", "label": "开关", "type": "boolean", "default": "yes"})),
    );
    assert_invalid(
        MANIFEST,
        &with_input(json!({"key": "mode", "label": "模式", "type": "select", "default": "a"})),
    );
    // file/directory default must be a local drive absolute path (no UNC/device/relative)
    assert_invalid(
        MANIFEST,
        &with_input(json!({"key": "dir", "label": "目录", "type": "directory", "default": "\\\\server\\share\\x"})),
    );
    assert_invalid(
        MANIFEST,
        &with_input(json!({"key": "dir", "label": "目录", "type": "directory", "default": "\\\\.\\pipe\\x"})),
    );
    assert_invalid(
        MANIFEST,
        &with_input(json!({"key": "dir", "label": "目录", "type": "directory", "default": "relative/path"})),
    );
    assert_valid(
        MANIFEST,
        &with_input(json!({"key": "dir", "label": "目录", "type": "directory", "default": "D:\\Downloads"})),
    );
    // string bounds
    assert_invalid(
        MANIFEST,
        &with_input(json!({"key": "s", "label": "串", "type": "string", "maxLength": 4097})),
    );
    assert_invalid(
        MANIFEST,
        &with_input(json!({"key": "s", "label": "串", "type": "text", "maxLength": 32769})),
    );
    assert_invalid(
        MANIFEST,
        &with_input(json!({"key": "s", "label": "串", "type": "string", "pattern": "x".repeat(257)})),
    );
    // select requires options
    assert_invalid(
        MANIFEST,
        &with_input(json!({"key": "mode", "label": "模式", "type": "select"})),
    );
    // number step must be positive
    assert_invalid(
        MANIFEST,
        &with_input(json!({"key": "n", "label": "数", "type": "number", "step": 0})),
    );
}

#[test]
fn manifest_rejects_actions_on_task_or_service_and_bad_action_entries() {
    let mut task = valid_params_task_manifest();
    task["actions"] = json!([]);
    assert_invalid(MANIFEST, &task);

    let mut plugin = valid_plugin_manifest();
    plugin["actions"][0]["timeoutSeconds"] = json!(0);
    assert_invalid(MANIFEST, &plugin);

    let mut plugin2 = valid_plugin_manifest();
    plugin2["actions"][0]["id"] = json!("9bad");
    assert_invalid(MANIFEST, &plugin2);

    let too_many: Vec<Value> = (0..33)
        .map(|i| json!({
            "id": format!("action{i}"),
            "label": "动作",
            "executable": "python.exe"
        }))
        .collect();
    let mut plugin3 = valid_plugin_manifest();
    plugin3["actions"] = json!(too_many);
    assert_invalid(MANIFEST, &plugin3);
}

#[test]
fn manifest_permissions_boundaries() {
    // task/service cannot declare actions permission
    let mut task = valid_params_task_manifest();
    task["protocolVersion"] = json!("1.2");
    task["permissions"] = json!(["actions"]);
    assert_invalid(MANIFEST, &task);

    // unknown permission rejected; duplicates rejected
    let mut task2 = valid_params_task_manifest();
    task2["protocolVersion"] = json!("1.2");
    task2["permissions"] = json!(["root"]);
    assert_invalid(MANIFEST, &task2);

    let mut task3 = valid_params_task_manifest();
    task3["protocolVersion"] = json!("1.2");
    task3["permissions"] = json!(["notify", "notify"]);
    assert_invalid(MANIFEST, &task3);

    let mut task4 = valid_params_task_manifest();
    task4["protocolVersion"] = json!("1.2");
    task4["permissions"] = json!(["notify", "media.read", "ai.gateway"]);
    assert_valid(MANIFEST, &task4);
}

#[test]
fn manifest_plugin_contribution_boundaries() {
    // declarative needs actionId
    let mut no_action = valid_plugin_manifest();
    no_action["contributions"]["dashboardWidgets"][0]
        .as_object_mut()
        .unwrap()
        .remove("actionId");
    assert_invalid(MANIFEST, &no_action);

    // iframe forbids actionId/refreshSeconds; declarative forbids source/entry/path
    let mut iframe_action = valid_plugin_manifest();
    iframe_action["contributions"]["sidebarPages"][0]["actionId"] = json!("list_recent");
    assert_invalid(MANIFEST, &iframe_action);

    let mut declarative_entry = valid_plugin_manifest();
    declarative_entry["contributions"]["dashboardWidgets"][0]["entry"] = json!("index.html");
    assert_invalid(MANIFEST, &declarative_entry);

    // plugin detailTabs/detailActions require a non-empty target
    let mut tab = valid_plugin_manifest();
    tab["contributions"]["detailTabs"] = json!([
        {
            "id": "preview",
            "title": "预览",
            "renderer": "iframe",
            "source": "package",
            "entry": "detail.html"
        }
    ]);
    assert_invalid(MANIFEST, &tab);

    let mut tab_ok = valid_plugin_manifest();
    tab_ok["contributions"]["detailTabs"] = json!([
        {
            "id": "preview",
            "title": "预览",
            "renderer": "iframe",
            "source": "package",
            "entry": "detail.html",
            "target": { "manifestIds": ["home.example.downloader"] }
        }
    ]);
    assert_valid(MANIFEST, &tab_ok);

    let mut empty_target = valid_plugin_manifest();
    empty_target["contributions"]["detailActions"] = json!([
        {
            "id": "analyze",
            "label": "分析",
            "kind": "invoke_action",
            "actionId": "list_recent",
            "target": { "manifestIds": [] }
        }
    ]);
    assert_invalid(MANIFEST, &empty_target);

    // plugin cannot use service_ready_url; themes allowed
    let mut plugin_service_url = valid_plugin_manifest();
    plugin_service_url["contributions"]["sidebarPages"][0]["source"] = json!("service_ready_url");
    plugin_service_url["contributions"]["sidebarPages"][0]
        .as_object_mut()
        .unwrap()
        .remove("entry");
    plugin_service_url["contributions"]["sidebarPages"][0]["path"] = json!("/admin");
    assert_invalid(MANIFEST, &plugin_service_url);
}

#[test]
fn manifest_task_contribution_boundaries() {
    // task may only use package iframe and open_view detail actions
    let mut task = valid_params_task_manifest();
    task["protocolVersion"] = json!("1.2");
    task["contributions"] = json!({
        "sidebarPages": [
            { "id": "view", "title": "视图", "renderer": "iframe", "source": "package", "entry": "index.html" }
        ]
    });
    assert_valid(MANIFEST, &task);

    let mut task_service_url = valid_params_task_manifest();
    task_service_url["protocolVersion"] = json!("1.2");
    task_service_url["contributions"] = json!({
        "sidebarPages": [
            { "id": "view", "title": "视图", "renderer": "iframe", "source": "service_ready_url", "path": "/" }
        ]
    });
    assert_invalid(MANIFEST, &task_service_url);

    let mut task_declarative = valid_params_task_manifest();
    task_declarative["protocolVersion"] = json!("1.2");
    task_declarative["contributions"] = json!({
        "dashboardWidgets": [
            { "id": "w", "title": "卡片", "size": "sm", "renderer": "declarative", "actionId": "x" }
        ]
    });
    assert_invalid(MANIFEST, &task_declarative);

    let mut task_themes = valid_params_task_manifest();
    task_themes["protocolVersion"] = json!("1.2");
    task_themes["contributions"] = json!({ "themes": [] });
    assert_invalid(MANIFEST, &task_themes);

    let mut task_invoke = valid_params_task_manifest();
    task_invoke["protocolVersion"] = json!("1.2");
    task_invoke["contributions"] = json!({
        "detailActions": [
            { "id": "a", "label": "动作", "kind": "invoke_action", "actionId": "x" }
        ]
    });
    assert_invalid(MANIFEST, &task_invoke);
}

#[test]
fn manifest_structure2_dependencies_and_storage_requirements() {
    // serviceDependencies require plugin + capabilities permission
    let mut dep = valid_structure2_plugin_manifest();
    dep["permissions"] = json!(["actions", "storage"]);
    assert_invalid(MANIFEST, &dep);

    // storageVersion/storageMigrations require storage permission
    let mut storage = valid_structure2_plugin_manifest();
    storage["permissions"] = json!(["actions", "capabilities"]);
    assert_invalid(MANIFEST, &storage);
}

#[test]
fn manifest_rejects_invalid_capability_declarations() {
    let mut m = valid_structure2_task_manifest();
    m["requiredCapabilities"] = json!(["UI.BLOCKS@1.0"]);
    assert_invalid(MANIFEST, &m);

    let mut m2 = valid_structure2_task_manifest();
    m2["minProtocolVersion"] = json!("1.3.0");
    assert_invalid(MANIFEST, &m2);
}

// ---------------------------------------------------------------------------
// runtime-context.schema.json — mutex, triggers, negotiation and time formats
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
fn runtime_context_valid_task_11_example() {
    assert_valid(RUNTIME_CONTEXT, &task_runtime_context_11());
}

#[test]
fn runtime_context_valid_task_12_caller_examples() {
    assert_valid(RUNTIME_CONTEXT, &task_runtime_context_12_mcp());

    let mut plugin_src = task_runtime_context_12_mcp();
    plugin_src["trigger"] = json!({
        "type": "plugin",
        "caller": {
            "type": "plugin",
            "id": "work.internal.media-studio",
            "name": "本地 AI 媒体工作台"
        }
    });
    assert_valid(RUNTIME_CONTEXT, &plugin_src);
}

#[test]
fn runtime_context_valid_13_negotiated_examples() {
    assert_valid(RUNTIME_CONTEXT, &task_runtime_context_13());
    assert_valid(RUNTIME_CONTEXT, &service_runtime_context_13());
}

#[test]
fn runtime_context_valid_plugin_action_example() {
    assert_valid(RUNTIME_CONTEXT, &plugin_action_context());
}

#[test]
fn runtime_context_rejects_invalid_time_formats() {
    // Format assertions are enabled: bad RFC 3339 timestamps must be rejected.
    let mut bad_started = task_runtime_context();
    bad_started["startedAt"] = json!("2026-13-45T99:99:99Z");
    assert_invalid(RUNTIME_CONTEXT, &bad_started);

    let mut no_offset = task_runtime_context();
    no_offset["startedAt"] = json!("2026-11-12T04:00:00");
    assert_invalid(RUNTIME_CONTEXT, &no_offset);

    let mut bad_scheduled = task_runtime_context_11();
    bad_scheduled["trigger"]["scheduledAt"] = json!("tomorrow 04:00");
    assert_invalid(RUNTIME_CONTEXT, &bad_scheduled);

    let mut missing_scheduled = task_runtime_context();
    missing_scheduled["trigger"] = json!({ "type": "schedule" });
    assert_invalid(RUNTIME_CONTEXT, &missing_scheduled);

    let mut manual_with_scheduled = task_runtime_context();
    manual_with_scheduled["trigger"] = json!({
        "type": "manual",
        "scheduledAt": "2026-11-12T04:00:00Z"
    });
    assert_invalid(RUNTIME_CONTEXT, &manual_with_scheduled);
}

#[test]
fn runtime_context_rejects_cross_kind_triggers() {
    // task only: manual, schedule, api, mcp, plugin
    let mut task_auto = task_runtime_context();
    task_auto["trigger"] = json!({ "type": "auto-start" });
    assert_invalid(RUNTIME_CONTEXT, &task_auto);

    let mut task_restart = task_runtime_context();
    task_restart["trigger"] = json!({ "type": "restart" });
    assert_invalid(RUNTIME_CONTEXT, &task_restart);

    let mut task_plugin_action = task_runtime_context();
    task_plugin_action["protocolVersion"] = json!("1.2");
    task_plugin_action["trigger"] = json!({ "type": "plugin-action" });
    assert_invalid(RUNTIME_CONTEXT, &task_plugin_action);

    // service only: manual, auto-start, restart, api, mcp, plugin
    let mut service_schedule = service_runtime_context();
    service_schedule["trigger"] = json!({
        "type": "schedule",
        "scheduledAt": "2026-11-12T04:00:00Z"
    });
    assert_invalid(RUNTIME_CONTEXT, &service_schedule);

    let mut service_plugin_action = service_runtime_context();
    service_plugin_action["protocolVersion"] = json!("1.2");
    service_plugin_action["trigger"] = json!({ "type": "plugin-action" });
    assert_invalid(RUNTIME_CONTEXT, &service_plugin_action);

    // plugin action only: plugin-action
    let mut plugin_manual = plugin_action_context();
    plugin_manual["trigger"] = json!({ "type": "manual" });
    assert_invalid(RUNTIME_CONTEXT, &plugin_manual);

    let mut plugin_caller = plugin_action_context();
    plugin_caller["trigger"] = json!({
        "type": "plugin-action",
        "caller": { "id": "x", "name": "x" }
    });
    assert_invalid(RUNTIME_CONTEXT, &plugin_caller);
}

#[test]
fn runtime_context_rejects_trigger_version_gates() {
    let mut api_10 = task_runtime_context();
    api_10["trigger"] = json!({ "type": "api", "caller": { "id": "caller_1", "name": "n" } });
    assert_invalid(RUNTIME_CONTEXT, &api_10);

    let mut mcp_10 = task_runtime_context();
    mcp_10["trigger"] = json!({ "type": "mcp", "caller": { "id": "caller_1", "name": "n" } });
    assert_invalid(RUNTIME_CONTEXT, &mcp_10);

    let mut api_11 = task_runtime_context();
    api_11["protocolVersion"] = json!("1.1");
    api_11["trigger"] = json!({ "type": "api", "caller": { "id": "caller_1", "name": "n" } });
    assert_valid(RUNTIME_CONTEXT, &api_11);

    let mut api_11_typed_caller = api_11.clone();
    api_11_typed_caller["trigger"]["caller"]["type"] = json!("external_caller");
    assert_invalid(RUNTIME_CONTEXT, &api_11_typed_caller);

    let mut plugin_11 = task_runtime_context();
    plugin_11["protocolVersion"] = json!("1.1");
    plugin_11["trigger"] = json!({
        "type": "plugin",
        "caller": { "id": "plugin:work.internal.media-studio", "name": "插件" }
    });
    assert_invalid(RUNTIME_CONTEXT, &plugin_11);

    let mut api_12_no_type = task_runtime_context_12_mcp();
    api_12_no_type["trigger"] = json!({ "type": "api", "caller": { "id": "caller_1", "name": "n" } });
    assert_invalid(RUNTIME_CONTEXT, &api_12_no_type);

    let mut api_12_ok = api_12_no_type.clone();
    api_12_ok["trigger"]["caller"]["type"] = json!("external_caller");
    assert_valid(RUNTIME_CONTEXT, &api_12_ok);
}

#[test]
fn runtime_context_rejects_context_field_mixing() {
    let mut task_missing_execution = task_runtime_context();
    task_missing_execution.as_object_mut().unwrap().remove("execution");
    assert_invalid(RUNTIME_CONTEXT, &task_missing_execution);

    let mut task_with_service = task_runtime_context();
    task_with_service["service"] = json!({
        "sessionId": "019ac19c-8cbb-72c1-804f-a0a7af713878",
        "recoveryChainId": "019ac19c-a4b0-76b1-ab4b-e59c2f90181a",
        "restartAttempt": 0
    });
    assert_invalid(RUNTIME_CONTEXT, &task_with_service);

    let mut task_with_action = task_runtime_context();
    task_with_action["action"] = json!({
        "id": "generate",
        "slot": "sidebarPage:studio",
        "payload": {},
        "targetRegistrationId": null
    });
    assert_invalid(RUNTIME_CONTEXT, &task_with_action);

    let mut service_with_execution = service_runtime_context();
    service_with_execution["execution"] = json!({
        "id": "019ac19c-7f43-70ea-8177-67510f9bb454",
        "attempt": 1
    });
    assert_invalid(RUNTIME_CONTEXT, &service_with_execution);

    let mut service_missing_service = service_runtime_context();
    service_missing_service.as_object_mut().unwrap().remove("service");
    assert_invalid(RUNTIME_CONTEXT, &service_missing_service);

    let mut service_with_inputs = service_runtime_context();
    service_with_inputs["protocolVersion"] = json!("1.1");
    service_with_inputs["inputs"] = json!({});
    assert_invalid(RUNTIME_CONTEXT, &service_with_inputs);

    let mut service_with_action = service_runtime_context();
    service_with_action["action"] = json!({
        "id": "generate",
        "slot": "sidebarPage:studio",
        "payload": {},
        "targetRegistrationId": null
    });
    assert_invalid(RUNTIME_CONTEXT, &service_with_action);

    let mut plugin_missing_action = plugin_action_context();
    plugin_missing_action.as_object_mut().unwrap().remove("action");
    assert_invalid(RUNTIME_CONTEXT, &plugin_missing_action);

    let mut plugin_with_execution = plugin_action_context();
    plugin_with_execution["execution"] = json!({
        "id": "019ac19c-7f43-70ea-8177-67510f9bb454",
        "attempt": 1
    });
    assert_invalid(RUNTIME_CONTEXT, &plugin_with_execution);

    let mut plugin_with_service = plugin_action_context();
    plugin_with_service["service"] = json!({
        "sessionId": "019ac19c-8cbb-72c1-804f-a0a7af713878",
        "recoveryChainId": "019ac19c-a4b0-76b1-ab4b-e59c2f90181a",
        "restartAttempt": 0
    });
    assert_invalid(RUNTIME_CONTEXT, &plugin_with_service);

    let mut plugin_with_inputs = plugin_action_context();
    plugin_with_inputs["inputs"] = json!({});
    assert_invalid(RUNTIME_CONTEXT, &plugin_with_inputs);
}

#[test]
fn runtime_context_rejects_inputs_and_gateway_below_11() {
    let mut legacy_inputs = task_runtime_context();
    legacy_inputs["inputs"] = json!({ "quality": "1080p" });
    assert_invalid(RUNTIME_CONTEXT, &legacy_inputs);

    let mut legacy_gateway = task_runtime_context();
    legacy_gateway["aiGateway"] = json!({
        "baseUrl": "http://127.0.0.1:17890/v1",
        "allowedModels": ["fast"]
    });
    assert_invalid(RUNTIME_CONTEXT, &legacy_gateway);

    let mut service_gateway = service_runtime_context();
    service_gateway["protocolVersion"] = json!("1.1");
    service_gateway["aiGateway"] = json!({
        "baseUrl": "http://127.0.0.1:17890/v1",
        "allowedModels": []
    });
    assert_valid(RUNTIME_CONTEXT, &service_gateway);
}

#[test]
fn runtime_context_inputs_runtime_value_types() {
    let mut ctx = task_runtime_context_11();
    ctx["inputs"]["overwrite"] = json!(false);
    assert_valid(RUNTIME_CONTEXT, &ctx);

    // non-provided values are omitted, never null/objects/arrays
    for bad in [json!(null), json!({"x": 1}), json!([1])] {
        let mut invalid = task_runtime_context_11();
        invalid["inputs"]["nested"] = bad;
        assert_invalid(RUNTIME_CONTEXT, &invalid);
    }
}

#[test]
fn runtime_context_negotiated_requirements() {
    // Core >= 1.3 requires negotiated and execution.requestId for tasks
    let mut missing_negotiated = task_runtime_context_13();
    missing_negotiated.as_object_mut().unwrap().remove("negotiated");
    assert_invalid(RUNTIME_CONTEXT, &missing_negotiated);

    let mut missing_request = task_runtime_context_13();
    missing_request["execution"]
        .as_object_mut()
        .unwrap()
        .remove("requestId");
    assert_invalid(RUNTIME_CONTEXT, &missing_request);

    // Older core does not add negotiated or requestId
    let mut old_negotiated = task_runtime_context_12_mcp();
    old_negotiated["negotiated"] = json!({
        "core": "1.2",
        "capabilities": [],
        "missingOptional": []
    });
    assert_invalid(RUNTIME_CONTEXT, &old_negotiated);

    let mut old_request = task_runtime_context_12_mcp();
    old_request["execution"]["requestId"] = json!("req_A");
    assert_invalid(RUNTIME_CONTEXT, &old_request);

    let mut bad_negotiated = task_runtime_context_13();
    bad_negotiated["negotiated"] = json!({
        "core": "1.3",
        "capabilities": "ui.blocks@1.0",
        "missingOptional": []
    });
    assert_invalid(RUNTIME_CONTEXT, &bad_negotiated);

    // plugin action needs Core >= 1.2; >= 1.3 also carries negotiated
    let mut plugin_11 = plugin_action_context();
    plugin_11["protocolVersion"] = json!("1.1");
    assert_invalid(RUNTIME_CONTEXT, &plugin_11);

    let mut plugin_13 = plugin_action_context();
    plugin_13["protocolVersion"] = json!("1.3");
    plugin_13["negotiated"] = json!({
        "core": "1.3",
        "capabilities": ["ui.blocks@1.0"],
        "missingOptional": []
    });
    assert_valid(RUNTIME_CONTEXT, &plugin_13);
}

#[test]
fn runtime_context_plugin_action_shape() {
    let mut bad_id = plugin_action_context();
    bad_id["action"]["id"] = json!("9bad");
    assert_invalid(RUNTIME_CONTEXT, &bad_id);

    let mut bad_slot = plugin_action_context();
    bad_slot["action"]["slot"] = json!("iframe:studio");
    assert_invalid(RUNTIME_CONTEXT, &bad_slot);

    let mut bad_payload = plugin_action_context();
    bad_payload["action"]["payload"] = json!(["not", "an", "object"]);
    assert_invalid(RUNTIME_CONTEXT, &bad_payload);

    let mut target = plugin_action_context();
    target["action"]["targetRegistrationId"] = json!("019ac200-1122-7000-8000-000000000001");
    assert_valid(RUNTIME_CONTEXT, &target);

    let mut detail_action = plugin_action_context();
    detail_action["action"]["slot"] = json!("detailAction:analyze-last-run");
    detail_action["action"]["targetRegistrationId"] = json!("019ac200-1122-7000-8000-000000000001");
    assert_valid(RUNTIME_CONTEXT, &detail_action);
}

// ---------------------------------------------------------------------------
// events/*.schema.json (base events kept compatible)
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
    assert_valid(EVENT_UI_BLOCKS, &valid_ui_blocks_event());
}

#[test]
fn events_reject_wrong_field_types() {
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
    assert_invalid(
        EVENT_RESULT,
        &json!({"type": "result", "items": [{"label": "嵌套", "value": {}}]}),
    );
}

#[test]
fn events_reject_non_http_link_url() {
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
// events/ui-blocks.schema.json (PMSP 1.2)
// ---------------------------------------------------------------------------

#[test]
fn ui_blocks_valid_append_default_and_clear_replace() {
    assert_valid(
        EVENT_UI_BLOCKS,
        &json!({
            "type": "ui.blocks",
            "blocks": [{ "kind": "text", "text": "处理完成" }]
        }),
    );
    // replace with [] clears the section
    assert_valid(
        EVENT_UI_BLOCKS,
        &json!({
            "type": "ui.blocks",
            "sectionId": "gallery",
            "mode": "replace",
            "blocks": []
        }),
    );
}

#[test]
fn ui_blocks_rejects_append_empty_and_oversized_blocks() {
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({ "type": "ui.blocks", "blocks": [] }),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({ "type": "ui.blocks", "mode": "append", "blocks": [] }),
    );
    let blocks: Vec<Value> = (0..51)
        .map(|i| json!({ "kind": "text", "text": format!("line {i}") }))
        .collect();
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({ "type": "ui.blocks", "blocks": blocks }),
    );
}

#[test]
fn ui_blocks_rejects_unknown_kind_and_bad_fields() {
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({ "type": "ui.blocks", "blocks": [{ "kind": "html", "content": "<b>x</b>" }] }),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({ "type": "ui.blocks", "blocks": [{ "kind": "heading", "level": 4, "text": "x" }] }),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({ "type": "ui.blocks", "mode": "merge", "blocks": [{ "kind": "text", "text": "x" }] }),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({ "type": "ui.blocks", "sectionId": "s".repeat(65), "blocks": [{ "kind": "text", "text": "x" }] }),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({ "type": "ui.blocks", "blocks": [{ "kind": "text", "text": "x".repeat(4001) }] }),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({ "type": "ui.blocks", "blocks": [{ "kind": "markdown", "content": "x".repeat(8001) }] }),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({ "type": "ui.blocks", "blocks": [{ "kind": "alert", "level": "fatal", "message": "x" }] }),
    );
}

#[test]
fn ui_blocks_table_and_chart_boundaries() {
    // cells only scalar; rows are objects
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({
            "type": "ui.blocks",
            "blocks": [{
                "kind": "table",
                "columns": [{ "key": "a", "label": "A" }],
                "rows": [{ "a": { "nested": true } }]
            }]
        }),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({
            "type": "ui.blocks",
            "blocks": [{
                "kind": "table",
                "columns": [{ "key": "a", "label": "A" }],
                "rows": [["not", "an", "object"]]
            }]
        }),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({
            "type": "ui.blocks",
            "blocks": [{
                "kind": "chart",
                "chartType": "line",
                "labels": ["a"],
                "series": [{ "name": "s", "values": ["1"] }]
            }]
        }),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({
            "type": "ui.blocks",
            "blocks": [{
                "kind": "chart",
                "chartType": "pie",
                "labels": [],
                "series": []
            }]
        }),
    );
}

#[test]
fn ui_blocks_media_gallery_path_boundaries() {
    for bad in [
        "\\\\server\\share\\a.png",
        "\\\\.\\pipe\\a.png",
        "relative/a.png",
    ] {
        assert_invalid(
            EVENT_UI_BLOCKS,
            &json!({
                "type": "ui.blocks",
                "blocks": [{
                    "kind": "media-gallery",
                    "items": [{ "mediaType": "image", "path": bad }]
                }]
            }),
        );
    }
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({
            "type": "ui.blocks",
            "blocks": [{
                "kind": "media-gallery",
                "columns": 5,
                "items": [{ "mediaType": "image", "path": "D:\\Outputs\\a.png" }]
            }]
        }),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({
            "type": "ui.blocks",
            "blocks": [{
                "kind": "media-gallery",
                "items": [{ "mediaType": "gif", "path": "D:\\Outputs\\a.gif" }]
            }]
        }),
    );
}

#[test]
fn ui_blocks_form_and_actions_boundaries() {
    // inline form fields reuse the inputs contract
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({
            "type": "ui.blocks",
            "blocks": [{
                "kind": "form",
                "formId": "form_1",
                "fields": [{ "key": "bad-key", "label": "x", "type": "string" }],
                "onSubmit": { "kind": "invoke_action", "targetId": "generate" }
            }]
        }),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({
            "type": "ui.blocks",
            "blocks": [{
                "kind": "form",
                "formId": "form_1",
                "fields": [{ "key": "token", "label": "令牌", "type": "string", "secret": true, "default": "x" }],
                "onSubmit": { "kind": "run_task", "targetId": "home.example.backup" }
            }]
        }),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({
            "type": "ui.blocks",
            "blocks": [{
                "kind": "form",
                "formId": "form_1",
                "fields": [{ "key": "prompt", "label": "提示词", "type": "text" }],
                "onSubmit": { "kind": "open_url", "targetId": "x" }
            }]
        }),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({
            "type": "ui.blocks",
            "blocks": [{
                "kind": "form",
                "formId": "form_1",
                "fields": [{ "key": "prompt", "label": "提示词", "type": "text" }],
                "onSubmit": { "kind": "run_task", "targetId": "X" }
            }]
        }),
    );

    // action union boundaries
    let action_block = |action: Value| {
        json!({
            "type": "ui.blocks",
            "blocks": [{
                "kind": "actions",
                "items": [{ "label": "操作", "action": action }]
            }]
        })
    };
    assert_invalid(
        EVENT_UI_BLOCKS,
        &action_block(json!({ "kind": "open_url", "url": "ftp://example.com/x" })),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &action_block(json!({ "kind": "open_url", "url": format!("https://example.com/{}", "x".repeat(2048)) })),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &action_block(json!({ "kind": "copy_text", "text": "x".repeat(16385) })),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &action_block(json!({ "kind": "invoke_action", "actionId": "9bad" })),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &action_block(json!({ "kind": "open_view", "viewId": "bad view" })),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &action_block(json!({ "kind": "run_task", "targetId": "AB" })),
    );
    assert_invalid(
        EVENT_UI_BLOCKS,
        &json!({
            "type": "ui.blocks",
            "blocks": [{
                "kind": "actions",
                "items": []
            }]
        }),
    );
    assert_valid(
        EVENT_UI_BLOCKS,
        &action_block(json!({ "kind": "open_view", "viewId": "studio" })),
    );
}

// ---------------------------------------------------------------------------
// config-export/v1.schema.json (legacy read path stays readable)
// ---------------------------------------------------------------------------

#[test]
fn config_export_v1_valid_example_is_still_readable() {
    assert_valid(CONFIG_EXPORT_V1, &valid_config_export_v1());
}

#[test]
fn config_export_v1_rejects_format_version_2() {
    let mut export = valid_config_export_v1();
    export["formatVersion"] = json!(2);
    assert_invalid(CONFIG_EXPORT_V1, &export);
}

#[test]
fn config_export_v1_rejects_max_retries_above_limit() {
    let mut export = valid_config_export_v1();
    export["registrations"][0]["taskPolicy"]["maxRetries"] = json!(11);
    assert_invalid(CONFIG_EXPORT_V1, &export);
}

#[test]
fn config_export_v1_rejects_non_scalar_unknown_settings() {
    // v1 settings only tolerate simple scalars for unknown keys.
    let mut export = valid_config_export_v1();
    export["settings"]["futureNestedSetting"] = json!({ "nested": true });
    assert_invalid(CONFIG_EXPORT_V1, &export);

    let mut export_array = valid_config_export_v1();
    export_array["settings"]["futureListSetting"] = json!([1, 2]);
    assert_invalid(CONFIG_EXPORT_V1, &export_array);

    let mut scalar_ok = valid_config_export_v1();
    scalar_ok["settings"]["futureScalarSetting"] = json!("ok");
    assert_valid(CONFIG_EXPORT_V1, &scalar_ok);
}

// ---------------------------------------------------------------------------
// config-export/v3.schema.json (redacted export, new theme policy)
// ---------------------------------------------------------------------------

#[test]
fn config_export_v3_valid_example() {
    assert_valid(CONFIG_EXPORT_V3, &valid_config_export_v3());
}

#[test]
fn config_export_v3_rejects_old_or_unsupported_format_version() {
    for version in [1, 2, 4] {
        let mut export = valid_config_export_v3();
        export["formatVersion"] = json!(version);
        assert_invalid(CONFIG_EXPORT_V3, &export);
    }
}

#[test]
fn config_export_v3_theme_and_density_policy() {
    // New theme IDs: system, the two built-ins, or plugin:<manifestId>:<themeId>.
    for theme in [
        "system",
        "notion-linear",
        "cyberpunk-2077",
        "plugin:work.internal.media-studio:nord-dark",
    ] {
        let mut export = valid_config_export_v3();
        export["settings"]["theme"] = json!(theme);
        assert_valid(CONFIG_EXPORT_V3, &export);
    }

    // Legacy prototype theme is not exported by format 3 anymore.
    let mut legacy = valid_config_export_v3();
    legacy["settings"]["theme"] = json!("tokyo-night");
    assert_invalid(CONFIG_EXPORT_V3, &legacy);

    let mut bad_density = valid_config_export_v3();
    bad_density["settings"]["density"] = json!("cozy");
    assert_invalid(CONFIG_EXPORT_V3, &bad_density);

    let mut bad_preferred = valid_config_export_v3();
    bad_preferred["settings"]["preferredDarkTheme"] = json!("system");
    assert_invalid(CONFIG_EXPORT_V3, &bad_preferred);
}

#[test]
fn config_export_v3_requires_redaction_markers_and_forbids_credentials() {
    // channels / providers / external callers must be marked redacted
    let mut channel_missing = valid_config_export_v3();
    channel_missing["settings"]["notificationChannels"][1]
        .as_object_mut()
        .unwrap()
        .remove("credentialsRedacted");
    assert_invalid(CONFIG_EXPORT_V3, &channel_missing);

    let mut channel_false = valid_config_export_v3();
    channel_false["settings"]["notificationChannels"][1]["credentialsRedacted"] = json!(false);
    assert_invalid(CONFIG_EXPORT_V3, &channel_false);

    let mut provider_missing = valid_config_export_v3();
    provider_missing["settings"]["aiProviders"][0]
        .as_object_mut()
        .unwrap()
        .remove("credentialsRedacted");
    assert_invalid(CONFIG_EXPORT_V3, &provider_missing);

    let mut caller_missing = valid_config_export_v3();
    caller_missing["settings"]["externalCallers"][0]
        .as_object_mut()
        .unwrap()
        .remove("credentialsRedacted");
    assert_invalid(CONFIG_EXPORT_V3, &caller_missing);

    // plaintext / DPAPI ciphertext / token hashes are never accepted
    for secret_key in ["token", "secret", "token_hash", "dpapiCiphertext"] {
        let mut channel = valid_config_export_v3();
        channel["settings"]["notificationChannels"][1][secret_key] = json!("plaintext");
        assert_invalid(CONFIG_EXPORT_V3, &channel);

        let mut caller = valid_config_export_v3();
        caller["settings"]["externalCallers"][0][secret_key] = json!("hash");
        assert_invalid(CONFIG_EXPORT_V3, &caller);
    }

    let mut provider_key = valid_config_export_v3();
    provider_key["settings"]["aiProviders"][0]["apiKey"] = json!("sk-test");
    assert_invalid(CONFIG_EXPORT_V3, &provider_key);

    let mut params_token = valid_config_export_v3();
    params_token["settings"]["notificationChannels"][1]["params"]["token"] = json!("abc");
    assert_invalid(CONFIG_EXPORT_V3, &params_token);

    let mut root_secret = valid_config_export_v3();
    root_secret["token_hash"] = json!("abc");
    assert_invalid(CONFIG_EXPORT_V3, &root_secret);
}

#[test]
fn config_export_v3_forbids_runtime_and_local_only_fields() {
    // devUiUrl and plugin KV are never exported
    let mut dev = valid_config_export_v3();
    dev["registrations"][1]["devUiUrl"] = json!("http://127.0.0.1:5173");
    assert_invalid(CONFIG_EXPORT_V3, &dev);

    let mut kv = valid_config_export_v3();
    kv["registrations"][1]["pluginKv"] = json!({ "key": "value" });
    assert_invalid(CONFIG_EXPORT_V3, &kv);

    // history / logs / gateway ledger / artifacts are not part of config export
    for root_key in ["logs", "history", "gatewayAuditLedger", "artifacts"] {
        let mut export = valid_config_export_v3();
        export[root_key] = json!([]);
        assert_invalid(CONFIG_EXPORT_V3, &export);
    }

    // gateway listening address is locked to loopback
    let mut bad_host = valid_config_export_v3();
    bad_host["settings"]["gateway"]["listenHost"] = json!("0.0.0.0");
    assert_invalid(CONFIG_EXPORT_V3, &bad_host);
}

#[test]
fn config_export_v3_grant_principal_serialization() {
    // plugin principals serialize by manifest id, never by internal UUID
    let mut internal_id = valid_config_export_v3();
    internal_id["registrations"][0]["grants"][1]["principalId"] =
        json!("019ac200-1122-7000-8000-000000000001");
    assert_invalid(CONFIG_EXPORT_V3, &internal_id);

    let mut missing_manifest_id = valid_config_export_v3();
    missing_manifest_id["registrations"][0]["grants"][1]
        .as_object_mut()
        .unwrap()
        .remove("principalManifestId");
    assert_invalid(CONFIG_EXPORT_V3, &missing_manifest_id);

    let mut missing_grants = valid_config_export_v3();
    missing_grants["registrations"][0]["grants"][0]
        .as_object_mut()
        .unwrap()
        .remove("grants");
    assert_invalid(CONFIG_EXPORT_V3, &missing_grants);

    let mut non_bool_grant = valid_config_export_v3();
    non_bool_grant["registrations"][0]["grants"][0]["grants"]["stop"] = json!("no");
    assert_invalid(CONFIG_EXPORT_V3, &non_bool_grant);

    let mut bad_target = valid_config_export_v3();
    bad_target["registrations"][1]["authorizedTargets"][0]["target"]["manifestIds"] = json!([]);
    assert_invalid(CONFIG_EXPORT_V3, &bad_target);

    let mut bad_root = valid_config_export_v3();
    bad_root["registrations"][0]["allowedMediaRoots"] = json!(["\\\\server\\share"]);
    assert_invalid(CONFIG_EXPORT_V3, &bad_root);
}

#[test]
fn config_export_v3_extended_notification_gateway_and_caller_fields() {
    let mut export = valid_config_export_v3();
    export["settings"]["notificationChannels"][1]["timeoutSeconds"] = json!(15);
    export["settings"]["notificationRoutes"][0]["enabled"] = json!(true);
    export["settings"]["notificationRoutes"][0]["sortOrder"] = json!(5);
    export["settings"]["notificationRoutes"][0]["sourceScope"] = json!("registrations");
    export["settings"]["notificationRoutes"][0]["sourceRegistrationManifestIds"] =
        json!(["home.example.downloader"]);
    export["settings"]["aiProviders"][0]["timeoutSeconds"] = json!(30);
    export["settings"]["aiProviders"][0]["models"] = json!(["qwen2.5:7b"]);
    export["settings"]["modelRoutes"][0]["enabled"] = json!(true);
    export["settings"]["externalCallers"][0]["defaultModel"] = json!("fast");
    export["settings"]["externalCallers"][0]["allowedModels"] = json!(["fast"]);
    export["settings"]["externalCallers"][0]["maxConcurrentStreams"] = json!(2);
    export["settings"]["externalCallers"][0]["rpmLimit"] = json!(10);
    export["settings"]["externalCallers"][0]["dailyRequestLimit"] = json!(100);
    export["settings"]["externalCallers"][0]["dailyTokenLimit"] = json!(500);
    export["settings"]["externalCallers"][0]["maxTokensPerRequest"] = json!(1024);
    assert_valid(CONFIG_EXPORT_V3, &export);

    let mut bad_timeout = valid_config_export_v3();
    bad_timeout["settings"]["aiProviders"][0]["timeoutSeconds"] = json!(0);
    assert_invalid(CONFIG_EXPORT_V3, &bad_timeout);

    let mut bad_provider_models = valid_config_export_v3();
    bad_provider_models["settings"]["aiProviders"][0]["models"] = json!([""]);
    assert_invalid(CONFIG_EXPORT_V3, &bad_provider_models);

    let mut bad_model_route_enabled = valid_config_export_v3();
    bad_model_route_enabled["settings"]["modelRoutes"][0]["enabled"] = json!("enabled");
    assert_invalid(CONFIG_EXPORT_V3, &bad_model_route_enabled);

    let mut bad_route_scope = valid_config_export_v3();
    bad_route_scope["settings"]["notificationRoutes"][0]["sourceScope"] = json!("everything");
    assert_invalid(CONFIG_EXPORT_V3, &bad_route_scope);

    let mut bad_route_sort = valid_config_export_v3();
    bad_route_sort["settings"]["notificationRoutes"][0]["sortOrder"] = json!(1.5);
    assert_invalid(CONFIG_EXPORT_V3, &bad_route_sort);

    let mut bad_route_manifest_ref = valid_config_export_v3();
    bad_route_manifest_ref["settings"]["notificationRoutes"][0]
        ["sourceRegistrationManifestIds"] = json!(["Bad ID"]);
    assert_invalid(CONFIG_EXPORT_V3, &bad_route_manifest_ref);

    let mut bad_caller_limit = valid_config_export_v3();
    bad_caller_limit["settings"]["externalCallers"][0]["maxConcurrentStreams"] = json!(65);
    assert_invalid(CONFIG_EXPORT_V3, &bad_caller_limit);

    let mut bad_caller_daily = valid_config_export_v3();
    bad_caller_daily["settings"]["externalCallers"][0]["dailyRequestLimit"] = json!(-1);
    assert_invalid(CONFIG_EXPORT_V3, &bad_caller_daily);
}

#[test]
fn config_export_v3_rejects_oversized_or_bad_policies() {
    let mut retries = valid_config_export_v3();
    retries["registrations"][0]["taskPolicy"]["maxRetries"] = json!(11);
    assert_invalid(CONFIG_EXPORT_V3, &retries);

    let mut parallel = valid_config_export_v3();
    parallel["registrations"][0]["taskPolicy"]["maxParallelExecutions"] = json!(17);
    assert_invalid(CONFIG_EXPORT_V3, &parallel);

    let mut gateway_port = valid_config_export_v3();
    gateway_port["settings"]["gateway"]["port"] = json!(80);
    assert_invalid(CONFIG_EXPORT_V3, &gateway_port);

    let mut bad_time = valid_config_export_v3();
    bad_time["exportedAt"] = json!("not-a-timestamp");
    assert_invalid(CONFIG_EXPORT_V3, &bad_time);

    let mut bad_plugin = valid_config_export_v3();
    bad_plugin["registrations"][1]["grantedPermissions"] = json!(["root"]);
    assert_invalid(CONFIG_EXPORT_V3, &bad_plugin);
}
