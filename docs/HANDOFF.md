# AIMP (All In My Power) — 项目交接文档（给 GPT / Codex 接手）

> 本文档面向接手本项目的 AI 工程师（GPT / Codex）或协作者，提供当前代码基线、架构定位、已实现功能、用户 6 机部署拓扑、构建与踩坑规范，以及下一步待办，读完即可直接上手推进。

---

## 1. 项目快照（Baseline Snapshot）

- **项目名称**：AIMP (`All In My Power`) — 纯 Rust 编写的分布式多模型 AI 任务操作系统（Control Plane Kernel + 跨机 Compute Nodes + Web 管理控制台 + MCP 插件）。
- **代码仓库**：`git@github.com:CairBin/aimpOS.git`（本地路径：`e:\myprogram\rust\all_in_my_power`）
- **当前 Git 基线为 `3accd20`**。本地工作区在此基础上继续开发多用户权限、调度恢复、工作区同步、Web 用户管理和节点运维。接手前请先核对 `git status`，保留已有改动。
  - `3accd20 feat: 添加账户配额和公平调度`
  - `2472c3b feat: 支持Github Action 构建`
  - `8f99f70 feat: 重构UI并支持产物下载热配置模型等功能`
  - `074dcae first commit`
- **当前工作区验证**。Web 单文件构建、Clippy 严格检查和 123 个 Rust 测试通过。Windows 发布版已在临时内核、双 Worker、本机模拟 Webhook 环境验证账号与节点隔离、维护与恢复派发、重启、令牌轮换和离线通知。真实六机、macOS 采样、GPU、NAS、Docker 和触屏实机验收仍待进行。
- **历史验证记录（2472c3b）**
  - `pnpm --dir web run build`：0 TypeScript 错误，单文件输出 `crates/aimp-kernel/assets/dashboard.html`
  - `cargo clippy --workspace --all-targets --offline -- -D warnings`：0 warnings
  - `cargo test --workspace --offline`：**69/69 passed**
  - 浏览器 8 页完整 QA（含登录门禁与抽屉）：0 console error

---

## 2. 仓库结构与模块职责

### 2.1 Rust Workspace（9 个 Crates）

| Crate | 路径 | 核心职责 |
|---|---|---|
| `aimp-proto` | `crates/aimp-proto` | 跨节点/内核协议定义、状态机（含 `PausedQuota`）、通用产物清单与 RFC 4648 Base64 工具 |
| `aimp-runtime` | `crates/aimp-runtime` | 执行运行时抽象：`host_process`、`docker`、`wsl`、`mock`、PTY 与命令隔离 |
| `aimp-workspace` | `crates/aimp-workspace` | Git Worktree 创建/切换/清理、就地交棒（In-place Handoff）与磁盘回收 |
| `aimp-model` | `crates/aimp-model` | 多厂商模型路由（Gemini / OpenAI-compat / Anthropic / Mock）、8 套内置预设、Fallback 链、余额探针、`save_config_to_toml` |
| `aimp-supervisor` | `crates/aimp-supervisor` | 监工/规划/审校逻辑、任务 DAG 编排与自主模式（`FullAuto` 等） |
| `aimp-kernel` | `crates/aimp-kernel` | 核心控制面：调度引擎 `engine.rs`、Axum HTTP/WS API `api.rs`、SQLite WAL 状态库、SHA-256 审计链、纯 Rust PKZIP 2.0 打包器 `artifacts.rs`、OSS/Hybrid 存储层、内嵌 Web 面板 `assets/dashboard.html` |
| `aimp-node` | `crates/aimp-node` | 算力节点守护进程：WS 长连内核、标签上报、执行 `CliAgent`（Codex/Claude/Gemini CLI）与 `AgenticCodingWorker`（DeepSeek/Ollama）、配额耗尽检测与交棒、清理前通用产物采集 |
| `aimp-mcp` | `crates/aimp-mcp` | MCP Server（16 个工具）+ SEP-1865 交互式侧边监控面板 `assets/monitor_app.html` |
| `aimp-cli` | `crates/aimp-cli` | 统一可执行入口 `aimp`（`kernel serve` / `node join` / `mcp serve` / `doctor` / `init` 等） |

### 2.2 前端 Web 管理台（`web/`）

- 技术栈：**React 18 + TypeScript + Vite 6 + Tailwind CSS v4 + Lucide React + HashRouter**。
- 通过 `vite-plugin-singlefile` 编译为单个离线 HTML：`crates/aimp-kernel/assets/dashboard.html`，由 `aimp-kernel` 编译期内嵌（无需 Node 运行时即可部署）。
- `web/src/pages/` 包含 9 个按角色展示的页面。小屏使用抽屉导航。
  1. `OverviewPage`（`#/overview`）：集群总览 + 可搜索任务切换弹窗 `TaskPickerPopover`
  2. `TasksPage`（`#/tasks`）：任务图列表、下发、审批、休眠唤醒与详情抽屉 `ProcessDrawer`
  3. `ArtifactsPage`（`#/artifacts`）：通用多文件树预览、单文件/整包 `.zip` 下载、`v1 vs v2` 并排 Diff
  4. `ModelsPage`（`#/models`）：4 档位（`supervisor`/`weak`/`medium`/`strong`）模型热更新、8 预设、Fallback 链、Write-only Key、在线测试对话与 `persist_to_toml` 落盘
  5. `ClusterPage`（`#/cluster`）：节点连接视图、运行时能力、标签、负载趋势和维护操作。管理逻辑见 `NodeOperations.tsx` 和[节点运维说明](DEPLOYMENT.md#节点运维与维护模式)
  6. `AutomationPage`（`#/automation`）：定时任务与 Webhook 通知配置
  7. `StoragePage`（`#/storage`）：本地 / OSS / Hybrid 存储与资产库状态
  8. `AuditPage`（`#/audit`）：防篡改 SHA-256 审计链日志
  9. `AccountsPage`（`#/accounts`）仅对受保护的管理员开放，可创建用户、轮换令牌、分配节点、调整权限与配额。
- `LoginGate.tsx` 支持管理员、只读观察者和独立 Supervisor 口令。服务端随机生成 `aimp_session`，Cookie 设置 HttpOnly 和 SameSite=Strict。计算节点凭据仅用于节点接入。
- Kernel 的 `auth/directory.rs` 负责合并配置和 SQLite 账号记录。CLI 在启动监听和调度前校验目录。用户 ID 关联任务、里程碑、用量和工作区。详见[管理步骤与恢复规则](DEPLOYMENT.md#用控制台管理-supervisor)。

### 2.3 Antigravity 插件与交付脚本

- `plugins/aimp/`（v0.2.0）：包含 `plugin.json`、`mcp_config.json`、`skills/aimp/SKILL.md`，本地同步至 `C:\Users\Cair\.gemini\config\plugins\aimp\`。
- `Dockerfile` & `docker-compose.yml`：支持纯控制面容器（无 `--with-local-node`，内存限制 `512m`，含 `/health` 健康检查）与可横向扩缩的 `worker` 容器池。
- `.github/workflows/docker-publish.yml`：GitHub Actions 并行构建 `linux/amd64` + `linux/arm64`，推送多架构 `ghcr.io/cairbin/aimpos:latest`，同时产出离线 `.tar.gz` 包（打 `v*` tag 自动发 Release）。
- `scripts/build-docker-images.sh`：Linux / macOS 本地一键产出 `amd64` + `arm64` 离线 `.tar.gz` 到 `target/docker-images/`。

---

## 3. 已完成的核心能力清单（Phases 1–17）

1. **分布式内核与多运行时执行**：支持 `host_process` / `docker` / `wsl` / `mock`，按节点标签（`role`、`env`、`cli`、`os` 等）亲和调度。
2. **多模型协同 & 指挥/干活分层**：
   - 上层指挥官可由 Antigravity（Gemini）通过 MCP 驱动，或由内核 `supervisor` 无人值守闭环。
   - 底层 Worker 支持外部 CLI（Codex / Claude Code / Gemini CLI）与内置 `AgenticCodingWorker`（DeepSeek / OpenAI-compat / Ollama 工具循环）。
3. **配额耗尽自救机制（Phase 15）**：
   - 自动识别 CLI 输出中的配额/限流错误（已做 ANSI 清洗）→ 在**同一 Git Worktree 内就地交棒**给 DeepSeek/Ollama 续跑；
   - 若全线配额耗尽 → 自动进入 `PausedQuota` 休眠态（立即释放 Lease 与容器、发 Webhook 告警），检测到余额恢复或冷却到期后自动原地复活，也支持在 Web 或 MCP（`aimp_resume_paused_quota`）手动唤醒。
4. **通用多文件与二进制产物交付（Phase 16）**：
   - 不限于 HTML/Markdown：节点在清理 worktree/容器前自动采集产出文件并回传内核；
   - 内核使用纯 Rust PKZIP 2.0 Store（IEEE CRC-32 + UTF-8 Flag `0x0800`）打包 `_bundle.zip` 并归档至对象存储；
   - API：`/api/v1/processes/:id/files`、`/files/raw?path=&download=1`、`/bundle.zip`、`/api/v1/graphs/:id/bundle.zip`。
5. **NAS / OSS 对象存储解耦**：
   - SQLite 仅存轻量元数据与 `<=240` 字预览；全量交付物支持 `local`（含 NAS SMB 挂载）、`oss`（阿里云 OSS / NAS Silo / MinIO / S3 / R2）、`hybrid`（双写镜像 + 读写容灾）。
6. **Web 模型热管理 & 管理密码门禁（Phase 15 + 17）**：
   - `/api/v1/auth/status|login|logout`、`/api/v1/config/model-presets`、`/api/v1/config/models`（热广播至所有在线节点 + 可选原地写回 `aimp.toml`）、`/api/v1/config/models/test-chat`。
7. **MCP 自动鉴权**：
   - `aimp mcp serve` 按 `--auth-token` → `AIMP_ADMIN_PASSWORD` → `AIMP_AUTH_TOKEN` → 本地 `aimp.toml` 自动解析密码，无需明文硬编码到 `mcp_config.json`。

---

## 4. 用户的实际 6 机局域网部署目标

用户正准备将 AIMP 部署到以下 6 机局域网环境：

| 机器 | 角色 | 运行方式 |
|---|---|---|
| **树莓派（ARM64）或群晖 NAS** | **纯控制面 Kernel（7×24）** | Docker 运行 `ghcr.io/cairbin/aimpos:latest`（无 `--with-local-node`，端口 `7070`，约 20–40MB 内存） |
| **局域网 NAS** | **对象存储（Silo OSS）** | Bucket `testaimp`，prefix `aimp/deliverables`，供 Kernel 与产物归档使用 |
| **当前 Windows 主力机** | **Gemini Antigravity 指挥 + Codex 节点** | Antigravity 加载 `plugins/aimp` MCP，同时 `aimp node join` 接入 `host` + Codex |
| **macOS 主力机** | **Codex + DeepSeek Harness 节点** | `aimp node join --runtime host --label os=macos --label cli=codex` |
| **Linux 服务器** | **Docker Worker 算力池** | `docker compose up -d --scale worker=4 worker` 指向 Kernel WS |
| **另一台 Windows 机器** | **DeepSeek Harness + WSL2 (`wslc`) + Codex 节点** | `aimp node join --runtime host --runtime wsl --label env=wsl --label cli=codex` |

---

## 5. 开发、构建与踩坑备忘（重要！）

1. **Rust 版本下限 >= 1.87**：
   - 代码使用了 `u64::is_multiple_of`（`crates/aimp-kernel/src/engine.rs`）和 `usize::is_multiple_of`（`crates/aimp-proto/src/process.rs`），`Dockerfile` 已升级到 `rust:1-bookworm`；本地或 CI 切勿降回 Rust 1.85。
2. **改前端后的两步构建顺序**：
   - 先执行 `pnpm --dir web run build`（更新 `crates/aimp-kernel/assets/dashboard.html`）；
   - 再执行 `cargo build --release -p aimp-cli`（重新把新版 HTML 内嵌进二进制）。
3. **Docker 部署 `aimp.toml` 注意事项**：
   - `docker-compose.yml` 中 `kernel` 以**可写模式**挂载 `./aimp.toml:/data/aimp.toml`（因为 `save_config_to_toml` 使用 `std::fs::write` 原地写回，支持单文件 bind mount）；
   - **必须在 `docker compose up` 前先在宿主机创建好 `./aimp.toml` 文件**，否则 Docker 会自动把它建成目录导致启动报错；
   - 树莓派/群晖纯控制面启动时务必指定服务名 `docker compose --profile kernel up -d kernel`，或使用只含 `aimp-kernel` 的精简 Compose，避免误拉起 `worker` 容器。
4. **安全红线**：
   - `aimp.toml`、`.env`、`*.db`、`*.jsonl` 均在 `.gitignore` 中，**严禁将真实 API Key、OSS AK/SK 或 `admin_password` 写入仓库或日志输出**。
5. **Windows 本机环境提示**：
   - 当前 Windows 主机与 WSL2 `Debian` 均未安装 Docker/Podman，因此采用 GitHub Actions 云端双架构打包 + Linux 服务器本地脚本打包。
   - 若本机后台有 `aimp.exe` 正在监听 `127.0.0.1:7070`，重新编译或覆盖 `plugins/aimp/bin/aimp.exe` 前需先停止该进程避免文件锁。

---

## 6. 建议的下一步工作（给 GPT 直接切入）

1. **验证 GitHub Actions 首次多架构构建**：
   - 检查仓库 Actions 中 `Build & Publish Multi-Arch Docker Images` 运行结果（确认 `linux/amd64`、`linux/arm64` 均绿灯，且 `ghcr.io/cairbin/aimpos:latest` 与离线 `.tar.gz` 产出正常；如出现任何 CI 报错直接修 `.github/workflows/docker-publish.yml` 或 `Dockerfile`）。
2. **上线群晖或树莓派纯 Kernel 容器**：
   - 准备生产 `aimp.toml`（`bind = "0.0.0.0:7070"`、强 `admin_password`、NAS Silo OSS 局域网 IP），启动容器并跑 `docker exec aimp-kernel aimp doctor --config /data/aimp.toml` 确认健康。
3. **接入 4 台算力节点 & 切换 Antigravity MCP 目标**：
   - 将当前 Windows、macOS、Linux 服务器 Worker 池、另一台 Windows（WSL2）全部连入 `ws://<Kernel局域网IP>:7070/ws/node`；
   - 更新 Windows 主力机 Antigravity 插件连接地址为 `http://<Kernel局域网IP>:7070`。
4. **真实跨机端到端验收**：
   - 下发一次包含多文件产物的真实任务，验证标签路由调度、Web 实时日志、NAS Silo OSS 归档与 `.zip` 下载、以及一次模拟/真实的配额切换流程。

---

## 7. 深入阅读文档索引

- 仓库总览：`README.md`
- 系统架构与状态机：`docs/ARCHITECTURE.md`
- 多 Agent Harness / 监工 / Swarm 与工作流协作：`docs/AGENT_HARNESS.md`
- 多机部署、NAS OSS、Docker 与一键安装脚本：`docs/DEPLOYMENT.md`
- 配置文件模板：`aimp.example.toml`
