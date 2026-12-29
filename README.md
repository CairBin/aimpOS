# AIMP (All In My Power)

**Agent as Compiler, AIMP as Operating System.**

AIMP 是一个用**纯 Rust** 构建的分布式多模型 AI 操作系统（v0.1.0）：把多台机器与容器抽象为进程/线程，把强弱多模型路由抽象为算力调度器，把任务监管者 + SHA-256 哈希链抽象为内核安全审计层，并提供三视图 Web 工作台与 Antigravity 原生插件侧边栏。

```mermaid
flowchart LR
  User["用户 / 外部 Agent / Swarm\n(Web 工作台 · MCP · Antigravity 插件)"] -->|Goal / TaskGraph IR| Kernel["aimp-kernel 控制面\n00 总控规划 · 调度器 · 租约锁 · 定时 Cron · 通知器"]
  Kernel <-->|WebSocket Relay\nNAT 穿透 + 模型热同步| Node1["Node 1 (主力机 / WSL2)\nHost (Codex CLI) · WSL · Docker"]
  Kernel <-->|WebSocket Relay| Node2["Node 2 (局域网 NAS / Docker / GPU)\n标签亲和调度"]
  Kernel --> SQLite["SQLite WAL 控制面\n(元数据 + 成本账本)"]
  Kernel --> OSS["对象存储数据面\nLocal / NAS Silo / MinIO / 阿里云 OSS / Hybrid"]
  Kernel --> Audit["SHA-256 防篡改审计链\n(aimp-audit.jsonl)"]
  Kernel --> Webhook["Webhook / IM 推送\n飞书 · 钉钉 · 企微 · Discord"]
```

---

## 文档与部署导航

| 文档 / 模板 | 说明 |
| :--- | :--- |
| [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md) | **多机与容器部署实战手册**：主控机局域网配置、RBAC 多角色 Token、Windows/Linux/WSL2/NAS Docker/云主机接入、Silo/OSS/Hybrid 与 Webhook |
| [docs/AGENT_HARNESS.md](docs/AGENT_HARNESS.md) | **协同实战指南**：Swarm / 工作流 / 子代理结合方式、Gemini + Codex + DeepSeek Harness、额度撞墙交棒与休眠自复活、通用多文件与 `.zip` 产物获取 |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | **系统架构说明书（v0.1.0）**：9-Crate 映射、控制面/数据面分离、截断续写、自动化测试门禁与 SEP-1865 MCP App 设计 |
| [aimp.example.toml](aimp.example.toml) | 完整配置模板（模型分层、节点标签、RBAC Token、Silo/OSS/Hybrid 存储、Webhook 通知） |
| [Dockerfile](Dockerfile) & [docker-compose.yml](docker-compose.yml) | 多阶段构建镜像与 NAS / Linux 一键多容器集群编排（支持 `--scale worker=4`） |
| [scripts/install.ps1](scripts/install.ps1) & [scripts/install.sh](scripts/install.sh) | Windows / Linux / macOS / WSL2 一键 Release 编译安装与 Antigravity 插件同步脚本 |
| [plugins/aimp/](plugins/aimp/) | Antigravity 原生插件包 v0.2.0（17 个 MCP 工具 + 3 页签交互式侧边栏 + 独立账号） |
| [web/](web/) | React 18 + TypeScript + Vite + Tailwind CSS 现代多页面后台源码（构建输出单文件嵌入 `aimp.exe`） |

---

## 核心特性

- **00 总控自动规划 + 强弱模型分层协同 & 额度自愈**：
  - 一句话下达目标自动拆分为多专业小组 DAG，`FullAuto` 模式免人工逐次确认同时保留确定性高危拦截门禁。
  - 支持 `Weak → Medium → Strong` 自动升级、主备容灾、3 跳截断自动续写、实时 SSE Token 流式日志、上游 SPEC 浓缩、Web 运维页免重启热切换模型（持久化至脱敏 `aimp.overrides.json`）并[按节点和档位授权同步](docs/DEPLOYMENT.md#故障恢复与节点密钥)，以及 DeepSeek / OpenRouter 真实账户余额监控。
  - 支持[按 Supervisor 账号限制 Worker 资源](docs/DEPLOYMENT.md#按账号限制-worker-资源)，包括 Docker CPU、内存、GPU 预留，跨节点模型调用速率和单任务交付大小。
  - **两级额度防线**：当 Codex / Claude / Gemini CLI 触达 5 小时/周配额时，保留当前 Git Worktree 半成品原地交棒给 DeepSeek / Ollama；全线额度耗尽自动进入 `PausedQuota` 休眠态、释放锁与临时容器，待冷却结束或余额恢复后全自动原地复活续跑。
- **多机集群 + 容器即进程 + 标签亲和调度**：
  - 统一 `ContainerRuntime` 抽象（`HostProcess` / `WSL2`（自动 `WSLENV` 透传）/ `Docker`），反向 WebSocket Relay 穿透 NAT，采集真实宿主机 CPU/RAM 指标，支持 `--label key=val` 标签亲和调度、断线故障自动迁移与「一键生成子节点加入命令」。
- **Git Worktree 隔离 + 跨机 Patch 合流 + 自动化测试门禁**：
  - 分布式 TTL 租约锁防死锁；支持在 Git Merge Gate 前自动执行 `acceptance.verify_commands`（如 `cargo test` / `pytest` / `npm test`），失败自动带日志打回 `CodingAgent` 返工。
- **通用多文件与二进制产物归档 + 产物中心**：
  - 不限于 HTML/Markdown：Node 在容器/Worktree 清理前自动采集真实新增/修改文件（`.rs`、`.toml`、`.py`、`.json`、`.png`、`.exe`、`.wasm` 等）并回传内核；内核内置零依赖纯 Rust UTF-8 ZIP 归档器，将真实文件树与整包 `.zip` 存入 `local` / 局域网 NAS **Silo / MinIO / 阿里云 OSS** / **`hybrid` 双写存储**。
  - Web 工作台采用 **React + TypeScript + Vite + Tailwind CSS 左侧导航多页面后台**（9 个按角色展示的功能页，包括 `团队指挥` / `任务中心` / `产物中心` / `用户与节点` / `模型管理` / `节点运维` / `定时与通知` / `存储与体检` / `日志与审计`），其中 **模型管理中心** 支持 8 大主流厂商一键预设、主备容灾链管理、只写不回传明文的 API Key 热配置（可选持久写回 `aimp.toml`）与单模型实时对话测速。
- **7×24 定时自治 + IM 通知 + Web 管理密码登录门禁 + 一键体检/压测**：
  - 内置持久化周期调度器（`aimp-schedules.json`）与飞书/钉钉/企微/Discord/Telegram/通用 Webhook；支持独立 Supervisor 账号、管理员、全局只读观察者和节点凭据；内置 `aimp doctor` 环境体检与 `aimp bench` WSL2/Docker 真实隔离压测。

---

## 如何获取任务产物（不限于 HTML）

| 你的任务类型 | 产物落地位置 | 如何直接拿到手 |
| :--- | :--- | :--- |
| **已有 Git 仓库的代码开发**<br>（如 Rust 重写、功能迭代） | 直接合入目标仓库主分支（`repo_path`） | 本地仓库 `git log` / `git diff` 直接拿到完整提交；同时可在 Web **产物中心** 查看变更文件并下载 `.zip`。 |
| **全新多文件工程 / 二进制构建**<br>（`.rs`/`.py`/`.json`/`.png`/`.wasm`/`.exe` 等） | 写入指定的 `产出目录 (workspace_dir)`，并自动打包上传至 **NAS Silo OSS / Local** | 在 Web **团队指挥** 点击 **`下载整套产物 (.zip)`**，或在 **产物中心** 展开文件树在线查看源码/图片、下载单文件或下载 `.zip` 整包。 |
| **跨机 Docker / WSL2 无 Git 任务** | 节点在容器销毁前自动采集新生成/修改文件并回传主控机与 OSS | Web **产物中心** 直接浏览/下载，或调用 `GET /api/v1/graphs/{id}/bundle.zip` / `GET /api/v1/processes/{id}/files`。 |
| **纯文本方案 / 调研报告 / 网页原型** | 归档至 OSS（`oss://<bucket>/aimp/deliverables/<项目>/`） | 点击小组卡片右侧抽屉或 **产物中心** 渲染阅读、下载 `.md` / `.html` 或 `.zip`。 |

---

## 一键安装与快速开始

### 1. 本机一键安装（Release 编译 + 插件同步 + `aimp doctor`）

```powershell
# Windows (PowerShell)
.\scripts\install.ps1 -AddToPath
```

```bash
# Linux / macOS / WSL2
chmod +x ./scripts/install.sh && ./scripts/install.sh
```

### 2. 启动主控机并接入多台机器 / 容器

先按[部署文档第 5 节](docs/DEPLOYMENT.md#5-为每个外部-supervisor-分配独立账号)为每个上层指挥端分配账号。MCP 使用 `AIMP_SUPERVISOR_TOKEN`。计算节点使用 `AIMP_NODE_TOKEN`，Compose 默认读取独立的 `aimp-worker.toml`。

管理员可在[节点运维](docs/DEPLOYMENT.md#节点运维与维护模式)中注册独立 Worker、查看负载趋势、暂停派发、停用空闲节点和轮换节点令牌。离线 Webhook 告警默认关闭。

管理员可在[用户与节点](docs/DEPLOYMENT.md#用控制台管理-supervisor)中创建独立用户、签发或重置访问令牌、分配计算节点和调整资源配额。保存后即时生效。

外部 Supervisor 按账号轮流获得空闲执行槽位。可选的 [limits 配置](docs/DEPLOYMENT.md#按账号分配计算资源) 限制并发进程、月度 Token、月度估算费用和累计交付物容量。通过 Web 计算节点页或 `aimp_whoami` 查看当前用量和限制原因。

按[节点授权与独立工作区](docs/DEPLOYMENT.md#节点授权与独立工作区)配置每台计算机的独立口令，以及账号能用的节点、模型、Docker 镜像和 WSL 发行版。先升级 Worker。代码任务默认使用账号目录，旧的绝对路径、Git 工作树和自定义挂载需单独授权。可选的[跨节点工作区同步](docs/DEPLOYMENT.md#跨节点工作区同步)让同一账号的小型项目在不同 Worker 间交接，默认关闭。

```bash
# 1. 初始化并编辑配置（aimp.toml 已加入 .gitignore，绝不提交密钥）
aimp config init --output aimp.toml

# 2. 环境体检 & WSL2 真实隔离压测
aimp doctor --config aimp.toml
aimp bench --runtime wsl --concurrency 4 --iterations 6 --memory-mb 256

# 3. 启动内核控制面（多机接入前必须配置身份验证）
aimp kernel serve --config aimp.toml --bind 0.0.0.0:7070 --with-local-node

# 4. 在另一台局域网机器 / WSL2 加入计算节点
aimp node join --config aimp.toml \
  --kernel ws://<主控机IP>:7070/ws/node \
  --name worker-node-2 \
  --runtime host,wsl,docker \
  --label role=worker --label env=lan

# 5. 或在 NAS / Linux 服务器用 Docker Compose 一键拉起 4 个隔离容器节点
KERNEL_WS_URL="ws://<主控机IP>:7070/ws/node" \
  docker compose up -d --build --scale worker=4 worker
```

---

## 开发测试门禁

```bash
# 前端多页面后台构建（自动同步单文件产物至 crates/aimp-kernel/assets/dashboard.html）
pnpm --dir web install
pnpm --dir web run build

# Rust 全量检查与编译
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release -p aimp-cli
```
