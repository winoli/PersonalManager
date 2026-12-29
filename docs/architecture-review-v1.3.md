# Personal Manager 代码架构与程序设计深度评审报告（基于最新代码 `8e6b0b8`）

- **评审日期**：2026-12-29
- **当前代码基线**：`master` @ `8e6b0b8`（合并 PR #2–#5 后最新状态）
- **对比前序基线**：`c7b2404`（本次增量共变更 61 个文件，`+13,824 / -1,201` 行）
- **参照设计权威**：`doc/01-软件需求规格说明书.md`、`doc/02-技术架构与开发设计.md`（v1.3）、`doc/03-脚本接入与输出协议.md`（PMSP 1.3）、`doc/04-UI设计规范.md`、`docs/acceptance-v1.3.md`
- **评审目标**：从**软件架构、模块边界、并发与状态一致性、安全沙箱、性能扩展性及工程可维护性**六个维度，评估最新代码库现状，识别潜伏的集成断层与演进瓶颈，并给出可直接落地的分阶段重构路线图，使后续功能迭代更轻松、更稳健。

---

## 1. 总体评估结论（Executive Summary）

经过 PR #2–#5 的集中冲刺，`Personal Manager` 在功能覆盖度与自动化测试规模上取得了实质性进展：离线插件桥 `pm-bridge.js`、媒体解析 IPC、配置 v1–v3 扩展模块导入导出、`/history/removed` 归档页、协议诊断组件、网关实时状态与今日配额统计、`tauri-plugin-opener` 外链打开以及 `src-tauri/tests/acceptance.rs` 黑盒验收套件均已就位，自动化验证达到 **Rust 532 项单元测试 + 9 项黑盒验收测试 + 70 项 Schema 测试 + 前端 354 项 Vitest 测试全部通过，Clippy 零警告**。

但从**代码架构与长期可迭代性**视角审视，本轮 1.3 万行增量也清晰暴露出一个关键拐点信号——**系统的业务逻辑复杂度已经超越“扁平大文件 + 手写多端契约 + Mock 端口测试”所能安全承载的上限**：

1. **巨型文件膨胀进一步加剧**：`src-tauri/src/application/config_service.rs` 在单次迭代中由 3,958 行暴涨至 **8,111 行**（其中生产代码 5,827 行），并开始跨模块复制通知与网关的业务常量；`application/` 层仅 16 个扁平文件已堆积 **34,870 行生产代码**（占整个后端生产代码的 **60.9%**）。
2. **手写多层契约与 Mock 测试掩盖了真实运行态断层**：例如验收记录标记通过的「插件主题切换与跟随系统」，在前端 E2E 测试中因 Mock 了 `ShellPort` 而通过，但在真实调用链上，`src/api/shellPort.ts`（第 140–158 行）与后端 `src-tauri/src/application/read_models.rs`（第 2207–2235 行）仍双双硬编码拦截 `plugin:<manifestId>:<themeId>` 并抛出 `unsupported_theme` 校验错误；同时宿主 `src-tauri/tauri.conf.json` 的 CSP 仍会拦截真实 WebView2 中的 `pm-plugin.localhost` iframe 与 `pm-media.localhost` 媒体资源。
3. **测试可见性妥协击穿了模块封装**：为让外部 `tests/acceptance.rs` 直接调用内部模块，`src-tauri/src/lib.rs` 将全部 8 个顶层内部模块改为 `pub mod`，配合 36 个源码文件中的 `#![allow(dead_code)]`，使编译器丧失了跨模块可见性约束与死代码静态检查能力。
4. **响应式事件总线、连接池读写分离与真流式网络栈三项基础设施欠账仍在**：UI 仍缺少基于 `read_model_revisions` 的后端主动推送失效事件；`RemovedArchivePage.tsx` 因缺少一条归档详情查询命令而在前端最多串行分页拉取 1,000 条全局 Activity 做内存过滤；HTTP/AI 网关仍停留在手写阻塞 `TcpListener` + `unsafe` WinHTTP 全量缓冲的“伪流式 SSE”实现。

> **核心建议**：项目无需推翻重写——其 `domain/` 纯状态机、Windows Job Object 进程监督与 `with_write_txn` 原子写事务底座非常扎实。但在开启下一轮新特性开发前，建议先执行一次**“修闭环 -> 通推流 -> 拆巨石 -> 自动化契约”**的架构整备。

---

## 2. 最新代码库全景量化盘点（`8e6b0b8` vs `c7b2404`）

### 2.1 整体规模与变化对比

| 指标维度 | 前序基线 (`c7b2404`) | 最新基线 (`8e6b0b8`) | 变化趋势与架构含义 |
| --- | --- | --- | --- |
| Rust 核心源码文件 (`src-tauri/src/**/*.rs`) | 53 个文件 / ~89,367 行 | **53 个文件 / 96,611 行** | 文件数未增加，净增 **+7,244 行**全部灌入既有大文件 |
| Rust 生产代码 vs 内联测试 (`#[cfg(test)]`) | ~51,810 / ~37,557 行 | **57,232 / 39,379 行** | 单文件同时承载数千行实现与数千行测试，编译与阅读粒度极粗 |
| Rust 外部集成测试 (`src-tauri/tests/*.rs`) | 1 个文件 / 2,299 行 | **2 个文件 / 3,718 行** | 新增 `acceptance.rs`（1,364 行），补强了跨模块黑盒验证 |
| `application/` 层生产代码占比 | 30,739 行（59.3%） | **34,870 行（60.9%）** | 业务用例层持续吸纳协议转换、SQL 拼装与校验细节，呈“胖应用层”失衡 |
| Tauri IPC 命令总数 (`#[tauri::command]`) | 96 个 | **107 个** | 全部集中在单文件 `commands.rs`（6,283 行）与单表 `generate_handler!` |
| 含 `allow(dead_code)` 的 Rust 源码文件 | 35 个 | **36 个** | 叠加 `lib.rs` 全量 `pub mod` 后，未接线代码被长期静默保留 |
| 前端与 E2E TypeScript (`src/` + `tests/`) | ~116 个文件 | **123 个文件（非空行 44,538 行）** | 生产非空行 29,626 + 测试非空行 14,912；`src/api/client.ts` 增至 2,704 行 |

### 2.2 后端分层代码分布（`src-tauri/src/`）

| 架构分层 | 文件数 | 生产代码行 | 内联测试行 | 总行数 | 分层职责评估 |
| --- | --- | --- | --- | --- | --- |
| `application/` | 16 | 34,870 | 19,373 | **54,243** | **严重过载**：平均每个文件 >2,100 行生产代码，混杂业务编排、SQL 查询与 DTO 映射 |
| `interfaces/` | 6 | 5,451 | 5,879 | **11,330** | `commands.rs` 过胖；`http/mod.rs` 手写 HTTP/1.1 协议栈维护成本高 |
| `protocol/` | 6 | 4,876 | 3,621 | **8,497** | 边界清晰，分帧、PMSP 事件解析、Manifest 协商与安全路径职责正交 |
| `runtime/` | 6 | 4,856 | 3,358 | **8,214** | 质量高，进程树监督、DST/cron5 调度、日志限额与媒体令牌内聚 |
| `infrastructure/` | 4 | 2,902 | 2,991 | **5,893** | 单连接 `Mutex<Connection>` 与手写 `unsafe` WinHTTP 是主要技术债 |
| `domain/` | 6 | 1,722 | 2,276 | **3,998** | **标杆设计**：纯内存状态机与调度计算，零 I/O 依赖，测试比 >1.3:1 |
| `bootstrap/` | 2 | 1,516 | 1,554 | **3,070** | 启动自愈与停机流水线清晰，但对插件动作与媒体令牌的收纳仍不彻底 |
| `platform/` | 5 | 827 | 327 | **1,154** | Windows Job Object、DPAPI、Toast 通知封装精炼且异常安全 |
| `lib.rs` / `main.rs` | 2 | 212 | 0 | **212** | 组合根简洁，但 `pub mod` 全暴露需收敛为受控门面 |

### 2.3 Top 12 巨型文件热点榜

| 排名 | 文件路径 | 总行数 | 生产行 | 测试行 | 本轮增量与风险特征 |
| --- | --- | --- | --- | --- | --- |
| 1 | `src-tauri/src/application/config_service.rs` | **8,111** | 5,827 | 2,284 | **较前次翻倍（+4,153 行）**；单文件硬编码全系统各模块的导入/导出/脱敏/预览逻辑 |
| 2 | `src-tauri/src/application/task_service.rs` | **7,040** | 3,829 | 3,211 | 准入、幂等、排队、并发槽、重试、进程回调与 SQL 高度交织 |
| 3 | `src-tauri/src/application/plugins.rs` | **6,877** | 5,347 | 1,530 | 插件槽位、主题校验、服务绑定、热重载、动作运行管理全部同处一室 |
| 4 | `src-tauri/src/interfaces/tauri/commands.rs` | **6,283** | 2,935 | 3,348 | `AppState` 门面 + 107 个 Tauri 命令 + 错误映射全部集中在单一文件 |
| 5 | `src-tauri/src/application/ai_gateway.rs` | **5,877** | 4,059 | 1,818 | Provider 管理、路由、配额、运行期令牌、外部 Caller ACL、SSE 代理与审计同文件 |
| 6 | `src-tauri/src/application/service_service.rs` | **4,101** | 1,420 | 2,681 | 常驻服务状态演进、就绪握手、自动重启预算与通知合并 |
| 7 | `src-tauri/src/application/read_models.rs` | **3,775** | 2,918 | 857 | 壳导航、概览、详情、搜索、通知及外观设置写操作混布，存在 N+1 查询 |
| 8 | `src-tauri/src/infrastructure/db.rs` | **3,389** | 786 | 2,603 | SQLite 迁移、单锁连接、动态 SQL 只读校验与事务封装 |
| 9 | `src-tauri/src/application/capabilities.rs` | **3,254** | 2,572 | 682 | 外部 HTTP/MCP 统一能力门面与 ACL 授权检查 |
| 10 | `src-tauri/src/bootstrap/lifecycle.rs` | **3,069** | 1,515 | 1,554 | 单实例、启动修复、调度线程与全局停机编排 |
| 11 | `src-tauri/src/runtime/process_supervisor.rs` | **2,968** | 1,393 | 1,575 | Windows 挂起进程创建、Job 绑定、双流排空与协作取消 |
| 12 | `src/api/client.ts` | **2,704** | 2,704 | — | 手写前端全量 DTO 类型定义与 107 个 IPC 调用包装 |

---

## 3. 本轮代码更新（`c7b2404..8e6b0b8`）专项复盘

### 3.1 已有效解决与补齐的工程项（肯定项）

1. **插件离线桥与媒体解析通路打通（`73fa97a`、`5597532`）**：
   - 新增真实 `src-tauri/resources/pm-bridge.js`（762 行，零外部依赖 IIFE），由 `media_protocol.rs:22` 通过 `include_str!` 编译期嵌入，替换了原先的占位脚本。
   - 在 `src-tauri/src/lib.rs:46-70` 与 `commands.rs:731-750` 中引入 `AppState::with_media_protocol`，使 URI Scheme 协议处理器与 IPC 命令共享同一个 `Arc<MediaProtocol>`，消除了此前两边各自持有独立 `MediaTokenStore` 导致签发令牌无法访问的脑裂缺陷。
   - 补齐了 `resolve_plugin_media` 与 `resolve_plugin_media_artifact` 两个 IPC 命令及前端 `FrameBridge` 对应分支（`src/features/plugins/bridge.ts:279-315`）。
2. **`PluginActionManager` 纳入停机触发链（`73fa97a`）**：
   - `AppState::with_media_protocol`（`commands.rs:742-743`）在初始化时调用 `recover_interrupted_runs()` 并通过 `lifecycle.register_plugin_actions(...)` 注册管理器，`Lifecycle::shutdown()`（`lifecycle.rs:1378-1386`）已能通知插件动作取消。
3. **配置导入导出扩展至 v1.1–v1.2 核心领域（`a5abbec`）**：
   - `config_service.rs` 补齐了 `quietHours`、`gateway`、`notificationChannels`、`notificationRoutes`、`aiProviders`、`modelRoutes`、`externalCallers` 以及登记项级 `scheduledInputs`、`allowedMediaRoots`、`aiPolicy`、插件槽位与权限的脱敏导出、差异预览与单事务导入回滚。
4. **前端缺口视图与桌面外链体验修复（`dda654a`、`613b115`、`cd5da48`、`be631aa`、`fb71c03`、`0c0d65b`）**：
   - 补齐 `/history/removed/:registrationId` 只读归档路由（`RemovedArchivePage.tsx`）与 `ProtocolDiagnostics.tsx` 原始协议警告折叠面板。
   - 修复网关监听状态硬编码问题（`commands.rs:765-782` 改为反映 `GatewayHttpServer` 真实监听态与绑定错误）并新增今日配额消耗汇总 `get_gateway_usage_summary`。
   - 引入 `tauri-plugin-opener` 与 `src/components/pages/openExternal.ts`，解决 WebView2 内 `<a target="_blank">` 无法唤起系统默认浏览器的问题，并将 `@tauri-apps/api` 升级至 `^2.13.0` 与后端 crate 对齐。
5. **跨模块黑盒验收套件落地（`b2726f4`、`6f7ff57`）**：
   - 新增 `src-tauri/tests/acceptance.rs`（9 个端到端业务场景）与 `tests/e2e/plugin-acceptance.test.tsx`，并诚实区分了「自动验证通过」与「待真实 Windows 环境人工验证」边界（`docs/acceptance-v1.3.md`）。

### 3.2 本轮增量中暴露的新增设计异味（警示项）

1. **中心化上帝服务反模式（`config_service.rs` 翻倍至 8,111 行）**：新增模块的配置导入导出未采用各领域自治的编解码接口，而是把通知、AI 网关、插件的所有字段校验、默认值和 SQL 读写全部塞进 `config_service.rs`，甚至在 `config_service.rs:86-96` 重新定义了一遍 `MAX_CHANNEL_NAME_CHARS`、`DEFAULT_PROVIDER_TIMEOUT_SECONDS`、`DEFAULT_MAX_CONCURRENT_STREAMS` 等本属于 `channels.rs` 与 `ai_gateway.rs` 的业务常量。未来每加一个领域字段都必须同步修改两处实现。
2. **为迁就集成测试而全量开放 `pub mod`（`src-tauri/src/lib.rs:4-11`）**：将 `infrastructure`、`platform`、`runtime` 等内部实现层全部直接暴露为公开库模块，破坏了分层可见性防火墙。
3. **前端弥补后端读模型缺失引发的客户端全表扫描（`RemovedArchivePage.tsx:76-99`）**：详见 §5.4。
4. **Tauri Capability 权限粒度过宽（`src-tauri/capabilities/default.json:9-10`）**：为打开 `http/https` 外链同时开启了无路径限制的 `opener:allow-open-path`，详见 §5.1。

---

## 4. 值得长期坚守的四大架构优势

在后续任何重构中，以下四项已被代码证明高度成功的架构决策应当作为**核心不变量**严格保留：

1. **零 I/O 纯函数领域内核（`src-tauri/src/domain/`）**：
   - `task_state.rs`、`request_state.rs`、`service_state.rs`、`schedule.rs` 完全不依赖数据库、文件系统、时钟或 Tokio，清晰拆解了 `TaskRequest`（受理/幂等/排队）-> `Execution`（并发槽位/重试周期）-> `Attempt`（单次 OS 进程）三级语义，使最易出错的并发边界可以用纯内存表驱动测试穷举。
2. **工业级 Windows 进程生命周期与路径安全防线**：
   - `runtime/process_supervisor.rs` 与 `platform/windows/job.rs` 严格执行 `CREATE_SUSPENDED` -> `AssignProcessToJobObject`（开启 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）-> 失败即终止挂起进程 -> 成功后 `ResumeThread`，从 OS 内核层面杜绝孤儿孙进程逃逸。
   - `protocol/path_resolver.rs` 与 `application/history_service.rs` 对目录包含关系、符号链接/重解析点（Reparse Point）越界以及裸程序仅搜索系统 `PATH`/`PATHEXT`（拒绝隐式搜索包目录或 CWD）的校验极为严密。
   - `platform/windows/credentials.rs` 基于当前用户 DPAPI 实行 fail-closed 加密，配合 `zeroize` 擦除内存明文与运行结束后覆写删除 `context.json`，安全基线扎实。
3. **`Database::with_write_txn` 单写事务原子性不变量（`src-tauri/src/infrastructure/db.rs`）**：
   - 强制要求每次状态变更在同一个 SQLite `BEGIN IMMEDIATE` 事务内原子写入「业务表变更 + `activities` 审计记录 + `read_model_revisions` 递增」，从根源上消除了状态与时间线不一致的半提交状态。
4. **面向测试替身的正交端口抽象**：
   - 后端通过 `Clock`、`ScriptExecutor`、`ServiceProcessFactory`、`HttpTransport`、`SecretProtector`、`SingleInstance` 注入，前端通过 `ShellPort` 与 `PagesPort` 隔离，使 900+ 项前后端测试无需真实外网或桌面弹窗即可毫秒级稳定复现。

---

## 5. 深度架构与程序设计问题诊断（按优先级分级）

### [P0-1] 宿主安全配置与生命周期闭环缺口（实机运行阻断项）

**问题现象与代码证据**：
1. **宿主 CSP 仍会拦截插件沙箱 iframe 与本地媒体流（`src-tauri/tauri.conf.json:25`）**：
   - 当前配置为：
     `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src 'self' ws://localhost:5173 ipc: http://ipc.localhost`
   - 未声明 `frame-src` 与 `media-src`（回退至 `default-src 'self'`），且 `img-src` 未放行 `http://pm-media.localhost`。在真实打包的 WebView2 环境中挂载 `http://pm-plugin.localhost/<id>/...`、单机开发视图 `http://127.0.0.1:*` 或加载 `pm-media` 图片/音视频时，会被宿主页面 CSP 直接拦截（由于 Vitest/jsdom 不执行浏览器级 CSP，自动测试无法捕获此问题）。此外，生产配置中仍残留开发期 HMR 地址 `ws://localhost:5173`。
2. **停机流水线未等待运行中的插件动作排空即清理运行目录（`src-tauri/src/bootstrap/lifecycle.rs:1378-1450`）**：
   - `Lifecycle::shutdown()` 在第 1384 行调用了 `manager.request_shutdown()`，但随后的全局宽限期等待循环（第 1419–1433 行）与超时强制终止阶段（第 1436–1449 行）**仅检查 `active_execution_count()` 和 `live_service_session_count()`，未检查 `PluginActionManager` 中仍在运行的子进程数**，便直接在第 1450 行执行 `scrub_all_run_directories(&self.inner.data_dir)`，存在进程退出写盘与目录清理竞态。
   - 同时，`PluginActionManager` 仍在 `AppState::with_media_protocol`（`commands.rs:738-744`）中构造后再通过 `lifecycle.register_plugin_actions(...)` 反向回填给 `Lifecycle`，组合根所有权倒置。
3. **`MediaTokenStore` 主动吊销钩子在生产代码中零调用（`media_protocol.rs:680`、`media_token.rs:355-370`）**：
   - 全局检索可见，`MediaProtocol::revoke_registration` 与 `MediaTokenStore::revoke_all` **仅在 `#[cfg(test)]` 单元测试中被调用**。在 `commands.rs` 的 `set_plugin_permissions`（第 1476 行）、`set_plugin_media_roots`（第 1503 行）、`reload_plugin`（第 1541 行）、`archive_registration` 以及 `Lifecycle::shutdown()` 中均未主动清理已签发的内存媒体令牌。虽然 `handle_media` 二次读取了数据库权限做兜底，但违背了 `doc/02 §4` 与 `doc/03 §27`“撤权/重载/停机即时吊销令牌表”的纵深防御设计。
4. **`capabilities/default.json` 授予了过宽的本地路径打开权限（`src-tauri/capabilities/default.json:9-10`）**：
   - `openExternal.ts` 仅调用 `openUrl` 打开 `http/https` 链接，从未调用 `openPath`；但 `default.json` 却额外开启了无 scope 限制的 `"opener:allow-open-path"`。在桌面端安全模型（`doc/04 §15.4-1` 禁止直接执行高风险产物）下，应移除 `opener:allow-open-path` 并为 `opener:allow-open-url` 限定 `http://*` 与 `https://*` URL scope。

**改进方案**：
- 拆分 `tauri.conf.json` 正式 CSP 与开发期 `tauri.dev.conf.json` CSP；正式 CSP 显式增补 `frame-src http://pm-plugin.localhost http://127.0.0.1:* http://localhost:*; media-src 'self' http://pm-media.localhost blob:; img-src 'self' http://pm-plugin.localhost http://pm-media.localhost data: blob:`，移除正式包中的 `ws://localhost:5173`。
- 将 `PluginActionManager` 与 `MediaTokenStore` 下沉至 `Lifecycle::start` 内部统一创建持有；在 `Lifecycle::shutdown()` 的等待与强制终止阶段纳入 `plugin_actions.active_run_count()`，并在撤权、改根目录、热重载、归档及停机时联动调用 `media_tokens.revoke_registration(id)` / `revoke_all()`。

---

### [P0-2] 前后端契约断层与插件混合 UI“半接线”风险

**问题现象与代码证据**：
1. **插件主题在真实运行态无法保存（Mock 测试假阳性案例）**：
   - `docs/acceptance-v1.3.md` 将 `A-12.3-06`（插件主题切换与参与 `system` 首选主题）标为自动测试通过，原因是 `tests/e2e/plugin-acceptance.test.tsx` 直接 Mock 了 `ShellPort.updateAppearanceSettings`。
   - 但在真实生产链路中：
     - 前端适配器 `src/api/shellPort.ts:140-158` 的 `toBackendThemePreference` / `toBackendBuiltinTheme` 仅放行 `'system' | 'notion-linear' | 'cyberpunk-2077'`，遇到 `plugin:<manifestId>:<themeId>` 直接抛出 `unsupported_theme`；
     - 后端 `src-tauri/src/application/read_models.rs:49-55` 与 `update_appearance_settings`（第 2207–2235 行）同样使用硬编码常量 `BUILT_IN_THEMES` / `BUILT_IN_PREFERRED_THEMES` 拒绝一切插件主题 ID（注释仍停留在 *"Plugin themes are not selectable until the plugin theme catalogue exists"*），尽管 `plugins.rs` 的 `theme_catalog()` 与 `config_service.rs` 的主题导入早已实现！
2. **离线桥 `pm-bridge.js` 全量暴露 API，但宿主 `FrameBridge` 仍有 26/33 个方法抛 `notWired`**：
   - `src-tauri/resources/pm-bridge.js:629-755` 在沙箱 iframe 内完整挂载了 `window.pm.{context, theme, ui, action, storage, media, ai, capabilities, notify, host}` 共 33 个方法。
   - 然而宿主侧 `src/features/plugins/bridge.ts:316-343` 目前仅接通了 `context.get`、`ui.setHeight`、`action.start`、`action.cancel`、`media.resolve`、`media.resolveArtifact` 等 7 个方法，其余 **26 个方法**（含 `storage.get/set/delete/listKeys`、`ai.models/chat/chatStream/abortStream`、`notify.send`、`host.openExternalUrl/revealPath` 及全部 15 个 `capabilities.*` 方法）一律直接 `throw notWired(...)`。甚至后端已完成实现的 `PluginKvStore`（`application/plugin_kv.rs`）也尚未在 `commands.rs` 暴露读写键值 IPC 命令（目前仅有 `get_plugin_kv_usage` 与 `clear_plugin_kv`）。第三方插件开发者按协议调用 `window.pm.storage.get()` 会立即收到运行期异常。
3. **五层手写 IPC 契约同步成本高昂**：
   - 每新增或修改一个字段，开发者需手工同步修改：① Rust 应用层 DTO -> ② `commands.rs` 命令签名 -> ③ `src/api/client.ts`（2,704 行） -> ④ `src/api/shellPort.ts` 或 `src/components/pages/port.ts` + `clientPort.ts` -> ⑤ `src/test/helpers.tsx` Mock 桩。不仅繁琐，而且极易出现上述“测试桩通过、真实适配器拦截”的契约漂移。

**改进方案**：
- **立即修复插件主题持久化闭环**：将外观设置写操作从 `read_models.rs` 迁回设置/插件应用服务，校验 `plugin:<manifestId>:<themeId>` 是否存在于已启用插件的 `theme_catalog`（及其明暗属性是否匹配 `preferredLightTheme` / `preferredDarkTheme`），并移除 `src/api/shellPort.ts:140-158` 的硬编码拦截；增补一条穿透 `createTauriShellPort` 的契约测试。
- **对齐 `window.pm` 桥能力**：后端 `commands.rs` 暴露受权限门控的插件 KV CRUD、插件侧通知发送、受授权目标约束的 `capabilities.*` 与 AI 代理 IPC，在 `bridge.ts` 逐项接通；对当前版本确属规划外的方法，不在 `pm-bridge.js` 伪装挂载或在 `manifest` 能力协商阶段提前显式拦截。
- **引入类型契约自动生成**：在 Rust DTO 上引入 `specta` + `tauri-specta`（或基于 `schemars` 生成 TypeScript 定义），自动产出 `src/api/generated.ts`，消灭 2,700+ 行手写 DTO 与参数映射胶水代码。

---

### [P0-3] 模块粒度失衡（上帝文件膨胀）与 Crate 封装边界失守

**问题现象与代码证据**：
1. **单文件职责严重超载**：
   - `config_service.rs`（8,111 行）、`task_service.rs`（7,040 行）、`plugins.rs`（6,877 行）、`commands.rs`（6,283 行）、`ai_gateway.rs`（5,877 行）均将「公开 DTO + 领域规则编排 + 底层 SQL 读写 + 辅助工具 + 数千行集成测试」塞在同一文件中。这导致每次局部修改都会触发超大编译单元重编、Git 多人/多分支合并极易冲突、AI 辅助编码或人工审查时上下文窗口被大量无关代码挤占。
2. **开闭原则（OCP）缺失导致跨模块常量与规则复制**：
   - `config_service.rs:86-96` 重复声明了通知渠道与网关的限额/默认超时常量，校验逻辑与 `notification_router.rs`、`ai_gateway.rs`、`plugins.rs` 平行维护两份。
3. **Crate 根部全量 `pub mod` + 36 处 `#![allow(dead_code)]`**：
   - `src-tauri/src/lib.rs:4-11` 将全部内部模块暴露为 `pub mod`，使得外部测试甚至未来子 crate 可以绕过应用门面直接耦合 `infrastructure` 或 `platform` 细节，同时配合泛滥的 `#![allow(dead_code)]` 彻底屏蔽了 Rust 编译器对废弃结构体与未接线函数的告警（例如 `MediaProtocol::revoke_registration` 长期无人调用却无任何编译提示）。
4. **前端页面目录扁平堆积**：
   - `src/components/pages/` 下扁平存放了 **41 个文件**（同时混杂 `Task*`、`Service*`、`Gateway*`、`History*`、`Protocol*` 页面、领域模型与通用 Hook），偏离了 `doc/02 §5` 按业务特性（`features/tasks`、`features/services`、`features/gateway`、`features/history`、`shared/ui`）垂直切分的设计规范。

**改进方案**：
- **为 `ConfigService` 引入分段编解码器（`ConfigSectionCodec` Trait）**：定义统一的 `export(&Connection) / validate_and_diff(&Value) / apply(&Transaction)` 接口，由 `notifications`、`gateway`、`plugins`、`tasks` 各自实现并注册到 `ConfigService`，将 8,111 行的 `config_service.rs` 拆解回各所属子域，彻底消除重复常量与双份校验。
- **按子域目录化拆分后端大模块**（详见 §6 阶段三目录树），并将超过 500 行的内联 `#[cfg(test)] mod tests` 拆分为同目录独立 `tests.rs` 子模块文件。
- **收敛 `lib.rs` 公开面**：将内部模块恢复为 `pub(crate) mod`，仅导出专供黑盒验收与组合根使用的窄门面模块（如 `pub mod testing_facade` 或核心应用接口），随后分批移除 36 个文件中的 `#![allow(dead_code)]`。

---

### [P1-1] 前后端响应式同步断层与客户端聚合反模式

**问题现象与代码证据**：
1. **缺少后端到前端的失效推送总线（Push Invalidation Bus）**：
   - 后端每次写库虽已在 `Database::with_write_txn` 原子递增 `read_model_revisions`（`scope = 'global'`），但 `src-tauri/src/lib.rs:180-195` 仅向前端 `emit("pm-navigate", ...)`，从未发射任何读模型失效事件。
   - 前端 `src/api/shellPort.ts:381-392` 的 `subscribeNavigation` 也仅监听 `pm-navigate`。因此当发生**定时计划自动触发、后台重试完成、常驻服务异常退出/自动重启、外部 Bot 通过 HTTP/MCP 触发任务、AI 配额熔断告警**时，若用户不主动切换路由或点击刷新，侧栏徽标、概览页、详情页与通知中心均处于静默陈旧状态。
2. **插件动作完成依赖 400ms 高频全表轮询（`src/features/plugins/actionRunner.ts:75-100`）**：
   - `waitForPluginAction` 每 400ms 轮询调用一次 `listPluginActionRuns(registrationId, 50)` 拉取最近 50 条记录并在前端查找 `runId`，无退避且随并发 iframe 数量线性放大 IPC 负载。
3. **实时日志组件未接线增量订阅（`src/components/pages/ManagedLog.tsx:161-178`）**：
   - `LogViewer.tsx` 已设计好 `subscribe` 增量流接口，但 `ManagedLog.tsx` 未传入该 prop，运行中任务/服务日志无法流式自动追加。
4. **`RemovedArchivePage.tsx` 前端循环分页扫描反模式（`src/components/pages/RemovedArchivePage.tsx:76-99`）**：
   - 本轮新增的已移除归档页由于缺少后端归档快照查询命令，在前端连续循环发起最多 **10 次串行 IPC 请求**（`MAX_ACTIVITY_PAGES = 10` × `ACTIVITY_PAGE_SIZE = 100`），把最多 1,000 条全局活动拉到浏览器内存中过滤 `registrationId`，且页面被迫提示用户*“版本 / 路径等需要归档快照读取命令的字段，后端尚未提供”*——而事实上软删除后的 `registered_scripts` 表中原本就完整保存着该登记项的 `name`、`kind`、`manifest_id`、`version`、`path` 与 `removed_at`！

**改进方案**：
- 在 `Database` 注册事务提交后钩子（Post-Commit Hook，严禁在锁内或事务提交前发射），携带最新 `{ revision, scopes }` 经节流合并（如 50–100ms 窗口）向前端 `app_handle.emit("pm-invalidation", payload)`；前端 `useShellInvalidation` 对比本地已见 `revision` 后精准触发当前活动读模型重拉。
- 在 `ReadModels` 新增单次索引查询命令 `get_archived_registration_detail(registration_id)`（直接读取 `WHERE id = ? AND removed_at IS NOT NULL` 的快照字段 + 按索引 `idx_activities_registration_id` 分页读取关联活动），一步替代 `RemovedArchivePage.tsx` 的 10 页全表扫描并补全版本与路径展示。
- 为插件动作终态与日志追加接入 Tauri Event / `tauri::ipc::Channel`，移除 `actionRunner.ts` 的 400ms 轮询。

---

### [P1-2] SQLite 单连接互斥锁、`read_json` 二次序列化开销与 N+1 查询

**问题现象与代码证据**：
1. **单把 `Mutex<Connection>` 抹平了 WAL 读写并发能力（`src-tauri/src/infrastructure/db.rs:202-360`）**：
   - 尽管开启了 `PRAGMA journal_mode = WAL`（支持 1 写多读并发），但 `Database` 结构体将唯一连接包裹在 `Mutex<Connection>` 中，`commands.rs` 的 `spawn_blocking` 只读请求、调度线程、HTTP/MCP 网关鉴权、插件静态资源读取与后台写事务全部排队争抢同一把锁。
2. **`read_json` 热路径开销过高（`src-tauri/src/infrastructure/db.rs:315-360`）**：
   - 每次只读查询均在运行时对 SQL 字符串做词法扫描校验，动态安装/卸载 SQLite `authorizer` 回调（`QueryOnlyScope`），再将结果集每行逐列反射装箱为 `Vec<serde_json::Map<String, Value>>` 后二次转换为业务结构体。
3. **读模型存在 N+1 查询与字符串错误隧道**：
   - `src-tauri/src/application/read_models.rs` 在映射活动列表与任务卡片时（如第 1487–1536、1656–1688 行附近）存在按行再查关联表的 N+1 模式。
   - `src-tauri/src/application/task_service.rs` 仍在 `with_write_txn` 闭包内把业务冲突编码为 `"TASKERR:..."` 字符串塞进 `DbError::Execution` 再在事务外做字符串前缀拆包，脆弱且难以扩展。

**改进方案**：
- 将 `Database` 拆分为 **1 个写连接（`Mutex<Connection>`，专供 `with_write_txn`）+ 固定大小只读连接池（如 4 个开启 `SQLITE_OPEN_READ_ONLY` + 初始化时一次性配置 `PRAGMA query_only = ON` 的连接）**，彻底释放 WAL 并发读能力并省去每次查询安装/卸载 Authorizer 的开销。
- 将 `with_write_txn` 签名升级为泛型错误 `with_write_txn<T, E: From<DbError>>(...)`，让领域错误直接以强类型枚举穿透事务回滚边界，废除 `"TASKERR:"` 字符串协议。
- 热路径查询改用 `rusqlite::Row` 直接强类型映射，并用 `LEFT JOIN` 或 `WHERE id IN (...)` 批量预取替代 `read_models.rs` 中的循环单行查询。

---

### [P1-3] 手写阻塞式 HTTP/1.1 网关、`unsafe` WinHTTP 伪流式 SSE 与悬空的 `RequestWatch`

**问题现象与代码证据**：
1. **架构规范与实际依赖偏离（`doc/02 §2` vs `src-tauri/Cargo.toml`）**：
   - `doc/02 §2` 明确选型 `axum`（回环网关）与 `reqwest`（外部通知与上游 AI 转发），且工程已引入 `tokio = { features = ["full"] }`；但实际代码手写了阻塞式 HTTP/1.1 服务端与近 700 行 `unsafe` WinHTTP C FFI。
2. **伪流式 SSE 破坏首字延迟并放大内存峰值（`interfaces/http/mod.rs`、`infrastructure/channels.rs`、`application/ai_gateway.rs`）**：
   - 当前 `HttpTransport` 与 `OutgoingResponse` 的响应体均为完整内存缓冲（`Vec<u8>` / `String`）。当调用 `/v1/chat/completions`（`stream: true`）时，WinHTTP 同步阻塞等待上游大模型生成完**全部** Token 后，才一次性返回给网关再逐行回放给客户端——流式接口的首字响应时间（TTFT）退化为整段回复总耗时，且无法在客户端断开连接时及时中断上游计费生成。
3. **无界 OS 线程模型与悬空的 `RequestWatch`**：
   - `interfaces/http/mod.rs` 主循环通过 `set_nonblocking(true)` + 10ms `thread::sleep` 轮询接受连接，并为每个连接无上限 `std::thread::spawn` OS 线程，不支持 `Transfer-Encoding: chunked`。
   - `application/request_watch.rs`（2,778 行，完整实现了多调用方隔离、进度节流合并、撤权中断与终态快照）至今未挂载到 `interfaces/http/mod.rs` 的 `/executions/{id}/watch` 路由或 Tauri IPC 流上，成为悬空模块。

**改进方案**：
- 按 `doc/02 §2` 引入 `axum` 与 `reqwest`（启用 `rustls-tls` 或系统原生 TLS + `stream` 特性），复用 Tauri 内置 Tokio Runtime：
  - 将 `HttpTransport` 升级为支持异步字节流（`BoxStream<Result<Bytes, TransportError>>`），实现真正的端到端增量 SSE 转发、连接断开即刻取消上游请求与流尾用量记账；
  - 用 `axum` 路由 + `tower::limit::ConcurrencyLimitLayer` 替代手写阻塞 `TcpListener` 与每连接 OS 线程；
  - 将 `RequestWatch` 正式挂载到 HTTP SSE `/executions/{id}/watch` 与桌面端执行详情实时订阅。

---

### [P2-1] 数据演进基线冻结、高频表生命周期 GC 与工程自动化护栏

**问题现象与代码证据**：
1. **单文件首发 SQL 膨胀与宽表耦合（`src-tauri/migrations/0001_initial_schema.sql`）**：
   - 开发期直接原地修改 `0001_initial_schema.sql` 的策略在 v1.3 验收完成后已到达临界点；其中 `registered_scripts` 单表累积了 24 个字段，混杂任务、服务与插件专属列（`plugin_ui_root`、`dev_ui_url`、`action_concurrency_limit`、`kv_schema_version` 等）。一旦进入实际安装测试或发布阶段，原地改 `0001` 将导致存量用户库无法平滑升级。
2. **高频增长表缺少定期保留清理（Retention GC）与计划遗留收尾项**：
   - `log_writer.rs` 已实现日志文件按天数与总容量淘汰，但 SQLite 中的 `gateway_audit_ledger`、`notification_deliveries`、`activities` 及历史 `task_requests`/`executions` 尚无后台定期裁剪机制（`docs/superpowers/plans/2026-12-23-personal-manager-v1.3.md` 第 50、61、65、66 行亦明确记录了剩余未收尾项：`sortOrder` 排序列持久化、`allowedInputRoots` 外部调用方校验、通知事件类型过滤、投递记录与审计台账保留清理）。
3. **缺少 CI 流水线与前端静态 Lint 门禁**：
   - 仓库尚无 `.github/workflows` 自动门禁，`package.json` 亦未配置 Biome 或 ESLint 来机器化守护“组件层禁止直接调用 `@tauri-apps/api`、禁止硬编码颜色字面量”等架构红线。

**改进方案**：
- 以 v1.3 验收版本为界**立即冻结 `0001_initial_schema.sql`**（可在测试中锁定其 SHA-256 摘要），后续表结构演进（含 `sort_order`、`allowed_input_roots` 及插件扩展表垂直拆分）一律走 `0002_*.sql` 前向迁移并编写升级回放测试。
- 在 `Lifecycle` 启动后空闲窗口及每日定时任务中接入数据库 Retention GC（按保留天数与最大行数分批 `DELETE ... LIMIT 1000`，避免长写事务锁库）。
- 新增 `.github/workflows/ci.yml`（Windows runner 执行 `cargo clippy --all-targets -- -D warnings`、`cargo test`、`npm run build`、`npx vitest run`）并接入 `Biome` 静态检查。

---

## 6. 分阶段演进与重构路线图（低风险渐进式）

为避免大爆炸式重写影响稳定性，建议按以下四个独立可交付阶段推进，每阶段完成后均可保持全量测试绿灯：

### 阶段一：v1.3 实机收官与阻断级闭环修复（预计 1–3 天）

| 序号 | 改造动作 | 涉及核心文件 | 预期收益 |
| --- | --- | --- | --- |
| 1.1 | 修正宿主 CSP（放行 `pm-plugin.localhost` / `pm-media.localhost` 的 `frame-src`、`media-src`、`img-src`），分离开发期 `ws://localhost:5173`；移除 `capabilities/default.json` 中多余的 `opener:allow-open-path` | `src-tauri/tauri.conf.json`、`src-tauri/capabilities/default.json` | 消除真实打包 WebView2 下插件 iframe 与媒体预览被 CSP 拦截的阻断缺陷，收紧最小权限 |
| 1.2 | 打通插件主题真实持久化校验（校验插件主题目录存在性与明暗属性匹配），移除前后端硬编码内置主题白名单拦截，补齐真实端口测试 | `src/api/shellPort.ts`、`src-tauri/src/application/read_models.rs`（迁入设置服务） | 修复真实环境下无法切换插件主题与首选主题的契约断层 |
| 1.3 | 将 `PluginActionManager` 与 `MediaTokenStore` 收归 `Lifecycle` 统一创建；停机等待循环纳入活跃插件动作数；在撤权/改根目录/重载/归档/停机时主动吊销 `MediaToken` | `src-tauri/src/bootstrap/lifecycle.rs`、`src-tauri/src/interfaces/tauri/commands.rs`、`src-tauri/src/lib.rs` | 彻底消除组合根反向注入、停机擦除目录竞态与残留媒体令牌 |
| 1.4 | 新增 `get_archived_registration_detail` 读模型与 IPC，直接查询软删除登记快照与索引活动，替换前端 10 页循环扫描 | `src-tauri/src/application/read_models.rs`、`src/components/pages/RemovedArchivePage.tsx` | 将归档页打开时的最多 10 次串行 IPC 降为 1 次，补齐归档版本与原路径展示 |

### 阶段二：响应式失效推流与插件桥能力补齐（预计 1 周）

| 序号 | 改造动作 | 涉及核心文件 | 预期收益 |
| --- | --- | --- | --- |
| 2.1 | 在 `Database::with_write_txn` 提交后触发节流事件 `pm-invalidation`（携带 `revision` 与变更域），前端 `shellPort` 与页面按 `revision` 自动增量同步 | `src-tauri/src/infrastructure/db.rs`、`src-tauri/src/lib.rs`、`src/api/shellPort.ts`、`src/components/shell/useShellInvalidation.ts` | 后台计划触发、服务恢复、外部网关调用与熔断告警秒级实时反映到 UI |
| 2.2 | 为插件动作终态与运行日志接入事件推送/`Channel`，移除 `actionRunner.ts` 400ms 轮询，打通 `ManagedLog.tsx` 的 `subscribe` | `src/features/plugins/actionRunner.ts`、`src/components/pages/ManagedLog.tsx`、`src-tauri/src/application/plugins.rs` | 降低空闲与多插件挂载时的 IPC 轮询开销，实现丝滑实时日志追加 |
| 2.3 | 补齐 `PluginKvStore` 读写 IPC、`notify.send`、`host.openExternalUrl`、`capabilities.*` 与 `ai.*` 宿主桥路由，清空 `bridge.ts` 中的 26 处 `notWired` | `src-tauri/src/interfaces/tauri/commands.rs`、`src/features/plugins/bridge.ts` | 让 `pm-bridge.js` 暴露的 `window.pm` 契约名副其实，支撑复杂第三方 iframe 插件开发 |

### 阶段三：模块化拆解与 IPC 类型契约自动化（预计 1–2 周）

建议将后端与前端巨型目录按高内聚业务子域重组为如下结构：

```text
src-tauri/src/
├── lib.rs                          # 内部模块全部改回 pub(crate) mod，仅暴露窄门面
├── application/
│   ├── config/                     # 原 8,111 行 config_service.rs 拆解：
│   │   ├── mod.rs                  #   ConfigService 编排器 + ConfigSectionCodec Trait
│   │   ├── schema_v1_v3.rs         #   版本识别、脱敏守卫与预览令牌
│   │   ├── registrations_codec.rs  #   登记项、任务策略与计划编解码
│   │   ├── notifications_codec.rs  #   通知渠道、路由与免打扰编解码
│   │   ├── gateway_codec.rs        #   AI Provider、模型路由与外部 Caller 编解码
│   │   └── plugins_codec.rs        #   插件槽位、权限与服务绑定编解码
│   ├── tasks/                      # 原 7,040 行 task_service.rs 拆解（admission / execution / retry / repo）
│   ├── plugins/                    # 原 6,877 行 plugins.rs 拆解（slots / themes / bindings / reload / actions）
│   ├── gateway/                    # 原 5,877 行 ai_gateway.rs 拆解（providers / quota / tokens / proxy / audit）
│   └── ...
└── interfaces/tauri/
    ├── state.rs                    # AppState 只保留薄委托
    └── commands/                   # 原 6,283 行 commands.rs 按 8 个子域文件拆分（shell / tasks / services / plugins / gateway / notifications / config / history）

src/
├── api/generated.ts                # 由 specta / tauri-specta 自动生成 DTO 与类型安全 invoke 包装
├── features/                       # 原 components/pages/ 41 个扁平文件按特性归位：
│   ├── dashboard/
│   ├── tasks/
│   ├── services/
│   ├── gateway/
│   ├── notifications/
│   ├── config/
│   ├── history/
│   └── plugins/
└── shared/ui/                      # 通用原子组件、布局壳与基础 Hooks
```

同步执行：将 `lib.rs` 恢复为 `pub(crate) mod`，逐模块清理 36 个文件中的 `#![allow(dead_code)]`，开启编译器死代码守卫。

### 阶段四：存储并发化、真异步网络栈与工程护栏（预计 1–2 周）

1. **SQLite 读写分离与强类型映射**：重构 `Database` 为 `1 Writer + N Read-Only WAL Connections`，升级泛型错误事务 `with_write_txn<T, E>` 移除 `"TASKERR:"` 字符串前缀，消除 `read_models.rs` 的 N+1 查询与 `read_json` 动态中间 Map 分配。
2. **`axum` + `reqwest` 真流式网关升级**：替换 `interfaces/http/mod.rs` 手写阻塞监听器与 `infrastructure/channels.rs` 的 `unsafe` WinHTTP FFI，打通上游到下游的零全量缓冲增量 SSE 流，并将 `RequestWatch` 挂载到 `/executions/{id}/watch`。
3. **迁移冻结、表级 GC 与 CI 门禁**：锁定 `0001_initial_schema.sql` 摘要，启用 `0002` 前向迁移补齐 `sortOrder`、`allowedInputRoots` 与表级保留期清理（`gateway_audit_ledger` / `notification_deliveries` / `activities`），上线 `.github/workflows/ci.yml` 与 `Biome`。

---

## 7. 架构整备验收指标（Definition of Done）

完成上述演进后，可用以下客观工程指标衡量架构健康度：

- **模块复杂度受控**：单一 `.rs` / `.ts(x)` 生产代码行数全部控制在 **1,200 行以内**（当前最高为 `config_service.rs` 5,827 行生产代码 / 总计 8,111 行）。
- **静态封装严密**：`src-tauri/src/` 中全局文件级 `#![allow(dead_code)]` 数量由 **36 降至 0**；`lib.rs` 不直接暴露 `infrastructure` / `platform` 内部模块。
- **契约零手写漂移**：前端不再手写后端镜像 DTO；真实 `createTauriShellPort` + 后端命令集成测试覆盖插件主题持久化与全部已声明 `window.pm` 桥方法，`notWired` 数量清零。
- **响应式与流式达标**：任意后台状态写入后桌面端 UI 在 **≤ 150ms** 内通过 `pm-invalidation` 自动同步，插件动作零轮询；AI 网关 `stream: true` 首字延迟（TTFT）与上游首 chunk 到达时间对齐，不再等待整包生成完成。
- **存储与安全闭环**：只读查询与写事务不再争抢同一把 `Mutex<Connection>`；真实打包 WebView2 环境下沙箱 iframe、媒体 Range 拖动、撤权即时中断全部实测通过。
