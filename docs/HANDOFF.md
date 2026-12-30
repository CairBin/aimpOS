# AIMP (All In My Power) — 项目工程交接文档

> 本文档面向接手本项目的 AI 工程师（GPT / Codex / Gemini）或人类协作者，提供当前最新代码基线、模块定位、已完成能力清单、用户 6 机部署目标与开发构建铁律。

---

## 1. 当前基线快照（Latest Baseline）

- **项目名称**：AIMP (`All In My Power`) — 纯 Rust 分布式多模型 AI 操作系统
- **代码仓库**：`git@github.com:CairBin/aimpOS.git`（本地：`e:\myprogram\rust\all_in_my_power`）
- **当前阶段**为 Phase 22，工作区版本 `0.2.0`。已完成托管 Worker 升级、定时加密备份、Supervisor 资源看板的本机开发和验证。六机部署仍待实机验收。
- **本轮验证记录**
  - `pnpm --dir web run build` 通过，内嵌单文件 `dashboard.html` 为 523.55 kB，gzip 141.59 kB。
  - `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` 通过。Windows 增量缓存出现硬链接回退复制提示。
  - `cargo test --workspace --locked --offline --no-fail-fast -- --test-threads=2` 共 **152/152 通过**（Kernel 96、Node 21、Model 18、Proto 4、Supervisor 4、Workspace 4、Runtime 3、MCP 1、CLI 1）。
  - `cargo build --release -p aimp-cli --locked --offline --target-dir target/phase22 --config "build.build-dir='target'"` 产出 `target/phase22/release/aimp.exe`，未替换原有运行实例。
  - 在临时工作目录和回环网络上用两个带托管协议的测试构建，验证独立节点令牌、签名安装、目标版本从 0.1.0 切换到 0.2.0、新会话注册确认与旧版本保留。旧版 0.1.0 的正式程序不包含新启动器，需要先部署支持 `node managed` 的版本。
  - 实测 Web 创建密文、定时调度到期、轮换保留 1 份、保留手动副本、重启后策略延续、错误密钥和损坏密文拒绝恢复、CLI 加密归档恢复。未对真实 NAS、账户或在运行的服务实施变更。

### 1.1 Phase 22 交接要点

- **Worker 管理**。`managed.rs` 负责 Ed25519 发布签名、离线预装和子进程切换。控制面只发布目标版本，节点验证本地信任的发布目录。调度器在切换前停止新派发并等待当前任务结束。清空目标版本可暂停新升级。详见[托管安装](DEPLOYMENT.md#66-托管-worker-安装和升级)。
- **自动备份**。`engine/operations.rs` 保存控制策略、最近成功时间及轮换记录，`engine/vault.rs` 封装 AES-256-GCM。定时备份默认关闭，需要先生成并离线保管备份密钥。仅轮换本地受管理的同密钥副本。无密钥的历史密文可下载。详见[保留策略](DEPLOYMENT.md#67-加密备份与保留策略)。
- **用户资源**。`GET /api/v1/resources/users` 共用审计中心的资源计量，按当前登录账号过滤。管理员与观察者可查看所有用户，Supervisor 仅可查看自己。资源分配量与主机实时使用率分开呈现。
- **下一步**。先在受控测试网络验证签名包分发、单台维护窗口、断电回退和备份异机恢复，再扩至四台算力机。多平台发布密钥和真实镜像未生成或发布。

### 1.2 Phase 21 交接要点

- **部署向导**保持每个 Supervisor 的账号身份和每个计算节点的身份独立。Linux 容器池按序号生成独立服务和令牌变量，需逐一注册。树莓派模板可单独指定 NAS 地址，留空使用本地存储。
- **断线迁移**在上传前和结果提交时核对会话与派发次数，重试用独立的交付物路径。旧结果不能覆盖新任务的文件、缓存或容量统计。外部副作用仍需任务自己保证幂等。
- **NAS 对账**仅允许开启鉴权的管理员提交最新 `scan_id` 清理，预览有效期 15 分钟。普通文件和未识别路径只报告，备份、探针、在途写入受保护。完整列举失败时撤销旧预览并告警。监控接口只传送对账摘要。详见[部署文档](DEPLOYMENT.md#63-nas-自动对账与孤立文件清理)。
- **控制面备份**可从 Web 在线创建。CLI 创建和恢复要求停机。校验覆盖文件清单、哈希、SQLite、审计记录与链头。恢复先暂存，默认拒绝覆盖，`--force` 保留 `*.pre-restore.*` 保护副本。明文 `.zip` 未加密（Phase 22 已补齐 AES-256-GCM `.aimpbak` 加密备份与自动轮换），存储数据、部署配置和环境变量需单独备份。
- **多用户治理**沿用 Phase 20 的账号与组模板、管理审计待写事务、按节点能力分配预留槽位与用户独立配额。
- **实机验收建议**：先在隔离前缀使用 Windows 与 Linux Worker 复测角色与口令独立、受限节点预留、跨机断连恢复与 NAS 对账，再接入 macOS、WSL2 及 ARM64 控制面；演练清理与恢复时务必使用独立测试前缀。

---

## 2. 仓库模块地图

### 2.1 Rust Workspace（9 Crates）

| Crate | 核心文件与职责 |
| :--- | :--- |
| `aimp-proto` | `ir.rs` / `process.rs` / `access.rs` / `resources.rs` / `workspace.rs` / `supervision.rs`（含 5 维审计分类与 `WorkspaceBlob.object_key`） |
| `aimp-runtime` | `HostProcess`、`Docker`、`WSL2`（含 `wslc`）、`Mock` 运行时与 PTY 封装 |
| `aimp-workspace` | Git Worktree 创建/合并/清理、TTL 分布式租约锁 |
| `aimp-model` | 多厂商模型路由、8 套内置预设、余额探针、`KernelSection`（含 `ws_bind`）、`SupervisorLimits`（含 `priority` / `reserved_*` / `max_storage_bytes`） |
| `aimp-supervisor` | `PolicyGuard`、强模型自动审校、`AuditLedger` SHA-256 防篡改链 |
| `aimp-kernel` | `api.rs`（单/双端口分流 + 运维/备份/监控/资源路由）、`auth/directory.rs` & `auth/groups.rs`、`engine.rs` & `engine/reservations.rs`、`engine/quota.rs`、`engine/fleet.rs`、`engine/workspace_sync.rs`、`engine/governance.rs`（存储治理/审计中心/用户资源聚合）、`engine/deploy_wizard.rs`（5 种预设 + 托管模式）、`engine/reconcile.rs`（NAS 对账与预览清理）、`engine/backup.rs` & `engine/vault.rs`（一致性快照 + AES-256-GCM `.aimpbak` 加密封装）、`engine/operations.rs`（Worker 版本策略 + 定时备份轮换）、`engine/monitor.rs`（集群监控与告警汇总）、`store.rs`、`object_store.rs`、`artifacts.rs`、`failover_tests.rs` & `ops_tests.rs` |
| `aimp-node` | 反向 WS 节点守护进程、`CliAgent` / `CodingAgent` 执行、配额耗尽原地交棒、清理前通用多文件采集 |
| `aimp-mcp` | 17 个 MCP 工具 + SEP-1865 3-Tab 交互监控侧边栏 `assets/monitor_app.html` |
| `aimp-cli` | 统一 CLI 入口（`kernel serve --bind --ws-bind`、`node keygen|publish|managed|join`（`managed.rs`）、`backup keygen|create --encrypt|verify|restore`、`mcp serve`、`doctor`、`bench`） |

### 2.2 前端 11 页管理台（`web/`）

- 技术栈：**React 18 + TypeScript + Vite 6 + Tailwind CSS v4 + Lucide React + HashRouter**，`vite-plugin-singlefile` 输出到 `crates/aimp-kernel/assets/dashboard.html`。
- 11 个页面（`web/src/pages/`）：
  1. `OverviewPage`（`#/overview`）：团队指挥 + `TaskPickerPopover`
  2. `TasksPage`（`#/tasks`）：任务中心 + `ProcessDrawer`
  3. `ArtifactsPage`（`#/artifacts`）：通用多文件浏览器 + `.zip` + `v1 vs v2` Diff
  4. `ResourcesPage`（`#/resources`）：**用户资源看板**（Supervisor 视图为「我的资源」；实时槽位/预留、Docker 分配量、存储与 UTC 月度 Token/费用/任务结果）
  5. `MonitorPage`（`#/monitor`）：**集群监控**（全局健康度、机器状态矩阵、用户资源水位与分级异常告警中心，含对账/自动备份失败告警）
  6. `AccountsPage`（`#/accounts`）：**用户与用户组**（Supervisor 列表多选批量操作 + 用户组与权限模板双 Tab；`AccountGrantForm.tsx` 支持优先级、槽位/Docker 预留、NAS 空间上限）
  7. `ModelsPage`（`#/models`）：4 档位热管理 + 8 预设 + Fallback 链 + 测试对话 + `persist_to_toml`
  8. `ClusterPage`（`#/cluster`）：**集群部署向导**（`DeployWizard.tsx`，支持托管模式）+ 节点运维（`NodeOperations.tsx`，内置 `OperationsPanel` Worker 版本管理）+ 配额表 + 隔离压测
  9. `AutomationPage`（`#/automation`）：7×24 Cron 与 Webhook 通知
  10. `StoragePage`（`#/storage`）：**存储与备份**（Local/OSS/Hybrid 热切换 + 用户独立 NAS 存储清理 + **NAS 自动对账与预览清理** + **定时加密备份轮换** `OperationsPanel` + 手动备份/校验 + 在线 Doctor）
  11. `AuditPage`（`#/audit`）：**系统管理审计中心**（3-Tab：含对账与备份事件在内的 5 维分类筛选与 CSV/JSON 导出 + 用户资源消耗账单 + 实时日志流）
- `AimpContext.tsx` 自动根据 `/api/v1/auth/status` 返回的 `ws_port` / `ws_separated` 将实时日志流连向独立 WS 端口。

### 2.3 插件与多架构 Docker 交付

- `plugins/aimp/`（v0.2.0）：同步目录 `C:\Users\Cair\.gemini\config\plugins\aimp\`。
- `Dockerfile`（`rust:1-bookworm`，支持 `CARGO_BUILD_JOBS`，暴露 `7070 7071`）& `docker-compose.yml`（纯控制面 `kernel` 支持 `AIMP_WS_BIND` 与可写 `aimp.toml` 挂载 + 可扩缩 `worker`）。
- `.github/workflows/docker-publish.yml`：并行构建 `linux/amd64` + `linux/arm64` → 推送 `ghcr.io/cairbin/aimpos:latest` 并生成离线 `.tar.gz`（打 `v*` tag 自动发 Release）。
- `scripts/build-docker-images.sh`：Linux / macOS 本地一键产出 `amd64` + `arm64` 离线包至 `target/docker-images/`。

---

## 3. 用户的 6 机局域网部署目标

| 机器 | 角色 | 运行方式 |
| :--- | :--- | :--- |
| **树莓派（ARM64）或群晖 NAS** | **纯控制面 Kernel（7×24）** | Docker 运行 `ghcr.io/cairbin/aimpos:latest`（Web `:7070` + 可选独立 WS `:7071`，无 `--with-local-node`，~20–40 MB 内存） |
| **局域网 NAS** | **对象存储（Silo OSS）** | Bucket `testaimp`，prefix `aimp/deliverables`，按 `users/<id>/` 隔离各用户空间 |
| **当前 Windows 主力机** | **Gemini Antigravity + Codex 节点** | Antigravity MCP + `aimp node join --runtime host` |
| **macOS 主力机** | **Codex + DeepSeek Harness 节点** | `aimp node join --runtime host --label os=macos --label cli=codex` |
| **Linux 服务器** | **Docker Worker 算力池** | `docker compose -f docker-compose.worker.yml up -d` |
| **另一台 Windows 机器** | **DeepSeek Harness + WSL2 + Codex** | `aimp node join --runtime host,wsl --label env=wsl --label cli=codex` |

---

## 4. 开发与踩坑铁律

1. **Rust 版本下限 >= 1.87**：代码使用 `is_multiple_of`，`Dockerfile` 使用 `rust:1-bookworm`，切勿降级到 Rust 1.85。
2. **改前端后的构建顺序**：先 `pnpm --dir web run build` 刷新 `crates/aimp-kernel/assets/dashboard.html`，再 `cargo build --release -p aimp-cli`。
3. **Docker `aimp.toml` 挂载**：宿主机须先创建 `./aimp.toml` 再 `docker compose up`；`kernel` 采用可写 bind mount（`create_host_path: false`），配合 `std::fs::write` 原地回写。
4. **安全红线**：`aimp.toml`、`.env`、`*.db`、`*.jsonl` 均在 `.gitignore` 中，**绝不提交或输出真实 API Key、OSS 密钥或密码**。
5. **Windows 二进制锁**：重编 `target/release/aimp.exe` 或同步插件前，先停掉占用该文件的本机 `aimp.exe` 进程。
6. **未验证实机项**：当前 152 项测试全部通过（已覆盖本机双端口路由、跨机迁移围栏、NAS 对账、托管签名升级、AES-256-GCM 加密备份轮换、用户资源看板与监控告警）；真实 6 机跨机联调、多平台签名发布、异机加密恢复演练、macOS 内存采样、NVIDIA GPU 采样、群晖/树莓派实机 Docker 拉取与触屏端适配仍待实机验收。

---

## 5. 文档索引

- 仓库总览：`README.md`
- 系统架构与机制：`docs/ARCHITECTURE.md`
- 多机部署、双端口分离、群晖/树莓派 Docker 与多用户治理：`docs/DEPLOYMENT.md`
- 多 Agent 协同实战：`docs/AGENT_HARNESS.md`
- 配置模板：`aimp.example.toml`
