# 家庭 PC 软件助手 (Personal Manager) 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 构建一个基于 Tauri 2 + Rust + React + TypeScript 的本地 Windows“脚本运行容器 + 管理 UI + 通知中心”，实现外部脚本包登记、PMSP 协议解析、Windows Job Object 进程生命周期监督、任务调度/重试、网页服务就绪管理/自动重启、双主题（Tokyo Night / Notion-Linear）管理 UI 及配置导入导出。

**Architecture:** 严格遵循自外向内的分层解耦架构：表现层（React + CSS 变量双主题）通过类型化 IPC 与 Tauri 适配器通信；应用层调度用例与读模型生成；纯领域层驱动任务与服务状态机、Cron 方言解析及重试退避；协议子系统负责纯文本分帧、JSON Schema 校验与 PMSP 事件解析；运行时层（ProcessSupervisor 与 Scheduler）结合 Windows Job Object 实现安全的进程创建、挂起赋值、协作取消与树状强杀。

**Tech Stack:** Tauri 2, Rust (Tokio, Rusqlite, Windows Crate, Tracing, Chrono, Cron), React 18, TypeScript (Strict), Vite, Lucide Icons, Vitest.

---

## 文件结构规划

```text
PersonalManager/
├── schemas/
│   ├── pmsp/v1/
│   │   ├── manifest.schema.json
│   │   ├── runtime-context.schema.json
│   │   └── events/
│   │       ├── status.schema.json
│   │       ├── progress.schema.json
│   │       ├── result.schema.json
│   │       ├── link.schema.json
│   │       ├── artifact.schema.json
│   │       ├── notify.schema.json
│   │       └── service-ready.schema.json
│   └── config-export/
│       └── v1.schema.json
├── resources/
│   └── fonts/
│       └── SarasaMonoSC-Regular.woff2
├── docs/
│   └── delivery/
│       └── install-state-checklist.md
├── fixtures/
│   ├── task-demo/
│   │   ├── manifest.json
│   │   └── run.cmd
│   ├── service-demo/
│   │   ├── manifest.json
│   │   └── server.cmd
│   ├── protocol-edge/
│   │   ├── manifest.json
│   │   └── edge.cmd
│   ├── task-stubborn/
│   │   ├── manifest.json
│   │   └── stubborn.cmd
│   ├── service-never-ready/
│   │   ├── manifest.json
│   │   └── never_ready.cmd
│   └── task-flood/
│       ├── manifest.json
│       └── flood.cmd
├── src-tauri/
│   ├── Cargo.toml
│   ├── tauri.conf.json
│   ├── capabilities/
│   │   └── default.json
│   ├── build.rs
│   ├── migrations/
│   │   └── 0001_initial_schema.sql
│   └── src/
│       ├── lib.rs
│       ├── main.rs
│       ├── domain/
│       │   ├── mod.rs
│       │   ├── types.rs
│       │   ├── task_state.rs
│       │   ├── service_state.rs
│       │   └── schedule.rs
│       ├── protocol/
│       │   ├── mod.rs
│       │   ├── framer.rs
│       │   ├── event_parser.rs
│       │   ├── manifest_loader.rs
│       │   ├── path_resolver.rs
│       │   └── context_builder.rs
│       ├── infrastructure/
│       │   ├── mod.rs
│       │   ├── db.rs
│       │   ├── log_store.rs
│       │   ├── activity_store.rs
│       │   └── notifications.rs
│       ├── platform/
│       │   ├── mod.rs
│       │   └── windows/
│       │       ├── mod.rs
│       │       └── job_object.rs
│       ├── runtime/
│       │   ├── mod.rs
│       │   ├── process_supervisor.rs
│       │   ├── task_coordinator.rs
│       │   ├── service_supervisor.rs
│       │   ├── recovery_coordinator.rs
│       │   ├── scheduler.rs
│       │   └── output_pipeline.rs
│       ├── application/
│       │   ├── mod.rs
│       │   ├── read_models.rs
│       │   ├── registration_service.rs
│       │   ├── config_transfer.rs
│       │   └── settings_service.rs
│       ├── interfaces/
│       │   ├── mod.rs
│       │   └── tauri/
│       │       ├── mod.rs
│       │       ├── commands.rs
│       │       └── events.rs
│       └── bootstrap/
│           ├── mod.rs
│           ├── app.rs
│           └── recovery.rs
├── index.html
├── src/
│   ├── main.tsx
│   ├── i18n/                  # 集中管理文案
│   │   ├── index.ts
│   │   └── zh-CN.ts
│   ├── hooks/
│   │   └── useReadModel.ts
│   ├── app/
│   │   └── App.tsx
│   ├── styles/
│   │   ├── base.css
│   │   ├── tokens.css
│   │   ├── tokyo-night.css
│   │   └── notion-linear.css
│   ├── ipc/
│   │   ├── types.ts
│   │   └── client.ts
│   ├── components/
│   │   ├── ui/
│   │   │   ├── Button.tsx
│   │   │   ├── StatusBadge.tsx
│   │   │   ├── Card.tsx
│   │   │   ├── Tabs.tsx
│   │   │   ├── Modal.tsx
│   │   │   ├── Input.tsx
│   │   │   └── Tooltip.tsx
│   │   ├── events/
│   │   │   ├── StatusCard.tsx
│   │   │   ├── ProgressCard.tsx
│   │   │   ├── ResultCard.tsx
│   │   │   ├── LinkCard.tsx
│   │   │   ├── ArtifactCard.tsx
│   │   │   ├── NotifyCard.tsx
│   │   │   └── ServiceReadyCard.tsx
│   │   ├── log/
│   │   │   ├── LogViewer.tsx
│   │   │   └── VirtualList.tsx
│   │   └── layout/
│   │       ├── Layout.tsx
│   │       ├── Sidebar.tsx
│   │       └── Toolbar.tsx
│   ├── features/
│   │   ├── dashboard/
│   │   │   └── DashboardPage.tsx
│   │   ├── tasks/
│   │   │   ├── TaskDetailPage.tsx
│   │   │   ├── TaskForm.tsx
│   │   │   └── ExecutionCard.tsx
│   │   ├── services/
│   │   │   ├── ServiceDetailPage.tsx
│   │   │   ├── ServiceForm.tsx
│   │   │   └── SessionCard.tsx
│   │   ├── activity/
│   │   │   └── ActivityPage.tsx
│   │   ├── script-registration/
│   │   │   └── RegistrationWizard.tsx
│   │   ├── history/
│   │   │   └── ArchivedHistoryPage.tsx
│   │   └── settings/
│   │       ├── SettingsPage.tsx
│   │       └── ImportExportModal.tsx
│   └── test/
│       ├── setup.ts
│       ├── theme.test.ts
│       ├── components.test.tsx
│       ├── log_viewer.test.tsx
│       ├── ipc.test.ts
│       ├── layout.test.tsx
│       ├── dashboard_activity.test.tsx
│       ├── task_detail.test.tsx
│       ├── service_detail.test.tsx
│       ├── wizard_settings.test.tsx
│       └── e2e_flow.test.tsx
├── package.json
├── tsconfig.json
├── vite.config.ts
└── vitest.config.ts
```

---

## 阶段 0：工程基线、协议 Schema 与领域核心

### Task 0.1: 项目工程初始化与构建配置

**Files:**
- Create: `package.json`
- Create: `tsconfig.json`
- Create: `vite.config.ts`
- Create: `vitest.config.ts`
- Create: `index.html`
- Create: `src-tauri/Cargo.toml`
- Create: `src-tauri/tauri.conf.json`
- Create: `src-tauri/build.rs`
- Create: `src-tauri/src/main.rs`
- Create: `src-tauri/src/lib.rs`

- [ ] **Step 1: 创建前端项目依赖与配置**
编写 `package.json`（包含 React 18, TypeScript 5, Vite, Lucide-react, Vitest, @tauri-apps/api 等）。
- [ ] **Step 2: 创建 TypeScript 与 Vite 构建配置**
编写 `tsconfig.json`, `vite.config.ts`, `vitest.config.ts`，配置路径别名 `@/` 指向 `src/`。
- [ ] **Step 3: 创建 Tauri 2 后端工程配置**
编写 `src-tauri/Cargo.toml`，引入 `tokio` (features full), `serde`, `serde_json`, `rusqlite` (bundled), `uuid` (v4, v7), `chrono`, `cron`, `tracing`, `windows` (Win32_System_JobObjects, Win32_System_Threading, etc.), `tauri` (v2)。
- [ ] **Step 4: 运行基础构建验证**
运行：`npm install` 验证前端依赖安装；运行 `cargo check --manifest-path src-tauri/Cargo.toml` 验证 Rust 依赖拉取与语法检查。
- [ ] **Step 5: Git Commit**
```bash
git add package.json tsconfig.json vite.config.ts vitest.config.ts index.html src-tauri/
git commit -m "chore: initialize tauri 2 and react typescript baseline"
```

---

### Task 0.2: PMSP v1.0 与配置导出 JSON Schema

**Files:**
- Create: `schemas/pmsp/v1/manifest.schema.json`
- Create: `schemas/pmsp/v1/runtime-context.schema.json`
- Create: `schemas/pmsp/v1/events/status.schema.json`
- Create: `schemas/pmsp/v1/events/progress.schema.json`
- Create: `schemas/pmsp/v1/events/result.schema.json`
- Create: `schemas/pmsp/v1/events/link.schema.json`
- Create: `schemas/pmsp/v1/events/artifact.schema.json`
- Create: `schemas/pmsp/v1/events/notify.schema.json`
- Create: `schemas/pmsp/v1/events/service-ready.schema.json`
- Create: `schemas/config-export/v1.schema.json`
- Test: `src-tauri/tests/test_schemas.rs`

- [ ] **Step 1: 编写 Schema 校验测试用例**
编写测试读取 `schemas/pmsp/v1/` 及 `schemas/config-export/` 中的 JSON Schema，验证测试载荷是否合法。
- [ ] **Step 2: 运行测试确认失败**
运行：`cargo test --test test_schemas`
预期：找不到 schema 文件或校验失败。
- [ ] **Step 3: 编写 JSON Schema Draft 2020-12 规范定义**
实现规范定义的 manifest, runtime-context, 7个事件 schema 和 config-export schema。严格限制字段长度、枚举及类型。
- [ ] **Step 4: 运行测试确认通过**
运行：`cargo test --test test_schemas`
预期：测试全部 PASS。
- [ ] **Step 5: Git Commit**
```bash
git add schemas/ src-tauri/tests/test_schemas.rs
git commit -m "feat(protocol): add pmsp v1.0 and config export json schemas"
```

---

### Task 0.3: 纯领域模型与状态机 (Domain)

**Files:**
- Create: `src-tauri/src/domain/types.rs`
- Create: `src-tauri/src/domain/task_state.rs`
- Create: `src-tauri/src/domain/service_state.rs`
- Create: `src-tauri/src/domain/schedule.rs`
- Create: `src-tauri/src/domain/mod.rs`
- Test: `src-tauri/src/domain/task_state.rs` (inline test)
- Test: `src-tauri/src/domain/service_state.rs` (inline test)
- Test: `src-tauri/src/domain/schedule.rs` (inline test)

- [ ] **Step 1: 编写任务状态机测试用例**
测试 Execution 与 Attempt 状态转换：starting -> running -> succeeded / failed / timed_out / cancelled / interrupted；补测 `stopping` 过渡态（stopping -> 各终态）与 `skipped` 终态（重叠跳过，不标记失败）；测试 waiting_retry 逻辑（等待重试期间仍属活动 Execution）。
- [ ] **Step 2: 编写服务状态机测试用例**
测试 Service 状态转换：stopped -> starting -> ready；就绪超时 starting -> running_not_ready；晚到 ready -> ready；崩溃 crashed / start_failed -> waiting_restart；补测 `starting | running_not_ready | ready -> stopping -> stopped` 主动停止链路与 `waiting_restart -> stopped` 用户取消恢复链；恢复预算计算（restartAttempt, restartBudgetUsed, maxRestarts, stableResetSeconds 满 5 分钟清零）。
- [ ] **Step 3: 编写调度计划与 Cron5-v1 测试用例**
测试 `daily`, `weekly`, `interval` (anchorAt + >=60s), `cron5-v1`（5字段方言，OR语义，夏令时DST跳过/重复时刻取首次，60秒 misfire 容差计算）。
- [ ] **Step 4: 实现领域层逻辑**
在 `types.rs`, `task_state.rs`, `service_state.rs`, `schedule.rs` 中实现完全无外部 IO 依赖的纯领域模型。
- [ ] **Step 5: 运行单元测试验证**
运行：`cargo test domain::`
预期：全部 PASS。
- [ ] **Step 6: Git Commit**
```bash
git add src-tauri/src/domain/
git commit -m "feat(domain): implement pure domain state machines and schedule engine"
```

---

### Task 0.4: SQLite 数据库迁移与存储底座 (Infrastructure)

**Files:**
- Create: `src-tauri/migrations/0001_initial_schema.sql`
- Create: `src-tauri/src/infrastructure/db.rs`
- Create: `src-tauri/src/infrastructure/mod.rs`
- Test: `src-tauri/src/infrastructure/db.rs` (inline test)

- [ ] **Step 1: 编写数据库迁移及 CRUD 测试**
编写集成测试，测试内存或临时 SQLite 数据库应用迁移，测试 RegisteredScript, TaskDefinition, ServiceDefinition, Executions, Attempts, ServiceSessions, StructuredEvents, Activities 约束。
- [ ] **Step 2: 编写 0001_initial_schema.sql**
包含文档设计的所有表：`schema_migrations`, `registered_scripts`, `task_definitions`, `schedules`, `task_queue_markers`, `service_definitions`, `executions`, `attempts`, `service_sessions`, `recovery_chains`, `structured_events`, `artifacts`, `activities`, `settings`, `read_model_revisions`。
- [ ] **Step 3: 实现 SQLite 驱动与事务助手**
在 `src-tauri/src/infrastructure/db.rs` 中实现连接池、自动迁移执行器及全局 read_model_revision 递增管理。
- [ ] **Step 4: 运行数据库测试**
运行：`cargo test infrastructure::db::`
预期：PASS。
- [ ] **Step 5: Git Commit**
```bash
git add src-tauri/migrations/ src-tauri/src/infrastructure/
git commit -m "feat(infra): add sqlite migrations and database access layer"
```

---

## 阶段 1：脚本登记与 PMSP 协议解析

### Task 1.1: PMSP 输出行分帧与事件解析器 (Protocol)

**Files:**
- Create: `src-tauri/src/protocol/framer.rs`
- Create: `src-tauri/src/protocol/event_parser.rs`
- Create: `src-tauri/src/protocol/mod.rs`
- Test: `src-tauri/src/protocol/framer.rs` (inline test)
- Test: `src-tauri/src/protocol/event_parser.rs` (inline test)

- [ ] **Step 1: 编写 Framer 与 EventParser 测试**
覆盖测试：普通文本行、UTF-8 非法字节替换为 U+FFFD、1MiB 超长行截断、`@@PM_EVENT ` 识别、64KiB 事件超限警告、7类标准事件反序列化、未知事件警告收集、非规范 JSON 解析保护。
- [ ] **Step 2: 实现 Framer 分帧器**
处理 CRLF/LF，分流普通行与事件候选行，提供字符替换与行截断标记。
- [ ] **Step 3: 实现 EventParser 解析器**
解析 `status`, `progress`, `result`, `link`, `artifact`, `notify`, `service.ready`；记录 ProtocolWarning。
- [ ] **Step 4: 运行测试**
运行：`cargo test protocol::`
预期：PASS。
- [ ] **Step 5: Git Commit**
```bash
git add src-tauri/src/protocol/
git commit -m "feat(protocol): implement stdout line framer and pmsp event parser"
```

---

### Task 1.2: Manifest 校验、安全路径解析与上下文构建

**Files:**
- Create: `src-tauri/src/protocol/manifest_loader.rs`
- Create: `src-tauri/src/protocol/path_resolver.rs`
- Create: `src-tauri/src/protocol/context_builder.rs`
- Test: `src-tauri/src/protocol/path_resolver.rs` (inline test)

- [ ] **Step 1: 编写路径安全解析与边界检查测试**
测试：相对路径禁止通过 `..`、重解析点跳出脚本包根目录；裸程序名（如 `powershell.exe`）只按系统 PATH/PATHEXT 搜索，严禁隐式从当前工作目录加载；工作目录校验。
- [ ] **Step 2: 实现 ManifestLoader 与版本协商**
校验 `manifestVersion == 1`，主版本不匹配拒绝，协商次版本并生成 `PM_PROTOCOL_VERSION`。
- [ ] **Step 3: 实现 PathResolver 与安全入口探测**
实现 Canonical 边界比对与安全执行程序解析。
- [ ] **Step 4: 实现 ContextBuilder**
生成符合 `schemas/pmsp/v1/runtime-context.schema.json` 的 `context.json` 结构。
- [ ] **Step 5: 运行测试**
运行：`cargo test protocol::`
预期：PASS。
- [ ] **Step 6: Git Commit**
```bash
git add src-tauri/src/protocol/
git commit -m "feat(protocol): implement manifest loader, safe path resolver and context builder"
```

---

### Task 1.3: 脚本登记应用服务 (Application)

**Files:**
- Create: `src-tauri/src/application/registration_service.rs`
- Create: `src-tauri/src/application/mod.rs`
- Test: `src-tauri/src/application/registration_service.rs` (inline test)

- [ ] **Step 1: 编写脚本登记服务测试**
测试目录登记、重复路径/ID检测、目录失效标记（script_unavailable）、重新定位 relocate、软删除 remove_script、归档信息读取。
- [ ] **Step 2: 实现 RegistrationService**
连接数据库与 ManifestLoader/PathResolver，实现用例并产生 ValidationReport 与 Activity 记录。
- [ ] **Step 3: 运行测试**
运行：`cargo test application::registration_service`
预期：PASS。
- [ ] **Step 4: Git Commit**
```bash
git add src-tauri/src/application/
git commit -m "feat(app): implement script registration and relocation service"
```

---

## 阶段 2：Windows 进程监督、日志与任务管理

### Task 2.1: Windows Job Object 与挂起进程创建 (Platform)

**Files:**
- Create: `src-tauri/src/platform/windows/job_object.rs`
- Create: `src-tauri/src/platform/windows/mod.rs`
- Create: `src-tauri/src/platform/mod.rs`
- Test: `src-tauri/src/platform/windows/job_object.rs` (inline test)

- [ ] **Step 1: 编写 Windows Job Object 测试**
验证创建带 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的 Job Object；验证以 `CREATE_SUSPENDED | CREATE_NEW_PROCESS_GROUP` 启动进程；验证加入 Job 成功后 ResumeThread；验证 Job 强杀。
- [ ] **Step 2: 实现 JobObject 封装**
调用 Windows Win32 API：`CreateJobObjectW`, `SetInformationJobObject`, `CreateProcessW`, `AssignProcessToJobObject`, `ResumeThread`, `TerminateJobObject`。处理无法加入 Job 时的立即终止与保护。
- [ ] **Step 3: 运行平台测试**
运行：`cargo test platform::windows::`
预期：PASS。
- [ ] **Step 4: Git Commit**
```bash
git add src-tauri/src/platform/
git commit -m "feat(platform): implement windows job object process spawner and tree killer"
```

---

### Task 2.2: 输出管道与文件日志存储 (Runtime & Infra)

**Files:**
- Create: `src-tauri/src/runtime/output_pipeline.rs`
- Create: `src-tauri/src/infrastructure/log_store.rs`
- Create: `src-tauri/src/infrastructure/activity_store.rs`
- Test: `src-tauri/src/infrastructure/log_store.rs` (inline test)

- [ ] **Step 1: 编写日志流与存储测试**
测试异步 stdout/stderr 双流写入文件、单 Run 日志 256MiB 上限截断、`LogPage` 游标分页、按天数与总容量配额清理、Activity 存储与过滤。
- [ ] **Step 1.5: 编写结构化事件持久化额度测试**
测试每 Run 10,000 条详细持久化预算；status/progress 节流采样只保留最新值与最终值；result/link/artifact 各自 1,000 条上限，超额产生一次聚合协议降级警告（"部分结构化结果因额度限制未保留"）；超额后 notify 仍写 Activity、service.ready 仍生效、status/progress 仍更新最新值；非法 UTF-8 事件不解析。
- [ ] **Step 2: 实现 LogStore 与 ActivityStore**
文件组织：`data/logs/tasks/<exec-id>/<run-id>/log.txt`；SQLite 保存索引与摘要；实现 LRU/最旧文件清理算法。
- [ ] **Step 3: 实现 OutputPipeline 异步管道**
Tokio 异步任务读取子进程 stdout/stderr，调用 Framer，实时写日志文件并广播批次。
- [ ] **Step 4: 运行测试**
运行：`cargo test infrastructure::log_store`
预期：PASS。
- [ ] **Step 5: Git Commit**
```bash
git add src-tauri/src/runtime/output_pipeline.rs src-tauri/src/infrastructure/
git commit -m "feat(runtime): implement output pipeline and quota-managed log store"
```

---

### Task 2.3: 任务监督器与协调器 (ProcessSupervisor & TaskCoordinator)

**Files:**
- Create: `src-tauri/src/runtime/process_supervisor.rs`
- Create: `src-tauri/src/runtime/task_coordinator.rs`
- Create: `src-tauri/src/runtime/mod.rs`
- Test: `src-tauri/src/runtime/task_coordinator.rs` (inline test)

- [ ] **Step 1: 编写 TaskCoordinator 行为测试**
测试重叠策略（`skip`, `queue_one`, `parallel`）；测试重试策略（失败重试、退避、等待重试状态仍为活动执行）；测试停止指定执行同时取消其待执行重试、全部停止清除 queue marker、重叠跳过写入历史但不标记失败；测试协作取消（生成 `cancel.requested` JSON）及宽限期超时强制终止。
- [ ] **Step 1.5: 编写启动不变式测试（spec 01 §6.1/§10.1、spec 02 §9.2/§9.3、spec 03 §23.4）**
测试：每次运行前重新读取并完整校验当前 manifest 并冻结本次命令快照（禁止复用旧快照）；manifest ID/kind/主版本不兼容变化时禁用登记项且拒绝执行；Attempt/Session 与冻结命令先持久化、失败时不创建进程；进程退出后先排空 stdout/stderr 至 EOF 再判定 ready 与最终状态（退出与 ready 竞态裁决）。
- [ ] **Step 2: 实现 ProcessSupervisor (RuntimeRegistry)**
维护内存中的运行句柄（Attempt/Session、JobHandle、CancelToken、LogWriter），提供单项 Actor 归并。按 PMSP §6 启动前设置全部运行环境变量：`PM_PROTOCOL_VERSION`（协商结果）、`PM_CONTEXT_FILE`、`PM_PACKAGE_DIR`、`PM_RUN_DIR`、`PM_CANCEL_FILE`、`PM_RUN_ID`；不向脚本传递客户端私有凭据。
- [ ] **Step 3: 实现 TaskCoordinator**
结合数据库与 ProcessSupervisor，调度手动触发、重试计时与重叠策略。
- [ ] **Step 4: 运行测试**
运行：`cargo test runtime::task_coordinator`
预期：PASS。
- [ ] **Step 5: Git Commit**
```bash
git add src-tauri/src/runtime/
git commit -m "feat(runtime): implement process supervisor and task coordinator"
```

---

### Task 2.4: 任务调度引擎 (Scheduler)

**Files:**
- Create: `src-tauri/src/runtime/scheduler.rs`
- Test: `src-tauri/src/runtime/scheduler.rs` (inline test)

- [ ] **Step 1: 编写调度引擎触发与去重测试**
测试按计划触发 TaskCoordinator；测试容差 60 秒 misfire 自动跳过并计算下一次；测试 `schedule_id + scheduled_at_utc` 唯一键防止系统时钟回拨重复触发。
- [ ] **Step 2: 实现 Scheduler 后台服务**
Tokio 背景轮询循环，内存缓存已启用任务的下一个最近触发时间，精准 sleep 到下个触发点；动态感知计划变更重置计时。
- [ ] **Step 3: 运行测试**
运行：`cargo test runtime::scheduler`
预期：PASS。
- [ ] **Step 4: Git Commit**
```bash
git add src-tauri/src/runtime/scheduler.rs
git commit -m "feat(runtime): implement task schedule engine with misfire and clock skew protection"
```

---

## 阶段 3：网页服务生命周期、恢复链与通知中心

### Task 3.1: 网页服务监督器与自动恢复 (ServiceSupervisor & Recovery)

**Files:**
- Create: `src-tauri/src/runtime/service_supervisor.rs`
- Create: `src-tauri/src/runtime/recovery_coordinator.rs`
- Test: `src-tauri/src/runtime/service_supervisor.rs` (inline test)

- [ ] **Step 1: 编写网页服务完整生命周期测试**
测试：启动 -> 就绪（接收有效 service.ready）；就绪超时（转入 running_not_ready）；晚到 ready 处理；停止请求受理后到达的 ready 必须忽略（仅作诊断）；主动停止（不重启）；异常退出（触发恢复链，退避递增，Session 关联）；稳定 5 分钟重置 budget；用尽重启机会进入 restart_failed。
- [ ] **Step 1.5: 编写恢复链通知周期测试（spec 02 §11、spec 03 §19.7）**
测试：budget 从 0 进入失败周期通知一次、最终耗尽再通知一次、中间失败只写 Activity；`maxRestarts = 0` 首次失败与最终耗尽合并为一条去重通知；稳定重置后下一次失败开启新通知周期；用户停止/应用关闭不进入恢复策略。
- [ ] **Step 2: 实现 ServiceSupervisor**
维护 ServiceSession 与生命周期事件裁决。
- [ ] **Step 3: 实现 RecoveryCoordinator**
管理 RecoveryChain，实现退避序列与稳定窗口重置计时器。
- [ ] **Step 4: 运行测试**
运行：`cargo test runtime::service_supervisor`
预期：PASS。
- [ ] **Step 5: Git Commit**
```bash
git add src-tauri/src/runtime/service_supervisor.rs src-tauri/src/runtime/recovery_coordinator.rs
git commit -m "feat(runtime): implement service supervisor and recovery chain coordinator"
```

---

### Task 3.2: 桌面通知系统与启动恢复/关闭清理 (Notifications & Bootstrap)

**Files:**
- Create: `src-tauri/src/infrastructure/notifications.rs`
- Create: `src-tauri/src/bootstrap/recovery.rs`
- Create: `src-tauri/src/bootstrap/app.rs`
- Create: `src-tauri/src/bootstrap/mod.rs`
- Test: `src-tauri/src/infrastructure/notifications.rs` (inline test)
- Test: `src-tauri/src/bootstrap/recovery.rs` (inline test)

- [ ] **Step 1: 编写通知限流与恢复测试**
测试 NotificationRateLimiter（每脚本 60s 内最多 5 条桌面通知，限流只抑制弹窗不丢弃 Activity）；测试点击通知携带实体及运行 ID 经单实例激活后导航到对应执行/服务；测试第二次启动激活已有窗口（单实例锁早于调度器与 auto-start 初始化）；测试启动恢复：未终结 Attempt/Session 修复为“客户端中断”，所有非终态 Execution（含 waiting_retry）统一终结，清除 queue marker 并写取消 Activity，终结 waiting_restart 恢复链，**重新读取并完整校验 manifest/入口/工作目录/协议兼容性，失败项标记不可运行**，调度器只计算下一个未来 occurrence；测试安全退出流程（拒绝新运行 -> 停调度 -> 清 queue/取消重试与恢复链 -> 协作取消 -> 全局期限等待 -> 强制 Job 终止 -> 刷新日志与数据库）。
- [ ] **Step 2: 实现 Windows 桌面通知适配器**
实现系统通知触发（Windows Toast）与限流器。
- [ ] **Step 3: 实现 App 启动恢复与关闭清理**
实现 `bootstrap/recovery.rs` 与 `bootstrap/app.rs` 的单实例互斥体 (Mutex / NamedPipe) 与两阶段优雅关闭。
- [ ] **Step 4: 运行测试**
运行：`cargo test bootstrap::`
预期：PASS。
- [ ] **Step 5: Git Commit**
```bash
git add src-tauri/src/infrastructure/notifications.rs src-tauri/src/bootstrap/
git commit -m "feat(bootstrap): implement notification rate limiter, startup recovery and graceful shutdown"
```

---

## 阶段 4：读模型生成、配置迁移与 Tauri IPC 接口

### Task 4.1: UI Read Model 查询服务与配置导入导出

**Files:**
- Create: `src-tauri/src/application/read_models.rs`
- Create: `src-tauri/src/application/config_transfer.rs`
- Create: `src-tauri/src/application/settings_service.rs`
- Test: `src-tauri/src/application/read_models.rs` (inline test)
- Test: `src-tauri/src/application/config_transfer.rs` (inline test)

- [ ] **Step 1: 编写 Read Model 与配置导入导出测试**
测试生成 `NavigationItem`, `DashboardSnapshot`, `TaskDetail`, `ExecutionDetail`, `ServiceDetail`, `AllowedAction`, `LogPage`, `ArchivedRegistrationDetail`；测试配置导出（版本化 JSON，分离 settings 与 registrations）；测试导入预览（冲突分类、路径重新定位、未信任脚本 auto-start 强制关闭）、单事务应用与回滚。
- [ ] **Step 2: 实现 ReadModels 生成器**
根据 DB 与运行监督器动态汇聚 revision, summaryKind, allowedActions, activeExecutions, queue marker, retry/restart countdowns。
- [ ] **Step 3: 实现 ConfigTransferService 与 SettingsService**
实现导入导出完整 4 步流程与全局设置管理。
- [ ] **Step 4: 运行测试**
运行：`cargo test application::`
预期：PASS。
- [ ] **Step 5: Git Commit**
```bash
git add src-tauri/src/application/
git commit -m "feat(app): implement ui read models and config transfer service"
```

---

### Task 4.2: Tauri Command 与实时 Event 广播

**Files:**
- Create: `src-tauri/src/interfaces/tauri/commands.rs`
- Create: `src-tauri/src/interfaces/tauri/events.rs`
- Create: `src-tauri/src/interfaces/tauri/mod.rs`
- Create: `src-tauri/src/interfaces/mod.rs`
- Modify: `src-tauri/src/lib.rs`

- [ ] **Step 1: 编写 Tauri Commands 映射与 DTO 序列化测试**
验证 commands 参数校验与统一错误结构 `CommandError`（code, message, details, retryable）。
- [ ] **Step 2: 实现 Tauri Commands**
提供命令：
`get_navigation_items`, `get_dashboard_snapshot`, `get_task_detail`, `get_execution_detail`, `get_service_detail`, `get_activity_list`, `get_log_page`, `run_task`, `stop_execution`, `stop_all_executions`, `cancel_task_queue`, `start_service`, `stop_service`, `restart_service`, `register_script`, `relocate_script`, `remove_script`, `update_task_policy`, `update_service_policy`, `cleanup_history`, `export_config`, `preview_import_config`, `apply_import_config`, `get_settings`, `update_settings`, `open_path_safe`, `reveal_path`。其中 `cleanup_history` 为独立的用户发起日志/历史删除用例（按保留天数、总容量或指定记录删除；只删 `logs` 与过期运行目录，永不跟随 artifact 路径；删除后保留摘要并返回 `logAvailable: false`），须有危险确认对话框。
- [ ] **Step 3: 实现 EventBroadcaster**
封装 Tauri event emitter，为实时流附带全局递增 `sequence` 和启动唯一 `streamEpoch`。
- [ ] **Step 4: 装配 Tauri 应用入口**
在 `lib.rs` 中初始化 Tauri 插件、状态管理与 Command 路由。
- [ ] **Step 5: 验证编译**
运行：`cargo check --manifest-path src-tauri/Cargo.toml`
预期：无错误。
- [ ] **Step 6: Git Commit**
```bash
git add src-tauri/src/interfaces/ src-tauri/src/lib.rs
git commit -m "feat(ipc): implement tauri commands, event broadcaster and app wiring"
```

---

## 阶段 5：前端设计系统与双主题基座

### Task 5.1: 设计令牌、主题切换与字体配置 (CSS & Themes)

**Files:**
- Create: `src/styles/base.css`
- Create: `src/styles/tokens.css`
- Create: `src/styles/tokyo-night.css`
- Create: `src/styles/notion-linear.css`
- Create: `src/main.tsx`
- Test: `src/test/theme.test.ts`

- [ ] **Step 1: 编写主题令牌断言测试**
在 Vitest 中加载 CSS 令牌并验证 `tokyo-night` 与 `notion-linear` 各自具备文档要求的 `--bg-canvas`, `--bg-log`, `--log-stdout`, `--status-running` 等全套语义变量。
- [ ] **Step 2: 编写 base.css 与 tokens.css 共享布局尺寸**
定义 4px 网格间距、圆角层级（sm:4px, md:6px, lg:8px）、侧栏尺寸（240px/64px）、控件高度（34px/32px）与等宽字体栈。
- [ ] **Step 2.5: 打包 Sarasa Mono SC 字体并注册本地 @font-face**
将 `SarasaMonoSC-Regular.woff2` 二进制放入 `resources/fonts/`（随应用资源分发，禁止网络/CDN 加载，不依赖系统已安装字体）；在 `base.css` 通过包内相对路径注册 `@font-face`（`font-display: swap`），等宽栈以 `Sarasa Mono SC` 置首；所有时间、时长、PID、端口、Attempt 序号、进度值与摘要数字使用 `font-variant-numeric: tabular-nums`。
- [ ] **Step 2.6: 建立 i18n 文案集中管理模块**
创建 `src/i18n/`（`index.ts` + `zh-CN.ts`），全部界面文案经 key 引用集中管理，组件内禁止散落硬编码中文字符串，为未来国际化保留边界。
- [ ] **Step 3: 实现 Tokyo Night 与 Notion / Linear 语义变量覆盖**
严格按照文档 §9 和 §10 精确赋值所有十六进制颜色、RGB 透明度软底色与阴影。
- [ ] **Step 4: 运行主题测试**
运行：`npm run test src/test/theme.test.ts`
预期：PASS。
- [ ] **Step 5: Git Commit**
```bash
git add src/styles/ src/test/theme.test.ts src/main.tsx
git commit -m "feat(ui): implement tokyo night and notion linear design tokens"
```

---

### Task 5.2: 核心 UI 组件库与标准 PMSP 事件展示卡片

**Files:**
- Create: `src/components/ui/Button.tsx`
- Create: `src/components/ui/StatusBadge.tsx`
- Create: `src/components/ui/Card.tsx`
- Create: `src/components/ui/Tabs.tsx`
- Create: `src/components/ui/Modal.tsx`
- Create: `src/components/ui/Input.tsx`
- Create: `src/components/events/StatusCard.tsx`
- Create: `src/components/events/ProgressCard.tsx`
- Create: `src/components/events/ResultCard.tsx`
- Create: `src/components/events/LinkCard.tsx`
- Create: `src/components/events/ArtifactCard.tsx`
- Create: `src/components/events/NotifyCard.tsx`
- Create: `src/components/events/ServiceReadyCard.tsx`
- Test: `src/test/components.test.tsx`

- [ ] **Step 1: 编写组件行为测试**
测试 Button 主/次/幽灵/危险/禁用（带原因说明）；StatusBadge 图标+文本+数量；7个事件卡片安全渲染（纯文本、禁止执行脚本代码、高风险 artifact 仅在资源管理器中显示）。
- [ ] **Step 2: 实现通用 UI 组件**
使用 Lucide 图标与语义 CSS 变量，完全不硬编码颜色。
- [ ] **Step 3: 实现 PMSP 事件结构化展示卡片**
支持键值结果表、链接卡（仅 http/https）、产物文件卡（白名单安全打开或 reveal）。
- [ ] **Step 4: 运行组件测试**
运行：`npm run test src/test/components.test.tsx`
预期：PASS。
- [ ] **Step 5: Git Commit**
```bash
git add src/components/ src/test/components.test.tsx
git commit -m "feat(ui): implement base ui components and pmsp structured event cards"
```

---

### Task 5.3: 高性能日志查看器 (Virtual LogViewer)

**Files:**
- Create: `src/components/log/LogViewer.tsx`
- Create: `src/components/log/VirtualList.tsx`
- Test: `src/test/log_viewer.test.tsx`

- [ ] **Step 1: 编写 LogViewer 虚拟滚动与筛选搜索测试**
测试百万行日志虚拟渲染、stdout/stderr 流筛选、搜索高亮与命中导航、暂停自动滚动、截断降级告警条与日志清理提示。
- [ ] **Step 2: 实现 VirtualList 轻量无依赖虚拟列表**
支持动态行高测量与高效窗口切片。
- [ ] **Step 3: 实现 LogViewer**
等宽字体排版、行号、时间戳 tabular-nums 对齐、复制与打开物理日志文件操作。
- [ ] **Step 4: 运行测试**
运行：`npm run test src/test/log_viewer.test.tsx`
预期：PASS。
- [ ] **Step 5: Git Commit**
```bash
git add src/components/log/ src/test/log_viewer.test.tsx
git commit -m "feat(ui): implement virtual log viewer with search, filtering and degraded alerts"
```

---

### Task 5.4: 类型化 IPC 客户端与快照同步状态 Hook

**Files:**
- Create: `src/ipc/types.ts`
- Create: `src/ipc/client.ts`
- Create: `src/hooks/useReadModel.ts`
- Test: `src/test/ipc.test.ts`

- [ ] **Step 1: 编写 IPC 契约与序列号缺口检测测试**
测试：前端接收带有 `streamEpoch` 与 `sequence` 的实时事件流，当检测到序号不连续或 epoch 变化时，触发全量快照重新拉取。
- [ ] **Step 2: 编写 TypeScript IPC 契约接口**
Rust DTO 使用 `schemars` 派生 JsonSchema，构建脚本生成或校验 `src/ipc/types.ts`，避免前后端手写结构漂移；保证 `ExecutionDetail`、`LogPage` 等全部 Read Model DTO 均有对应生成类型。
- [ ] **Step 3: 实现 IpcClient 与 useReadModel Hook**
封装 Tauri invoke 与 listen，实现缓冲、快照合并与重新同步机制。
- [ ] **Step 4: 运行测试**
运行：`npm run test src/test/ipc.test.ts`
预期：PASS。
- [ ] **Step 5: Git Commit**
```bash
git add src/ipc/ src/hooks/ src/test/ipc.test.ts
git commit -m "feat(ipc): implement typed ipc client and snapshot resync hook"
```

---

## 阶段 6：完整业务界面与路由功能落地

### Task 6.1: 应用全局布局与左侧折叠导航 (Layout & Sidebar)

**Files:**
- Create: `src/components/layout/Layout.tsx`
- Create: `src/components/layout/Sidebar.tsx`
- Create: `src/components/layout/Toolbar.tsx`
- Test: `src/test/layout.test.tsx`

- [ ] **Step 1: 编写布局与导航交互测试**
测试侧栏折叠（240px <-> 64px）、定时任务与网页服务分组展开/收起、状态指示点（summaryKind 映射）、并行数量与排队徽标、顶部搜索与主题切换。
- [ ] **Step 2: 实现 Sidebar 组件**
展示概览、任务分组（带添加按钮）、服务分组（带添加按钮）、活动时间线与设置，单行省略与悬停完整名。
- [ ] **Step 3: 实现 Toolbar 与 Layout 容器**
面包屑、主要操作区、通知铃铛与未读计数器。
- [ ] **Step 4: 运行测试**
运行：`npm run test src/test/layout.test.tsx`
预期：PASS。
- [ ] **Step 5: Git Commit**
```bash
git add src/components/layout/ src/test/layout.test.tsx
git commit -m "feat(ui): implement responsive layout, sidebar with summary indicators and toolbar"
```

---

### Task 6.2: 概览仪表盘 (`/dashboard`) 与全局活动页 (`/activity`)

**Files:**
- Create: `src/features/dashboard/DashboardPage.tsx`
- Create: `src/features/activity/ActivityPage.tsx`
- Test: `src/test/dashboard_activity.test.tsx`

- [ ] **Step 1: 编写 Dashboard 与 Activity 页面渲染测试**
测试概览指标卡（运行中任务、就绪服务、需关注项、下一计划）；测试活动 Execution 独立运行卡片与快捷停止；测试 Activity 倒序流、类型筛选与跳转链接。
- [ ] **Step 2: 实现 DashboardPage**
完整呈现活动运行、服务状态、下一批计划与最近 10 条活动。
- [ ] **Step 3: 实现 ActivityPage**
多维度筛选（任务、服务、通知、协议、系统、严重性），支持查看已移除登记项的历史归档。
- [ ] **Step 4: 运行测试**
运行：`npm run test src/test/dashboard_activity.test.tsx`
预期：PASS。
- [ ] **Step 5: Git Commit**
```bash
git add src/features/dashboard/ src/features/activity/ src/test/dashboard_activity.test.tsx
git commit -m "feat(ui): implement dashboard overview and global activity timeline"
```

---

### Task 6.3: 任务详情与管理页 (`/tasks/:id`)

**Files:**
- Create: `src/features/tasks/TaskDetailPage.tsx`
- Create: `src/features/tasks/TaskForm.tsx`
- Create: `src/features/tasks/ExecutionCard.tsx`
- Test: `src/test/task_detail.test.tsx`

- [ ] **Step 1: 编写任务详情交互测试**
测试：并行 Execution 多卡片展示、排队标记独立显示与取消、等待重试倒计时与取消；测试计划表单（每日/每周/固定间隔/Cron5 方言预览未来 5 次触发）；测试重试策略与超时编辑；测试标签页状态进入 URL 查询参数、刷新后保持。
- [ ] **Step 2: 实现 ExecutionCard**
显示 Attempt、运行时长、实时进度、触发方式与单次停止。
- [ ] **Step 3: 实现 TaskDetailPage 完整标签页**
标签：概览、当前执行、历史、实时日志、结果与产物、策略设置、协议诊断。根据 `allowedActions` 动态禁用操作并提示原因。
- [ ] **Step 4: 运行测试**
运行：`npm run test src/test/task_detail.test.tsx`
预期：PASS。
- [ ] **Step 5: Git Commit**
```bash
git add src/features/tasks/ src/test/task_detail.test.tsx
git commit -m "feat(ui): implement comprehensive task detail view and execution management"
```

---

### Task 6.4: 网页服务详情与管理页 (`/services/:id`)

**Files:**
- Create: `src/features/services/ServiceDetailPage.tsx`
- Create: `src/features/services/ServiceForm.tsx`
- Create: `src/features/services/SessionCard.tsx`
- Test: `src/test/service_detail.test.tsx`

- [ ] **Step 1: 编写服务详情交互测试**
测试：状态机文案（启动中、运行中但未就绪、已就绪、等待重启、重启失败）；就绪超时后继续等待与停止；恢复链信息展示（已用重启次数、剩余预算、下次重启倒计时）；复制地址与打开浏览器。
- [ ] **Step 2: 实现 SessionCard**
展示 PID、启动来源、就绪耗时与崩溃诊断。
- [ ] **Step 3: 实现 ServiceDetailPage 完整标签页**
标签：概览、当前会话、历史会话、日志、地址与结果、策略设置（auto-start, readyTimeout, restartBackoff 列表）、协议诊断。
- [ ] **Step 4: 运行测试**
运行：`npm run test src/test/service_detail.test.tsx`
预期：PASS。
- [ ] **Step 5: Git Commit**
```bash
git add src/features/services/ src/test/service_detail.test.tsx
git commit -m "feat(ui): implement web service detail view and recovery chain controls"
```

---

### Task 6.5: 脚本登记向导、设置与配置导入导出模态框

**Files:**
- Create: `src/features/script-registration/RegistrationWizard.tsx`
- Create: `src/features/settings/SettingsPage.tsx`
- Create: `src/features/settings/ImportExportModal.tsx`
- Create: `src/features/history/ArchivedHistoryPage.tsx`
- Create: `src/app/App.tsx`
- Test: `src/test/wizard_settings.test.tsx`

- [ ] **Step 1: 编写向导与设置测试**
测试：登记向导 4 步流程（目录选择、校验报告、用户权限信任确认、策略初始化）；设置页主题切换、日志配额、默认策略分组（仅影响以后登记的脚本，显示"不会影响已有登记项"提示）与单项"重置为当前默认值"操作；"关于"分组展示客户端版本、协议版本、数据库迁移版本与数据目录；导入导出 4 步预览与差异决策。
- [ ] **Step 2: 实现 RegistrationWizard**
展示校验通过/警告/错误；展示用户权限提示；保存后自动跳转对应详情页。
- [ ] **Step 3: 实现 SettingsPage 与 ImportExportModal**
导入冲突（ID冲突与路径冲突）区分展示，独立控制应用全局设置，未确认信任的 auto-start 强制关闭。
- [ ] **Step 4: 实现 ArchivedHistoryPage**
软删除项目的只读历史与日志归档查看。
- [ ] **Step 5: 组装 App 路由与启动**
在 `App.tsx` 中配置所有路由并启动 IPC 订阅。
- [ ] **Step 6: 运行测试**
运行：`npm run test src/test/wizard_settings.test.tsx`
预期：PASS。
- [ ] **Step 7: Git Commit**
```bash
git add src/features/ src/app/ src/test/wizard_settings.test.tsx
git commit -m "feat(ui): implement registration wizard, settings, import-export and app routing"
```

---

## 阶段 7：测试固件、端到端集成验证与交付验收

### Task 7.1: 创建完整 PMSP 协议测试脚本套件 (Fixtures)

**Files:**
- Create: `fixtures/task-demo/manifest.json`
- Create: `fixtures/task-demo/run.cmd`
- Create: `fixtures/service-demo/manifest.json`
- Create: `fixtures/service-demo/server.cmd`
- Create: `fixtures/protocol-edge/manifest.json`
- Create: `fixtures/protocol-edge/edge.cmd`
- Create: `fixtures/task-stubborn/manifest.json`
- Create: `fixtures/task-stubborn/stubborn.cmd`
- Create: `fixtures/service-never-ready/manifest.json`
- Create: `fixtures/service-never-ready/never_ready.cmd`
- Create: `fixtures/task-flood/manifest.json`
- Create: `fixtures/task-flood/flood.cmd`

- [ ] **Step 1: 创建标准任务测试固件**
输出 UTF-8 日志、`status`, `progress`, `result`, `link`, `artifact`, `notify` 并成功退出 0。
- [ ] **Step 2: 创建网页服务测试固件**
持续运行，输出 `service.ready` 并附带访问地址，监听 `PM_CANCEL_FILE` 并在收到后退出。
- [ ] **Step 3: 创建边界与异常测试固件**
输出超长行、未知事件、非法 JSON、非零退出码及崩溃，用于验收健壮性；包含 `timeoutSeconds` 触发超时（`timed_out`）场景。
- [ ] **Step 4: 创建忽略取消并派生子进程的固件 (spec 02 §20.3)**
`task-stubborn`：收到 `PM_CANCEL_FILE` 后不退出并创建子进程，用于验证宽限期后 Job Object 强杀完整进程树、子进程不逃逸。
- [ ] **Step 5: 创建永不 ready 与无限输出固件**
`service-never-ready`：持续运行但不发送 ready，验证“运行中但未就绪”与不擅自杀死；`task-flood`：持续高速输出普通日志与 status/progress，验证日志配额截断、status/progress 节流、UI 节流不崩溃。
- [ ] **Step 6: Git Commit**
```bash
git add fixtures/
git commit -m "test(fixtures): add standard, stubborn, never-ready and flood pmsp script packages"
```

---

### Task 7.2: 全链路集成测试与最终交付验收

**Files:**
- Create: `src-tauri/tests/integration_full.rs`
- Create: `src/test/e2e_flow.test.tsx`

- [ ] **Step 1: 编写全链路 Rust 集成测试**
端到端测试：从登记 task-demo 和 service-demo 脚本包，触发执行，验证 Framer/EventParser 解析所有事件并持久化到 SQLite，验证 Job Object 进程监督和安全退出。
- [ ] **Step 1.5: 编写进程逃逸与进程树清理测试 (spec 02 §20.3)**
测试挂起启动后、Job assignment 前创建后代的逃逸场景（证明无窗口期逃逸）；测试应用关闭后完整进程树清理、无受管孤儿进程；测试永不 ready 服务与无限输出任务的稳定性。
- [ ] **Step 1.6: 配置 Tauri CSP 与 capability 白名单并断言无网络监听 (spec 02 §18)**
CSP 禁止远程脚本与任意导航；capability 仅允许固定后端 command、通知、浏览器与受控 reveal/open；集成测试断言进程未绑定任何 TCP 监听端口（验收标准 12“不监听网络”）。
- [ ] **Step 2: 编写前端端到端集成测试**
验证在两套主题下各页面正常渲染，允许操作与禁用原因正确展示，日志虚拟滚动无死锁；验证标签页状态进入 URL 查询参数、刷新后保持；验证主题切换不丢失当前路由与筛选状态。
- [ ] **Step 3: 运行完整测试套件**
运行：`cargo test`（所有后端单元测试与集成测试）
运行：`npm run test`（所有前端单元测试与集成测试）
运行：`npm run build`（前端产物构建）
预期：全部 PASS，无编译警告，无构建错误。
- [ ] **Step 4: Git Commit**
```bash
git add src-tauri/tests/integration_full.rs src/test/e2e_flow.test.tsx src-tauri/tauri.conf.json src-tauri/capabilities/
git commit -m "test: add full integration tests, process tree verification and csp lockdown"
```

---

### Task 7.3: 安装包构建与安装态验收 (Acceptance #12)

**Files:**
- Modify: `src-tauri/tauri.conf.json`（NSIS 当前用户级安装包、x64、WebView2 引导）
- Create: `docs/delivery/install-state-checklist.md`
- Test: 安装态手工/脚本验收清单

- [ ] **Step 1: 配置 Tauri 打包为当前用户级安装包**
`tauri.conf.json` 配置 NSIS installer、`installMode: perUser`、x64 目标、`webviewInstallMode: downloadBootstrapper`（检测并引导安装 WebView2 Runtime）；卸载默认不删除用户数据。
- [ ] **Step 2: 构建安装包**
运行：`npm run tauri build`
预期：产出当前用户级安装包可执行文件与安装器，无错误。
- [ ] **Step 3: 编写安装态验收清单**
创建 `docs/delivery/install-state-checklist.md`，列出安装态必须逐项验证的平台能力（见 Step 4）。
- [ ] **Step 4: 在安装态验证关键平台能力 (spec 01 §10.4)**
按 `docs/delivery/install-state-checklist.md` 在真实安装环境验证：Job Object 与嵌套 Job 行为（父进程已处于 Job 时的安全 assignment）、通知激活与点击导航、单实例第二次启动激活已有窗口、默认浏览器打开、无网络监听端口、字体与资源正确打包加载。
- [ ] **Step 5: 发布包附带协议文档与 Schema (spec 02 §23)**
确认安装包/发布产物包含 PMSP 协议文档（`doc/03-脚本接入与输出协议.md`）与 `schemas/` 下全部 JSON Schema。
- [ ] **Step 6: Git Commit**
```bash
git add src-tauri/tauri.conf.json docs/delivery/install-state-checklist.md
git commit -m "build: configure per-user nsis installer and install-state verification checklist"
```

---

## 执行交接 (Execution Handoff)

实现计划已完整定义并保存至 `docs/superpowers/plans/2026-11-14-personal-manager.md`。

请确认执行方式：
1. **Subagent-Driven (推荐)** - 为每个独立任务调度专门的子代理，任务间进行审查，快速迭代。
2. **Inline Execution** - 在当前会话中按检查点批量逐步执行。
