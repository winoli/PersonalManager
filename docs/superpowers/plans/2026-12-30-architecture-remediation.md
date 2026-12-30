# v1.3 架构整备计划（依据 docs/architecture-review-v1.3.md）

目标：按评审路线图完成「修闭环 → 通推流 → 拆巨石 → 自动化契约」四阶段整备，
每阶段结束保持全量测试绿灯并推送。工作分支：`arch/v1.3-phase1`。

## 阶段一：v1.3 实机收官与阻断级闭环修复（P0）

- [x] 1.1 CSP 与最小权限 `f3057cd`：正式 CSP 增补 `frame-src http://pm-plugin.localhost http://127.0.0.1:* http://localhost:*`、`media-src 'self' http://pm-media.localhost blob:`、img-src 放行 pm-plugin/pm-media/blob；移除生产包 `ws://localhost:5173`（开发期分离至 `tauri.dev.conf.json` + `npm run tauri:dev`，README 已更新 `5355ce8`）；capabilities 删除 `opener:allow-open-path`，`opener:allow-open-url` 收紧为 http/https scope
- [x] 1.2 插件主题真实持久化 `995fb1b`：后端校验 plugin 主题（存在性、插件存活、槽位启用、preferredLight/Dark 的 appearance 匹配）；前端 shellPort 透传合法 plugin ID；真实 createShellPort 契约测试；更正验收记录 A-12.3-06 假阳性
- [x] 1.3 停机排空与令牌吊销 `08c5189`：PluginActionManager/MediaProtocol 归 Lifecycle 统一持有；停机等待/强制阶段纳入插件动作活跃数后再清理 run 目录；撤权/改根/重载/归档/停机全路径吊销媒体令牌
- [x] 1.4 归档详情查询 `dd1607d`：`get_archived_registration_detail` 读模型 + IPC + client 绑定（快照字段 + 游标分页活动，not_found 语义）
- [x] 1.4 前端 RemovedArchivePage 接入单次查询 `960ed6d`（快照卡 + 游标分页 + not_found 诚实态，10 页循环扫描与「后端尚未提供」提示清零）
- [x] 阶段一集成验证：Rust 544 单元 + 9 验收 + 70 Schema、前端 371 项、Clippy/tsc/build 全绿（`request_watch` 偶发抖动单独复跑通过，根治排入 2.4）；分支已推送

## 阶段二：响应式失效推流与插件桥能力补齐（约 1 周）——✅ 完成

阶段二收官验证：Rust 559 单元 + 9 验收 + 70 Schema、前端 406 项、Clippy/tsc/构建全绿。

- [x] 2.1 `pm-invalidation` 推送总线 `b3e0b47`（后端，80ms 节流合并、锁外发射、回滚不发射）+ `1282288`（前端，`useBackendInvalidation` revision 单调去重并入现有 pageRevision 刷新链）
- [x] 2.2 去轮询与实时流 `edb4ca0`（后端：插件动作四终态事件、按需订阅式 `pm-log-append` 批合并增量流）+ `5973a4b`/`26790a6`（前端：actionRunner 事件唤醒+权威回读、ManagedLog 增量流衔接游标去重退订）
- [x] 2.3 补齐 window.pm 桥：第一批 `c1dbc6c`（storage.* 配额 CRUD、notify.send 走路由双层限流、host.openExternalUrl/revealPath 受限根目录）；第二批 `3775ea4`/`5688444`（ai.models/chat/chatStream/abortStream 按 ScriptAiPolicy 配额与审计、capabilities.* 15 方法走能力门面 ACL、流式帧与 watch 订阅按 pm-bridge.js 契约）——33 个方法全部接通，notWired 清零
- [x] 2.4 根治 `request_watch::callback_can_reenter_pump_and_unsubscribe_without_deadlock` 全量并行负载下的偶发失败 `a47e13c`：三处时序测试（request_watch 重入/慢回调/panic、notification_router 窗口限流、management_service 调度 CRUD）改为 Condvar 事件驱动等待，保留原回归强度；连续 8 次全量 lib 测试全绿；其余同类脆弱模式已记录待后续批次

## 阶段三：模块化拆解与 IPC 类型契约自动化（1–2 周）

- [x] 3.1 `config_service.rs`（8,111 行）拆解 `79b68ea`：根 846 行（ConfigSectionCodec Trait + 注册表 + 编排器）+ schema_v1_v3/registrations/notifications/gateway/plugins/theme/preview/apply_plan 等子模块（最大 996 行）+ tests/ 七文件；跨模块常量复制消除（改从源模块导入，常量本为 pub）
- [x] 3.2a `task_service.rs`（7,040 行）拆分 `97bb5a1`：根 207 生产行 + admission/execution/queue/retry/repo/state/types/cleanup 八子模块（最大 960 行）+ tests/ 五子域文件，41 测试不减，"TASKERR:" 协议集中至 admission（强类型化属阶段四）
- [x] 3.2b `capabilities.rs`（3,254 行）拆分 `7d61901`：根 187 行 + acl/audit/tasks/services/watch 子模块（最大 808 行）+ test_support 与 tests/ 五文件；HTTP/MCP 入口本就在 interfaces/，未造空模块
- [x] 3.2c `read_models.rs`（4,336 行，生产 3,130）拆分 `a439ad4`：根 75 行 + activity/appearance/dashboard/detail/error/navigation/notifications/search/shared 九子模块（最大 819 行）+ tests/ 七文件，12 测试不减
- [x] 3.2d `plugins.rs`（7,136 行，生产 5,454）拆分 `129142a`：根 446 行 + slots/themes/bindings/reload/actions/executor/management/manifest/rows 九子模块（最大 1,148 行）+ tests/ 七文件；主题 include_str 路径随目录深度同步修正
- [x] 3.2e `process_supervisor.rs`（2,968 行，生产 1,393）拆分 `ce7d935`：根 32 行 + spawn/job 绑定/streams/cancel/process/spec/types 六子模块（最大 399 行）+ test_support 与 tests/ 六文件；CREATE_SUSPENDED→Job→Resume 异常安全块整体未拆动
- [x] 3.2f `service_service.rs`（4,101 行，生产 1,420）拆分 + 抖动根治 `2f020a0`：根 27 行 + error/types/session/events/commands 五子模块（最大 504 行）+ tests/ 七文件；根因为 actor 响应预算 80/150ms 被并行负载挤爆，4 个测试预算放宽 + Condvar 事件门替换轮询，8 路压力 6/8 失败→0；残余风险（task_service/request_watch 既有抖动）记录待阶段四 CI 前再压测
- [x] 3.2g `lifecycle.rs`（3,355 行，生产 1,566）拆分 `80d57d6`：根 389 行 + startup/shutdown/recovery/threads/activation/notifications/types 七子模块（最大 305 行）+ tests/ 七文件，13 测试不减；停机流水线顺序语义原样、单实例闸门原子块未拆动
- [x] 3.2h `commands.rs`（9,112 行）拆分 `650f732`：根 40 行 + state/error/shell/tasks/services/plugins(+ai/capabilities/kv)/gateway/notifications/config/history 十二子域（最大 695 行）+ tests/ 十二文件，33 测试不减；lib.rs generate_handler! 路径不变
- [x] 3.2i `ai_gateway.rs`（5,535 行）拆分 `b9ccc7d`：根 612 行 + providers/routes/quota/tokens/proxy/callers/audit/policy 八子模块（最大 753 行）+ tests/ 八文件，16 测试不减；HttpTransport 接缝未动（真流式属阶段四）
- [x] 3.3 lib.rs 公开面收敛 + dead_code 清零 `69aa5be`+`965187f`：八个顶层模块 pub→pub(crate)、新增 #[doc(hidden)] testing_facade 窄门面（acceptance 路径改指门面）、36 处 blanket allow(dead_code) 全清零（rg 0 命中）；新暴露死代码按删除/测试门控/条目级 allow+理由三档处置，clippy -D warnings 恢复全绿
- [ ] 3.3 `lib.rs` 收敛为 `pub(crate) mod` + 窄门面（testing_facade）；分批移除 36 处 `#![allow(dead_code)]`
- [ ] 3.4 specta/tauri-specta 自动生成 `src/api/generated.ts`，替代 2,704 行手写 client.ts DTO
- [x] 3.5 前端 `components/pages/` 42 个扁平文件按特性归位 `53ba527`：features/{dashboard,tasks,services,gateway,history,register} + shared/ui（19 个跨特性复用）；git mv 保历史、`@/` 别名引用、406 项测试不减

## 阶段四：存储并发化、真异步网络栈与工程护栏（1–2 周）

- [ ] 4.1 SQLite 读写分离：1 Writer + N Read-Only WAL 连接池；`with_write_txn<T,E>` 泛型错误废除 `TASKERR:` 字符串协议；消除 read_models N+1 与 read_json 中间 Map
- [ ] 4.2 axum + reqwest 真流式网关：替换手写阻塞监听器与 unsafe WinHTTP FFI；端到端增量 SSE、断连即取消上游；RequestWatch 挂载 `/executions/{id}/watch`
- [ ] 4.3 冻结 `0001_initial_schema.sql`（SHA-256 锁定）；`0002` 前向迁移补 sortOrder/allowedInputRoots；Retention GC（audit/deliveries/activities/历史 executions）；`.github/workflows/ci.yml` + Biome

## 验收指标（评审 §7）

- 单一源文件生产代码 ≤1,200 行；`#![allow(dead_code)]` 36→0；lib.rs 不暴露 infrastructure/platform
- 前端零手写后端镜像 DTO；notWired 清零；插件主题/桥方法真实链路集成测试覆盖
- 后台写入后 UI ≤150ms 自动同步；插件动作零轮询；SSE TTFT 对齐上游首 chunk
- 读写连接分离；真实 WebView2 下沙箱 iframe、媒体 Range 拖动、撤权即时中断实测通过
