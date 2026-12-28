# Personal Manager v1.3 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在 Windows 交付 doc/01 §12.1–12.4 全部 30 项能力，支持规定的脚本包与配置格式；首发只初始化新库。

**Architecture:** 以工作树 doc/01、02 v1.3、03 PMSP 1.3、04 v1.8 和 独立插件仓库 ../PersonalManager-Plugins/docs 中的两份开发协议（已从 doc/external 迁出）为准，替代 2026-11-14 计划的任务顺序及冲突约定。领域只计算决策，应用服务独占写事务，Tauri、HTTP、MCP 与插件按授权调用同一用例。UI 使用读模型和有版本的事件，不自行推演状态。

**Tech Stack:** Tauri 2 / Rust / rusqlite / Tokio / Windows Job Object / React 18 / TypeScript strict / JSON Schema 2020-12 / schemars / hmac / sha2。

---

## 执行规则与文件约定

执行时以工作树为准。按用户确认，尚未发布，不迁移开发期数据库：直接修订唯一的 src-tauri/migrations/0001_initial_schema.sql，保留嵌入式初始化和版本记录，正式发布后才追加前向迁移。只用临时库测试，不删除或覆盖本地已有数据库。配置导入、插件升级与 KV 迁移仍须验收。保留旧配置样本，不提交用户的 doc/ 改动。Rust 路径相对 src-tauri/src，前端相对 src，测试默认同文件 Rust cfg(test) 或同名 .test.ts(x)。designer 负责所有界面实现和界面聚焦验证；后端由 fixer 实现及聚焦验证，编排者负责集成验证。每项单独执行以下步骤，完成双评审才勾选：

- [ ] 写下该项列出的成功与失败样本；运行 `cargo test --manifest-path src-tauri/Cargo.toml <模块名>` 或 `npm exec -- vitest run <测试路径>`，确认因目标行为缺失而失败。
- [ ] 只修改列出的文件、必要的 mod.rs 和依赖清单；复跑同一命令要求退出 0。仅暂存该项文件，按 `feat(<模块名>): <行为>` 提交。
- [ ] 规格评审对照所列章节和外部协议；修复复审后独立做质量评审。记录版本、命令、退出码和剩余手工验证，不把测试替身当 Windows 验收。

## 0 工程与数据基线（02 §13、§20.5）

- [x] 0.4Q `22d4825` 嵌入首发 SQL，默认开库不读取源码目录。数据库测试覆盖失败回滚、重开和版本记录；质量复审通过。实际安装包冒烟见 5.1。
- [x] 0.5 `4beaedd` 直接修改 0001_initial_schema.sql 和 infrastructure/db.rs 测试。按 02 §13.1 在空库建 task_requests、request_dedup，去掉 task_queue_markers，按登记项+计划时刻部分唯一，保留 last_scheduled_at 高水位。登记路径和 manifest_id 分别建 WHERE removed_at IS NULL 部分唯一索引，验证归档后可重新登记。补齐 service_sessions.trigger_type、caller_id、service_bindings 双向索引、登记包代次/指纹/协商摘要/授权修订/KV 版本及 artifacts 截断位。验证初始化失败回滚、重开幂等，`PRAGMA foreign_key_check` 无行。
- [x] 0.6 `58876e9`、`ad6e980` 在同一 0001 与 infrastructure/db.rs 测 preferred_light_theme、preferred_dark_theme、density、max_parallel_executions（1..16，默认 4）、auto_restart_enabled（默认关闭）。旧主题值只在配置导入时转换。为只读查询提供不递增 revision 的受限入口。
- [x] 0.7 `0d3b96b`、`f7a695d`、`44509ca` domain/request_state.rs、types.rs、task_state.rs、schedule.rs、service_state.rs 与 0001、数据库枚举测试同步更新。按 01 §8、03 §28 验证跳过/替换不生成 Execution、等待重试占并发、队位替换、并行上限、禁用恢复时保留故障、按登记项去重。禁止领域依赖 IO。
- [x] 0.8 `c57f049` schemas/pmsp/v1/manifest.schema.json、runtime-context.schema.json、events/ui-blocks.schema.json、schemas/config-export/v3.schema.json、src-tauri/tests/test_schemas.rs：测试结构 1/2 能力边界、插件无进程入口、inputs、协商结果与凭据脱敏。保留 v1 校验；启用格式断言，拒绝错误时间与跨类型触发器。阶段验证：147 项单元测试、69 项 schema 测试通过，Clippy `-D warnings` 退出 0。

## 1 协议和登记（03 §4–17、§23，01 §6.1、6.14）

- [x] 1.1 `e884c26`、`449a55a`、`ad745c6` protocol/framer.rs、event_parser.rs：按分块、CRLF、EOF、非法 UTF-8、1 MiB 行、64 KiB 事件边界做表测。仅 stdout 行首 `@@PM_EVENT ` 识别；七类事件及 ui.blocks 按协商分派，非法/未知只记警告，保留可诊断载荷。无效块原位占位，不丢弃有效兄弟块。
- [x] 1.2 `7ae838a` protocol/manifest_loader.rs、path_resolver.rs、context_builder.rs：结构版本和协议版本分离，测试最低版本、必需能力、目录边界、重解析点、PATH/PATHEXT、任务与服务上下文互斥。导入和启动用例接入时须重新验证。
- [x] 1.3 `7100e42` application/registration_service.rs：测试路径和 ID 独立冲突、信任确认、重定位、失效、软删除与归档。验证后原子保存快照、显式策略、Activity 和 revision，升级时重新评估信任。阶段验证：229 项单元测试和 69 项 schema 测试通过，Clippy `--all-targets -- -D warnings` 退出 0。真实 Windows 根目录联接规范化已验证；包内联接越界仅有模拟覆盖，5.1 需补实测。

## 2 任务（01 §6.2、02 §10、03 §28）

- [x] 2.1 `1dcb380`、`9eba5f6`、`a9fc122` platform/windows/job.rs、runtime/process_supervisor.rs、log_writer.rs：Windows 子孙进程夹具覆盖挂起创建、绑定失败清理、恢复、双流排空、协作取消与强制终止；日志限额、截断与清理不触碰产物。
- [x] 2.2 `42075bc`、`9a4133a`、`f5403b1` application/task_service.rs、request_repository.rs、platform/windows/credentials.rs：同一请求事务落实准入、替换、取消与并发；按 §28.2 用成熟库对 RFC 8785 规范化输入计算 HMAC-SHA256，随机密钥由当前用户 DPAPI 保护，不可用时拒绝重放。测试等价输入、密钥不可用、同键冲突、并发、24h 过期与重启。执行与 Attempt 分离，超时/失败才按策略重试。
- [x] 2.3 `9327165`、`a2fceac`、`8b214ee` runtime/scheduler.rs、application/request_watch.rs：假时钟测试 DST、60 秒容差、错过不补、编辑计划不重复；订阅按调用者与请求隔离，限频并保留终态快照。

## 3 服务和恢复（02 §11、13.3、15）

- [x] 3.1 `7c67502`、`dfea212`、`0a75f74`、`630b20b`、`7ec00de` application/service_service.rs、runtime/service_supervisor.rs：测试晚就绪、旧会话事件、停止竞态、退出码 0 异常、恢复耗尽和稳定重置；首次与最终通知合并规则。
- [x] 3.2 `78ba574` bootstrap/lifecycle.rs、platform/windows/notifications.rs：先单实例，再迁移和中断修复、重验包、未来调度、全新自启。测试取消排队/恢复、通知点击、限流不丢 Activity、退出期限及日志刷新。

## 4 完整桌面客户端（04 §2–15）

- [x] 4.0 `9f037bd` components/Toolbar.tsx：按 01 §7、04 §3.3 验收面包屑、全局搜索、通知中心未读入口、主题快捷切换；4.3 导入向导支持跨网络迁移逐项勾选跳过缺失目录。

- [x] 4.1 `6f10788`、`74b4624`、`0de9b4a`、`a64fd5e`、`a5abbec` application/read_models.rs、config_service.rs、interfaces/tauri/commands.rs、src/api/client.ts：DTO 手写（未用 schemars）、配置 v1–v3 预览与单事务应用、通知/网关/插件字段导出导入（凭据与令牌不导出）、历史与日志读取。阶段验证：532 项单元测试、70 项 schema 测试、349 项前端测试通过。剩余：sortOrder 排序列、allowedInputRoots 持久化、通知事件类型过滤、日志清理与投递/台账保留。
- [x] 4.2 `9f037bd` 由 designer 实现 styles/tokens.css、styles/cyberpunk-2077.css、styles/notion-linear.css、App.tsx、i18n/index.ts 和 components/LogViewer.tsx；按 04 令牌 v1.7 测根属性、系统主题、打包字体、键盘导航、虚拟滚动及退订。
- [x] 4.3 `18cc891`、`6ab1fdb`、`5753185`、`7793513`、`933f5ab`、`ac081a6`、`2e2d1bd`、`dda654a` designer 实现 pages/{Dashboard,Activity,Task,Service,Register,Settings,Removed,Gateway,Plugin}.tsx，覆盖 04 §15.1–15.5：路由恢复、并行与排队、重试倒计时、计划预览、历史、结果、安全打开、登记与导入向导，全部走真实 IPC。

## 5 基线交付

- [ ] 5.1 安装包已构建：MSI `src-tauri/target/release/bundle/msi/Personal Manager_0.1.0_x64_en-US.msi`、NSIS `src-tauri/target/release/bundle/nsis/Personal Manager_0.1.0_x64-setup.exe`。验收记录见 docs/acceptance-v1.3.md §9：干净安装/离线启动/覆盖安装/卸载保留外部文件与真实 GUI 冒烟为待人工项。

## 6 参数与通知（01 §6.2.2、6.6.1、12.2 #1–3）

- [x] 6.1 `7007baf`、`7de9a55` application/inputs.rs、context_builder.rs、InputForm.tsx：参数表单按声明渲染并校验，敏感值掩码且不入历史；scheduledInputs 禁止写入敏感键，必填未满足或存在必填敏感项时禁止启用计划，计划触发按预设运行；手动运行保存非敏感回填值。阶段验证：432 项单元测试、69 项 schema 测试、232 项前端测试通过，Clippy `--all-targets -- -D warnings` 与 `tsc`、`npm run build` 退出 0。预设编辑器已由 `933f5ab` 接入。剩余：配置导入导出中的 scheduledInputs、外部调用方的 allowedInputRoots（阶段 7）。
- [x] 6.2 `86e39fa`、`ac081a6`、`267558d` 六渠道、路由、投递记录、双层限流、免打扰、测试发送与设置页完成（离线 transport；未向真实用户发通知）。剩余：配置导入导出中的渠道骨架与免打扰、投递记录保留清理。阶段验证：457 项单元测试、69 项 schema 测试、273 项前端测试通过，Clippy `-D warnings` 与 `tsc`、`npm run build` 退出 0。

## 7 网关（02 §19.3、01 §12.2 #4–6、04 §15.6）

- [x] 7.1 `92e0b2e` 扩充首发 0001、application/ai_gateway.rs、platform/windows/credentials.rs：提供方、模型路由、脚本策略、调用方授权和审计表。测试短期 PM_AI_TOKEN 生命周期、429、熔断、敏感数据脱敏。`2e2d1bd` 完成 /gateway 页面与侧栏熔断徽标。剩余：回环 HTTP/MCP 入口（7.2 进行中）、增量 SSE 抽象、配置导出骨架与台账清理。
- [x] 7.2 `3fc385f` interfaces/http/mod.rs、interfaces/mcp/mod.rs、application/capabilities.rs、pages/Gateway.tsx：默认无监听，显式启用仅回环；测试权限拒绝、撤销、审计和 Tauri/HTTP/MCP 结果一致。designer 验收设置与状态。剩余：上游增量 SSE transport、结果/产物事件落库接线、allowedInputRoots、台账与投递清理。

## 8 插件和跨版本交付（03 §26–30、04 §15.7）

- [x] 8.1 `c942794` 扩充首发 0001、application/plugins.rs、plugin_kv.rs：离线登记、五类贡献槽、动作记录、版本化 KV、授权差异、热重载原子切换；测试冲突回滚与共享服务单方降级。剩余：动作运行的 PM_AI_TOKEN 注入、notify 事件汇总通知、生命周期关闭接线、read_models 插件 DTO 与配置导入导出插件字段。
- [x] 8.1a `19e2308` interfaces/tauri/media_protocol.rs、runtime/media_token.rs、lib.rs：按 02 §14.5、03 §27–28 注册 pm-plugin:// 与 pm-media://，测试 Windows localhost 映射、pm.media.resolve 签发和吊销绑定 registrationId 的 MediaToken、跨登记拒绝、Range 视频拖动和失效令牌。剩余：pm.media.resolve 的 Tauri/Bridge 命令路由、resolveArtifact、pm-bridge.js 真实内容注入。
- [x] 8.2 `d3846d2` protocol/blocks.rs、plugins/{Blocks,Frame,Host}.tsx、plugins/bridge.ts、pm-bridge.d.ts：宿主显示、11 种块、双主题、无权限主题降级、沙箱 CSP 与不透明来源、按帧绑定消息、撤权即停、禁止覆盖核心槽。pm-bridge.js 占位待注入真实内容。阶段验证：521 项单元测试、69 项 schema 测试、322 项前端测试通过，Clippy `-D warnings`、tsc、`npm run build` 退出 0。
- [x] 8.3 `b2726f4` src-tauri/tests/acceptance.rs、tests/e2e/、docs/acceptance-v1.3.md：按 01 §12 全 30 条、02 §22 全 8 条、04 §15 七组与两份外部协议样例逐条验收并记录。结果：45 条通过、21 条部分通过（待人工步骤已列明）、0 失败。最终验证：532 项单元 + 9 项验收 + 70 项 schema + 354 项前端测试通过，Clippy `-D warnings`、tsc、`npm run build` 退出 0。

最终由编排者在集成后执行 `cargo test --manifest-path src-tauri/Cargo.toml`、`cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`、`npm exec -- vitest run`、`npm run build`、`npm run tauri -- build`。均要求退出 0，另需实际 Windows 安装包冒烟与上述验收记录。
