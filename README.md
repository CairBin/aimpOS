<div align="center">

# AIMP · All In My Power

**Agent as Compiler, AIMP as Operating System.**

纯 Rust 构建的分布式多模型 AI 操作系统内核<br>
多机异构算力调度 · 企业级多用户治理 · 额度自愈 · 独立 NAS 存储配额 · 防篡改审计

![Rust](https://img.shields.io/badge/Rust-1.87%2B-orange?logo=rust)
![Docker](https://img.shields.io/badge/Docker-amd64%20%7C%20arm64-2496ED?logo=docker)
![Web Console](https://img.shields.io/badge/Console-React%2018%20%2B%20Tailwind%20v4-38BDF8?logo=react)
![Workspace](https://img.shields.io/badge/Workspace-9%20Crates-6366F1)
![License](https://img.shields.io/badge/License-MITNC--1.0-10B981)

[快速开始](#快速开始) · [核心能力](#核心能力) · [Web 控制台](#web-管理控制台) · [产物交付](#产物获取方式) · [文档导航](#文档导航)

</div>

---

## 为什么选择 AIMP？

当单一 AI 客户端遇到**长任务串行瓶颈、多机算力割裂、账号配额撞墙、代码并发冲突、多人共用越权**时，AIMP 将上层规划型 Agent（Gemini Antigravity / Codex / Claude / Swarm）抽象为「编译器」，把底层多台物理机、WSL2 与 Docker 容器统一抽象为「进程与算力池」，用单个轻量 Rust 二进制（控制面常驻内存 ~20–40 MB）提供完整的 **AI OS 控制面、数据面与多用户治理中心**。

```mermaid
flowchart LR
  subgraph Entry["指挥与交互层"]
    Web["Web 11 页管理台\nHTTP :7070"]
    AGY["Antigravity 插件 v0.2\n17 MCP 工具 · 3-Tab 侧边栏"]
    CLI["aimp CLI\nserve · node managed · backup · doctor · bench"]
  end

  subgraph Kernel["aimp-kernel 控制面"]
    Gov["多用户治理\nRBAC · 用户组模板 · 优先级与预留 · 用户资源看板"]
    Sched["DAG 调度与监管\n00 总控 · 租约锁 · 额度自愈 · Cron"]
    Ops["高可用与运维\n部署向导 · 托管升级 · NAS 对账 · 定时加密备份 · 监控告警"]
    WS["独立 WS 中继\nWS :7071（可选与 7070 分离）"]
  end

  subgraph Compute["异构算力池（反向 WS 穿透 NAT）"]
    N1["主力机 / macOS\nHost · Codex CLI · Worktree"]
    N2["Windows + WSL2\n隔离沙箱 · DeepSeek Harness"]
    N3["Linux / 群晖 Docker 池\n每容器独立身份 · 标签亲和"]
  end

  subgraph Data["控制面 / 数据面分离"]
    DB[("SQLite WAL\n状态机 · 目录 · 成本账本")]
    OSS[("NAS / 对象存储\nusers/&lt;id&gt;/ 独立配额 · .zip 归档")]
    Audit[("系统审计中心\nSHA-256 防篡改链 · 资源账单")]
  end

  Web & AGY & CLI --> Gov --> Sched
  Gov & Sched --> Ops
  Sched <--> WS
  WS <--> N1 & N2 & N3
  Sched & Ops --> DB & OSS & Audit
```

---

## 核心能力

### 1. 多模型协同与两级额度自愈
- **分层路由与自动升级**：支持 `Weak / Medium / Strong` + `Supervisor` 四档配置、同档主备容灾、截断 3 跳自动续写与上游 SPEC 浓缩；支持 Web 端 8 大主流厂商一键预设、在线对话测速与热写回 `aimp.toml`。
- **CLI 原地交棒 + 休眠复活**：当 Codex / Claude / Gemini CLI 撞上 5 小时或周配额上限时，保留当前 Git Worktree 半成品**原地无缝交棒**给 DeepSeek / Ollama；全线额度耗尽自动进入 `PausedQuota` 休眠态释放锁与容器，冷却到期或余额恢复后全自动复活续跑。

### 2. 企业级多用户 OS 治理
- **用户组与权限模板**：在 Web 端创建可复用权限组（内置 3 套推荐模板），支持多选 Supervisor 一键批量套用模板、同步全组成员与批量启停，会话实时失效生效。
- **用户优先级与算力预留**。调度器按 `-100..=100` 的优先级派发，同级轮转。按账号可用节点检查槽位、Docker CPU 和内存预留。
- **独立 NAS 存储空间与容量管理**。每个 Supervisor 的对象按 `users/<id>/` 隔离。Kernel 在上传前预留字节，确认删除后释放额度，失败对象可重试。详见[计量范围与清理流程](docs/DEPLOYMENT.md#独立-nas-存储空间管理与系统审计中心)。
- **Supervisor 用户资源看板（`#/resources`）**：独立按用户展示实时并发槽位/预留、Docker 分配量、NAS 存储占用，以及 UTC 当月 Token、估算费用、模型调用与任务完成/失败/终止分布；服务端按登录角色自动过滤（详见[用户资源看板](docs/DEPLOYMENT.md#68-用户资源看板)）。
- **系统管理审计中心**：SHA-256 防篡改哈希链全量追踪权限变更、用户组操作、节点运维、系统热配置、存储超限与清理、对账及备份事件；内置按用户聚合的月度资源消耗账单及 CSV / JSON 一键导出。

### 3. 异构多机集群、托管升级与加密灾备
- **集群部署向导与托管 Worker 自动升级**：内置 5 套机器预设（支持切换托管更新模式），一键生成无密钥模板与多容器独立身份 Compose；新增 Ed25519 离线签名发布（`aimp node keygen` / `publish`）与本地托管启动器（`aimp node managed`），控制面下发目标版本后节点自动验签、等待在途任务排空再切换，失败自动回退上一版本（原有 `node join` 手动模式继续兼容，详见[托管安装与升级](docs/DEPLOYMENT.md#66-托管-worker-安装和升级)）。
- **跨机断线迁移与旧节点围栏**：节点意外失联后自动排除维护态与待升级节点，将任务迁移到健康节点并同步恢复同账号跨机工作区（SHA-256 校验），用会话代次围栏拦截过期节点延迟回写；断线挂起的人工审批支持安全复核重试。
- **Web 与 WS 端口分离**：支持通过 `--ws-bind` / `AIMP_WS_BIND` / `[kernel].ws_bind` 将 Web 控制台与 REST API（如 `:7070`）和 WebSocket 通道（`/ws/node`、`/ws/logs`，如 `:7071`）解耦监听，共享同一鉴权与会话。
- **NAS 对账与定时加密备份轮换**：每 15 分钟只读核对实物与账面记录，管理员确认预览（`scan_id`）后安全清理系统识别的孤立对象；控制面支持明文 `.zip` 与 **AES-256-GCM 加密 `.aimpbak`** 在线/离线备份，并可配置 1–720 小时定时加密备份与保留 1–365 份安全轮换（自动保护手动副本、陌生及损坏文件，详见[加密备份与保留策略](docs/DEPLOYMENT.md#67-加密备份与保留策略)）。
- **多架构开箱镜像**：GitHub Actions 自动构建 `linux/amd64`（群晖 x86_64 / Linux）与 `linux/arm64`（树莓派 64 位 / ARM64 NAS）双架构镜像至 `ghcr.io/cairbin/aimpos:latest`，同步产出离线 `.tar.gz` 导入包。

### 4. 隔离工作区与通用多文件交付
- **Git Worktree 写隔离 + 单测门禁**：分布式 TTL 文件租约锁防止并行写冲突；合并前自动执行 `verify_commands`（`cargo test` / `pytest` / `npm test`），失败自动带诊断日志打回 `CodingAgent` 返工。
- **跨节点工作区同步**：支持同账号小型受管项目在 Windows / macOS / Linux 节点间加密校验自动交接。
- **通用产物中心**：不限于 HTML / Markdown——节点清理前自动采集真实源码、配置、图片与二进制文件，由纯 Rust PKZIP 归档器生成 UTF-8 `.zip` 存入本地 / NAS Silo / MinIO / 阿里云 OSS / Hybrid 双写存储。

---

## 快速开始

### 方式 A：Docker 多架构一键部署（推荐用于树莓派 / 群晖 NAS）

> 控制面镜像已内嵌全部 Web 前端与纯 Rust 二进制，无需安装 Node.js 或 Rust 工具链，常驻内存约 20–40 MB。

1. 在宿主机准备配置文件（`cp aimp.example.toml aimp.toml`，设置 `bind = "0.0.0.0:7070"`、`admin_password` 与 `[storage]`）。
2. 启动纯控制面 Kernel（可选通过 `AIMP_WS_BIND=0.0.0.0:7071` 开启 Web / WS 双端口分离）：

```bash
# 拉取多架构官方镜像（自动匹配群晖 amd64 / 树莓派 arm64）
docker pull ghcr.io/cairbin/aimpos:latest

# 或使用仓库自带 docker-compose.yml（仅启动纯 Kernel 控制面）
AIMP_WS_BIND=0.0.0.0:7071 docker compose --profile kernel up -d kernel
```

> 离线环境可从 GitHub Releases 下载 `aimp-linux-amd64.tar.gz` / `aimp-linux-arm64.tar.gz`，或用 [scripts/build-docker-images.sh](scripts/build-docker-images.sh) 本地打包；完整容器控制面与各平台节点部署见 [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md#23-docker-部署纯控制面-kernel推荐生产)。

### 方式 B：源码一键编译安装（Windows / Linux / macOS / WSL2）

```powershell
# Windows (PowerShell)
.\scripts\install.ps1 -AddToPath
```

```bash
# Linux / macOS / WSL2
chmod +x ./scripts/install.sh && ./scripts/install.sh
```

启动内核并接入节点：

```bash
# 1. 初始化配置并体检（aimp.toml 已在 .gitignore 中，严禁提交密钥）
aimp config init --output aimp.toml
aimp doctor --config aimp.toml

# 2. 启动内核（可选 --ws-bind 将 WS 端口与 Web 端口分离）
aimp kernel serve --config aimp.toml \
  --bind 0.0.0.0:7070 \
  --ws-bind 0.0.0.0:7071 \
  --with-local-node

# 3. 在其他机器（Windows / macOS / WSL2）加入计算节点
aimp node join --config aimp-worker.toml \
  --kernel ws://<内核局域网IP>:7071/ws/node \
  --name win-wsl --runtime host,wsl --label env=wsl

# 4. Linux 多容器使用向导生成的配置，先按清单分别设置节点令牌
docker compose -f docker-compose.worker.yml up -d

# 5. 在线备份与定时轮换请在已鉴权管理台配置；CLI 离线备份/恢复须先停止 Kernel
aimp backup keygen --output backup.aimp-key
export AIMP_BACKUP_KEY_FILE="$PWD/backup.aimp-key"
aimp backup create --config aimp.toml --encrypt --output before-upgrade.aimpbak
aimp backup verify --archive before-upgrade.aimpbak
# 恢复前请先核验来源，默认拒绝覆盖（完整步骤见部署手册 §6.4 / §6.7）
# aimp backup restore --archive before-upgrade.aimpbak --config aimp.toml

# 6. 可选：启用签名托管 Worker 自动升级（详见部署手册 §6.6）
# aimp node keygen --private release.aimp-signing-key --public worker.pub
# aimp node publish --repository ./releases --private release.aimp-signing-key
# aimp node managed --config aimp-worker.toml --repository ./releases --public worker.pub --control-url http://<内核IP>:7070
```

打开浏览器访问 **`http://127.0.0.1:7070/`**（或 `http://<内核IP>:7070/`），使用 `admin_password` 登录即可进入 11 页管理控制台。

---

## Web 管理控制台

内嵌于单个 `aimp` 可执行文件内（React 18 + TypeScript + Vite 6 + Tailwind CSS v4），按 RBAC 角色动态呈现 **11 个治理页面**：

| 导航分组 | 页面 | 路由 | 核心用途 |
| :--- | :--- | :--- | :--- |
| **工作台** | 团队指挥 | `#/overview` | 00 总控一键派单、进度总览、可搜索任务切换与人工审批 |
| | 任务中心 | `#/tasks` | 任务图列表、休眠任务唤醒、v2 增量续跑与进程详情抽屉 |
| | 产物中心 | `#/artifacts` | 通用多文件树预览、单文件/整包 `.zip` 下载、`v1 vs v2` 并排 Diff |
| **集群与治理** | 用户资源（Supervisor 视图为「我的资源」） | `#/resources` | 按账号查看实时槽位/预留、Docker 分配量、NAS 存储、当月 Token/费用与任务分布 |
| | 集群监控 | `#/monitor` | 全局健康度、机器状态矩阵、用户资源水位与分级异常告警中心（含对账/自动备份告警） |
| | 用户与用户组 | `#/accounts` | Supervisor 账号/令牌签发、用户组权限模板批量下发、优先级/预留/NAS 配额 |
| | 模型管理 | `#/models` | 4 档位模型热配置、8 厂商预设、Fallback 容灾链、实时对话测速与写回 TOML |
| | 节点运维 | `#/cluster` | **集群部署向导**（支持托管模式）、**Worker 版本管理**、节点维护/停用/轮换、负载趋势与压测 |
| | 策略与定时 | `#/automation` | **任务执行护栏与防卡死策略**（超时/Token/轮次/熔断均支持无上限 `0`）、7×24 周期 Cron 与多渠道 Webhook |
| | 存储与备份 | `#/storage` | Local/OSS/Hybrid 热切换、NAS 空间清理、**NAS 自动对账**、**定时加密备份与轮换**、在线 Doctor |
| | 审计中心 | `#/audit` | 权限/节点/资源/存储/备份分类审计时间线、CSV/JSON 导出、用户资源消耗账单、实时日志流 |

---

## 产物获取方式

| 任务形态 | 落地位置 | 获取方式 |
| :--- | :--- | :--- |
| **已有 Git 仓库开发** | 经 `verify_commands` 门禁合入 `repo_path` 主分支 | 本地 `git log` / `git diff` 直接获取；同步归档至产物中心 |
| **全新多文件工程 / 二进制** | `workspace_dir` + 对象存储 `users/<id>/deliverables/` | Web **产物中心** 在线浏览/单文件下载，或一键下载整包 `.zip` |
| **跨机 Docker / WSL2 任务** | 容器销毁前自动回传内核并归档 OSS | Web **产物中心** 或 `GET /api/v1/graphs/{id}/bundle.zip` |
| **调研报告 / 原型文档** | 对象存储归档（`.md` / `.html` / `_bundle.zip`） | 进程抽屉或 **产物中心** 渲染阅读、版本 Diff 与下载 |

---

## 文档导航

| 文档 / 资产 | 说明 |
| :--- | :--- |
| [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md) | **多机与容器部署实战手册**：双端口分离、树莓派 & 群晖 Docker、多用户与组、托管 Worker 升级、定时加密备份与保留策略、用户资源看板、NAS 对账与故障恢复 |
| [docs/AGENT_HARNESS.md](docs/AGENT_HARNESS.md) | **多 Agent 协同实战指南**：Gemini Antigravity + Codex CLI + DeepSeek Harness、Swarm/工作流结合、额度撞墙自救 |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | **系统架构说明书**：9-Crate 映射、控制面/数据面分离、调度与多用户治理内核设计、SEP-1865 MCP App |
| [docs/HANDOFF.md](docs/HANDOFF.md) | **工程交接基线文档**：模块速查、当前测试与验证状态、跨 AI 协作约定 |
| [aimp.example.toml](aimp.example.toml) | 全量注释配置模板（双端口、账号与预留限额、模型分层、NAS OSS 与通知） |
| [plugins/aimp/](plugins/aimp/) | Antigravity 原生插件 v0.2.0（17 MCP 工具 + 3-Tab 交互式侧边监控面板） |
| [.github/workflows/docker-publish.yml](.github/workflows/docker-publish.yml) | 多架构 Docker CI（并行构建 `amd64` + `arm64` 推送 GHCR 并附离线 `.tar.gz`） |

---

## 开发与验证门禁

> 构建环境要求 **Rust >= 1.87**（使用 `is_multiple_of` 等稳定 API）与 **Node.js 18+ / pnpm**（仅修改前端时需要）。

```bash
# 1. 构建 React 单文件面板（自动同步至 crates/aimp-kernel/assets/dashboard.html）
pnpm --dir web install
pnpm --dir web run build

# 2. Rust 全量严格检查、单测与发布构建
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release -p aimp-cli
```

---

## License

Licensed under the **MIT + NO CLAUDE License (`MITNC-1.0`)** — see [LICENSE](LICENSE) for details.
