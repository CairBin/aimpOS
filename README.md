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
| [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md) | **多机与容器部署实战手册**：主控机局域网配置、RBAC 双角色 Token、Windows/Linux/WSL2/NAS Docker/云主机接入、Silo/OSS/Hybrid 与 Webhook |
| [docs/AGENT_HARNESS.md](docs/AGENT_HARNESS.md) | **Gemini Antigravity + Codex GPT + DeepSeek Harness 协同指南**：混合 DAG 下发、PTY 自动审批托管、Worktree 单测门禁与 `v2+` 迭代 |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | **系统架构说明书（v0.1.0）**：9-Crate 映射、控制面/数据面分离、截断续写、自动化测试门禁与 SEP-1865 MCP App 设计 |
| [aimp.example.toml](aimp.example.toml) | 完整配置模板（模型分层、节点标签、RBAC Token、Silo/OSS/Hybrid 存储、Webhook 通知） |
| [Dockerfile](Dockerfile) & [docker-compose.yml](docker-compose.yml) | 多阶段构建镜像与 NAS / Linux 一键多容器集群编排（支持 `--scale worker=4`） |
| [scripts/install.ps1](scripts/install.ps1) & [scripts/install.sh](scripts/install.sh) | Windows / Linux / macOS / WSL2 一键 Release 编译安装与 Antigravity 插件同步脚本 |
| [plugins/aimp/](plugins/aimp/) | Antigravity 原生插件包（15 MCP 工具 + `ui://aimp/monitor.html` 实时侧边栏） |

---

## 核心特性

- **00 总控自动规划 + 强弱模型分层协同 & 热路由**：
  - 一句话下达目标自动拆分为多专业小组 DAG，`FullAuto` 模式免人工逐次确认同时保留确定性高危拦截门禁。
  - 支持 `Weak → Medium → Strong` 自动升级、主备容灾、3 跳截断自动续写、上游 SPEC 浓缩、Web 运维页免重启热切换模型并实时广播至所有在线节点，以及 DeepSeek / OpenRouter 真实账户余额监控。
- **多机集群 + 容器即进程 + 标签亲和调度**：
  - 统一 `ContainerRuntime` 抽象（`HostProcess` / `WSL2` / `Docker`），反向 WebSocket Relay 穿透 NAT，支持 `--label key=val` 标签亲和调度、最低负载均衡、断线故障自动迁移与「一键生成子节点加入命令」。
- **Git Worktree 隔离 + 跨机 Patch 合流 + 自动化测试门禁**：
  - 分布式 TTL 租约锁防死锁；支持在 Git Merge Gate 前自动执行 `acceptance.verify_commands`（如 `cargo test` / `pytest` / `npm test`），失败自动带日志打回 `CodingAgent` 返工。
- **控制面 / 数据面分离 + 成果资产库 Diff 对比**：
  - SQLite WAL 仅存轻量状态机与 `<=240` 字预览；完整 `.md` / `.html` 产物自动落盘 `local`、局域网 NAS **Silo / MinIO / 阿里云 OSS** 或 **`hybrid` 双写容灾**；支持「成果资产库」全量检索、`v1 vs v2` 行级 LCS Diff、双沙箱并排网页对比与一键 `v2+` 增量续跑。
- **7×24 定时自治 + IM 通知 + RBAC 多角色鉴权 + 一键体检/压测**：
  - 内置持久化周期调度器（`aimp-schedules.json`）与飞书/钉钉/企微/Discord/Telegram/通用 Webhook；支持 `auth_token`（管理员）+ `readonly_token`（只读观察者）双角色 RBAC；内置 `aimp doctor` 环境体检与 `aimp bench` WSL2/Docker 真实隔离压测。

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

```bash
# 1. 初始化并编辑配置（aimp.toml 已加入 .gitignore，绝不提交密钥）
aimp config init --output aimp.toml

# 2. 环境体检 & WSL2 真实隔离压测
aimp doctor --config aimp.toml
aimp bench --runtime wsl --concurrency 4 --iterations 6 --memory-mb 256

# 3. 启动内核控制面（多机接入时建议监听 0.0.0.0:7070 并开启 auth_token）
aimp kernel serve --config aimp.toml --bind 0.0.0.0:7070 --with-local-node

# 4. 在另一台局域网机器 / WSL2 加入计算节点
aimp node join --config aimp.toml \
  --kernel ws://<主控机IP>:7070/ws/node \
  --name worker-node-2 \
  --runtime host,wsl,docker \
  --label role=worker --label env=lan

# 5. 或在 NAS / Linux 服务器用 Docker Compose 一键拉起 4 个隔离容器节点
KERNEL_WS_URL="ws://<主控机IP>:7070/ws/node" AIMP_AUTH_TOKEN="你的密码" \
  docker compose up -d --build --scale worker=4 worker
```

---

## 开发测试门禁

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release -p aimp-cli
```
