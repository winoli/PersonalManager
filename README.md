# Personal Manager

> 家庭 PC 软件助手 —— Windows 桌面上的**脚本运行容器、管理界面与通知中心**。

基于 Tauri 2 构建：Rust 负责进程监督、任务调度、服务恢复、协议解析与本地网关，React + TypeScript 负责管理界面。所有数据保存在本机，**默认不监听任何网络端口**。

[设计文档](doc/) · [插件仓库](https://github.com/winoli/PersonalManager-Plugins) · [实施计划](docs/superpowers/plans/2026-12-23-personal-manager-v1.3.md)

---

## 功能

- **脚本登记**：扫描目录中的 `manifest.json` 完成校验、信任确认、路径规范化与软删除归档；支持任务（task）、常驻服务（service）与插件（plugin）三类扩展包。
- **任务运行**：请求受理与幂等去重（RFC 8785 + HMAC-SHA256，密钥由 DPAPI 保护）、单槽排队替换、并行上限、超时与失败重试、进程树级取消（Windows Job Object）。
- **定时计划**：每日 / 每周 / 固定间隔 / 自研 cron5 五字段方言，DST 跳变与歧义处理、60 秒 misfire 容差、时钟回拨与历史清理后不重复触发。
- **常驻服务**：就绪握手（`service.ready`）、晚到就绪、崩溃自动恢复（预算、退避阶梯、稳定窗口重置）、手动重启新恢复链。
- **参数化输入**：manifest 声明 1..32 个输入字段，敏感项掩码传输、只随本次运行写入 `context.json`，绝不落库或导出；计划可保存非敏感预设。
- **通知中心**：Windows 原生 Toast + Webhook / OneBot(QQ) / Bark / 飞书 / 钉钉多渠道路由，双层限流、免打扰、投递记录与诊断。
- **本地 AI 网关**（默认关闭）：AI 提供方与模型别名路由、按脚本策略与外部调用方授权、临时 `PM_AI_TOKEN` 随进程退出失效、429 / 并发 / RPM / 每日额度与熔断、不落盘对话正文的审计台账。
- **受控外部接入**（默认关闭）：显式启用的 `127.0.0.1` 回环 HTTP API 与 MCP 端点，与桌面端共享同一应用服务与权限矩阵。
- **插件系统**：零权限主题包、声明式 `ui.blocks` 面板、沙箱 iframe + 离线桥（`pm-bridge.js`）、五类贡献槽（侧栏页 / 概览小组件 / 详情标签 / 详情动作 / 主题）、版本化 KV 存储与热重载。
- **配置导入导出**：v1–v3 脱敏格式，预览差异、冲突逐项决策（跳过 / 新增 / 仅更新策略 / 重定位），单事务应用。

## 环境要求

| 依赖 | 版本 |
|---|---|
| Windows | 10 (1809+) / 11，WebView2 Runtime（Win11 自带） |
| Rust | stable，`x86_64-pc-windows-msvc` 工具链 |
| MSVC C++ Build Tools | 提供 `link.exe` |
| Node.js / npm | ≥ 18 |

## 快速开始

```bash
git clone https://github.com/winoli/PersonalManager.git
cd PersonalManager
npm install

# 开发模式（热重载前端 + 调试构建后端；带开发期 CSP 配置）
npm run tauri:dev
```

## 构建安装包

```bash
npm run tauri build
```

产物位于：

- `src-tauri/target/release/bundle/msi/Personal Manager_<version>_x64_en-US.msi`
- `src-tauri/target/release/bundle/nsis/Personal Manager_<version>_x64-setup.exe`

## 测试与代码质量

```bash
# Rust：单元测试 + 集成测试（含真实 Windows 进程 / Job Object 用例）
cargo test --manifest-path src-tauri/Cargo.toml

# Rust：严格 lint
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings

# 前端：单元测试（Vitest）
npm test

# 前端：类型检查
npx tsc --noEmit
```

所有提交要求以上四项全部通过；协议契约另由 `schemas/` 下的 JSON Schema（Draft 2020-12）测试钉住。

## 项目结构

```
PersonalManager/
├── doc/                    # 设计文档（中文，权威规格来源）
│   ├── 01-软件需求规格说明书.md
│   ├── 02-技术架构与开发设计.md
│   ├── 03-脚本接入与输出协议.md      # PMSP 协议权威定义
│   └── 04-UI设计规范.md
├── docs/superpowers/plans/ # 实施计划（任务分解与验收记录）
├── schemas/                # PMSP 与配置导出的 JSON Schema
├── src/                    # React + TypeScript 前端
│   ├── api/                #   类型化 IPC 客户端
│   ├── components/         #   壳、页面、声明式块渲染、日志查看器
│   ├── features/plugins/   #   插件混合 UI 宿主（iframe 桥、详情槽）
│   ├── i18n/  styles/      #   中文文案、双主题令牌（Notion/Linear、Cyberpunk 2077）
│   └── test/               #   Vitest 套件
└── src-tauri/              # Rust 后端
    ├── migrations/         #   SQLite 首发建表（嵌入式、随二进制分发）
    └── src/
        ├── domain/         #   纯领域：状态机、cron5、恢复预算（零 IO）
        ├── protocol/       #   PMSP：分帧、事件解析、manifest、路径安全、上下文
        ├── application/    #   用例：登记、任务、服务、调度、通知、网关、插件、读模型
        ├── runtime/        #   进程监督、调度器、日志、媒体令牌
        ├── infrastructure/ #   SQLite（迁移执行器、只读入口、写事务+revision）
        ├── interfaces/     #   Tauri IPC / 回环 HTTP / MCP
        ├── platform/windows/ # Job Object、DPAPI、单实例、系统通知
        └── bootstrap/      #   启动恢复、单实例、关闭流水线
```

架构自外向内分层：界面与协议入口 → 应用用例 → 纯领域；`domain/` 禁止任何 IO 依赖，所有写事务统一走 `with_write_txn` 并原子递增读模型 revision。

## 与 PersonalManager-Plugins 仓库协同

插件协议文档与示例插件在独立仓库 **[PersonalManager-Plugins](https://github.com/winoli/PersonalManager-Plugins)** 维护，两个仓库** intentionally 解耦、不使用 git submodule**：

- 主仓库是宿主：协议的权威定义在 `doc/03`，校验 Schema 在 `schemas/`；构建与测试不依赖插件仓库。
- 插件仓库面向第三方开发者：协议交付副本（`docs/`）与可直接复制的插件模板（`examples/declarative-hello`、`examples/theme-aurora`）。
- 两仓库通过 **PMSP 协议版本**对齐（`manifestVersion` / `protocolVersion` + 能力协商），而非 commit 指针——宿主升级不要求插件重新登记，主版本不兼容时才会拒绝加载。

开发一个插件：复制 `examples/` 模板 → 修改 `manifest.json` 的 id/贡献声明 → 在本客户端「登记扩展包」中选择该目录并确认信任。协议细节见插件仓库的《PMSP-外部插件开发协议.md》。

## PMSP 协议速览

- 脚本包以 `manifest.json` 声明身份、入口与能力；任务/服务通过 stdout 行首 `@@PM_EVENT ` 输出结构化事件（`status` / `progress` / `result` / `link` / `artifact` / `notify` / `service.ready` / `ui.blocks`）。
- 客户端为每次运行写入 `runs/<run-id>/context.json`（含参数化输入），运行结束后无条件覆写并删除。
- 协作取消：客户端创建 `cancel.requested` 标记文件，宽限期后仅终止该运行所属的 Job Object 进程树。
- 插件可选声明式 `ui.blocks`（11 种安全块，非法块原位占位）或沙箱 iframe + `window.pm` 桥。

## 数据与安全

- 应用数据全部位于**当前用户本地应用数据目录**（`data/app.db`、`logs/`、`runs/`、`exports/`），卸载不触碰外部脚本目录与产物。
- 敏感输入与凭据仅以 DPAPI（当前用户）保护或纯内存形式存在，不进入日志、数据库、导出文件或崩溃报告。
- 网关（HTTP/MCP/AI 转发）默认全部关闭；显式开启后仅绑定 `127.0.0.1`。

## 当前状态

正在 `feat/personal-manager-v1` 分支上按 [实施计划](docs/superpowers/plans/2026-12-23-personal-manager-v1.3.md) 推进 v1.3：核心功能（阶段 0–8 主体）已实现并通过全量测试（Rust 521+ / 前端 338+），剩余收尾项与验收记录见计划文档。**尚未发布正式版本，数据格式可能调整。**

## License

待定（尚未选择开源许可证）。
