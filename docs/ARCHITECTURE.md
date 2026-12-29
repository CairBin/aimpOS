# AIMP (All In My Power) — 系统架构说明书（v0.1.0）

> **核心范式：Agent as Compiler, AIMP as Operating System**

AIMP 是一个用**纯 Rust** 构建的分布式多模型 AI 操作系统内核。上层规划型 Agent（如 Gemini Antigravity / Swarm）扮演「编译器」，将复杂工程目标编译为带依赖关系、模型层级、资源锁与验收标准的 **Task IR（DAG）**；AIMP 内核则把多台异构机器及其上的容器（Docker / OCI、WSL2 / `wslc`、宿主机受控子进程）抽象为「进程与线程」，统一解决跨机中转、故障迁移、强弱模型协同、代码并发冲突、控制面/数据面分离与防篡改审计。

---

## 1. 传统 OS 与 AIMP 架构映射（9-Crate Workspace）

| 传统 OS 概念 | AIMP 对应抽象 | 所属 Crate |
| :--- | :--- | :--- |
| 源码 / 编译器 | 自然语言需求 / `00` 总控规划器 / 外部 Agent & Swarm | `aimp-kernel` (`planner.rs`, `swarm.rs`) / `aimp-mcp` |
| 字节码 / 指令集 | **Task IR (`TaskGraph` / `TaskUnit` / `required_labels`)** | `aimp-proto` |
| 进程与线程 | 容器隔离实例（Docker / WSL2 / `wslc` / HostProcess） | `aimp-runtime` |
| 异构 CPU 调度 | 节点标签亲和 + 最低负载均衡 + 强/中/弱模型分层与热同步 | `aimp-kernel`, `aimp-model` |
| 虚拟内存 / 锁 | **Git Worktree 写隔离** + **分布式 TTL 租约锁** + **跨机 Patch 合流** | `aimp-workspace`, `aimp-node` |
| 控制面 / 数据面 | **SQLite WAL**（轻量状态机与成本账本）+ **ObjectStore**（Local / Silo / MinIO / 阿里云 OSS / Hybrid） | `aimp-kernel` (`store.rs`, `object_store.rs`, `artifacts.rs`) |
| 守护进程 / 告警 | **7×24 定时自治调度器（Cron）** + **IM / Webhook 通知器** | `aimp-kernel` (`scheduler.rs`, `notifier.rs`) |
| 安全监护 / Auditd | **PolicyGuard + 强模型自动监管 + RBAC 多角色鉴权 + SHA-256 哈希链** | `aimp-supervisor`, `aimp-kernel` (`api.rs`) |
| 系统诊断与压测 | **`aimp doctor` 环境体检** + **`aimp bench` 真实隔离压测** | `aimp-cli`, `aimp-kernel` (`bench.rs`) |

---

## 2. 系统拓扑与控制面 / 数据面分离

```mermaid
flowchart TB
  subgraph Compiler["编译与交互层"]
    AGY["Gemini Antigravity\n(插件 v0.2 · 16 MCP 工具 + 3页签交互侧边栏)"]
    Web["React+TS+Tailwind 8页后台\n指挥 · 任务 · 产物 · 模型 · 节点 · 定时 · 存储 · 审计"]
    CLI["aimp CLI\ndoctor · bench · audit · serve"]
  end

  subgraph Kernel["aimp-kernel 控制面（RBAC: Admin / Read-Only）"]
    Planner["00 总控规划器\nFullAuto / Supervised · Milestone · Follow-Up v2+"]
    Sched["DAG 调度器\n账号轮转 + 配额 + 标签亲和 + 负载均衡 + 租约锁 + 故障迁移"]
    Sup["独立 TaskSupervisor\n确定性 PolicyGuard + 强模型自动审批 + HITL 队列"]
    Cron["7×24 后台 Cron 调度器\n(aimp-schedules.json)"]
    Relay["WebSocket Relay Hub\nNAT 穿透 + 实时日志 + 模型按授权同步"]
  end

  subgraph Data["存储、审计与通知"]
    SQLite[("SQLite WAL\n轻量元数据 + <=240字预览 + 成本账本")]
    OSS[("ObjectStore 数据面\nLocal / NAS Silo / MinIO / 阿里云 OSS / Hybrid")]
    Audit[("SHA-256 防篡改审计链\naimp-audit.jsonl")]
    Hook["Webhook / IM 通知\n飞书 · 钉钉 · 企微 · Discord · Telegram"]
  end

  subgraph Nodes["分布式计算节点池（反向 WS 接入，无需公网 IP）"]
    N1["主力机 Node\nHost (Codex CLI / Worktree) + WSL2"]
    N2["局域网 NAS / Linux Docker\n多容器常驻 Worker (--label env=docker)"]
    N3["GPU / 云主机 Node\nOllama 本地模型 / 异地算力 (--label gpu=rtx)"]
  end

  AGY & Web & CLI --> Kernel
  Kernel --> SQLite & OSS & Audit & Hook
  Relay <--> N1 & N2 & N3
```

---

## 3. 核心机制说明

### 3.1 强弱模型协同、截断自动续写与热路由 (`aimp-model`)
- **三档路由与自动升级**：支持 `Weak` / `Medium` / `Strong` 分层配置与同档位主备容灾；弱模型输出未通过校验或监管者裁决 `Escalate` 时，自动携带失败诊断向高档模型升级重试。
- **推理模型与截断自愈**：针对推理模型（如 `deepseek-reasoner`）自动放宽 `max_tokens` 至 `32_768` 并省略不支持的参数；检测 `finish_reason == "length"` 时自动触发最多 **3 跳无缝续写（Auto-Continuation）**，同时受 `max_tokens_budget` 硬上限保护。
- **上游上下文浓缩（SPEC Compaction）**：多阶段 DAG 传递上游产物时自动头尾浓缩，防止下游 Token 雪球式膨胀。
- **免重启热同步 & 真实余额监控**：支持在运维页直接热切换任意档位协议/模型/BaseURL，并通过 `KernelToNode::UpdateModelTier` 同步给持有专属凭据且获该主档位授权的在线节点；内置 DeepSeek `/user/balance` 与 OpenRouter `/api/v1/auth/key` 真实账户余额查询与低余额告警。

### 3.2 混合 Worker 与自动化测试门禁 (`aimp-node` + `aimp-model`)
1. **`LlmApiWorker`**：支持 2 轮 Supervisor 自动返工与升级。
2. **`AgenticCodingWorker`**：多轮工具调用自主编码（读写文件、列目录、删多余产物、跑命令），支持目录作用域防越界。
3. **`CliPtyWorker`（`portable-pty`）**：在真实 Windows ConPTY / POSIX PTY 中托管外部 Coding Agent CLI（如 **Codex CLI** / Claude Code / Gemini CLI），自动捕获审批提示并提交 Supervisor 裁决。
4. **`verify_commands` 前置测试门禁**：进入 Git Merge Gate 之前，自动在隔离 Worktree / 容器中执行验收命令（如 `cargo test`、`pytest`、`npm test`）；任一失败自动把完整 `stdout/stderr` 注入下一轮返工提示，驱动 `CodingAgent` 自愈重跑，全部通过后附带 `[verify_gate PASS]` 凭证才放行合并。

### 3.3 控制面 / 数据面分离、通用多文件打包与产物中心 (`object_store.rs` + `artifacts.rs` + `engine.rs`)
- **纯 Rust 签名对象存储**：内置 RFC 2104 `HMAC-SHA256`，原生同时支持 **S3/MinIO/NAS Silo/R2 (`AWS4-HMAC-SHA256`)**、**阿里云 OSS (`OSS4-HMAC-SHA256`)**、本地/SMB 目录，以及 **`hybrid` 双写容灾模式**（任一端临时失联自动读写降级）。
- **通用多文件 / 二进制跨机采集与纯 Rust UTF-8 ZIP 归档**：
  - NodeAgent 在任务执行前拍下工作目录轻量快照，任务成功且临时容器/Worktree 回收前，自动采集所有新增/修改的真实文件（源码、配置、图片、二进制构建产物，自动过滤 `.git/`、`target/`、`node_modules/` 等噪音目录）并随 `ProcessUpdate` 回传内核。
  - Kernel 端将每个真实文件按相对路径写入 `ObjectStore`（`<folder>/files/<rel_path>`），并用零依赖纯 Rust **PKZIP 2.0 归档器**（IEEE CRC-32 + UTF-8 文件名标志 `0x0800`）生成 `<task>_bundle.zip` 存入 OSS；同时开放 `GET /api/v1/processes/:id/files`、`/files/raw`、`/bundle.zip` 与整张任务图 `GET /api/v1/graphs/:id/bundle.zip` 一键下载接口。
- **SQLite 极致瘦身**：完成产物自动落盘对象存储，SQLite 仅存元数据、文件清单与 `<=240` 字预览；提供 `POST /api/v1/storage/migrate-db` 一键迁移历史大字段并执行 `VACUUM`。
- **产物中心与版本对比**：Web「产物中心」提供 **文件产物浏览器**（支持任意文件在线源码/图片/Markdown 预览、单文件下载与 `.zip` 打包）和 **版本对比工作台**（`GET /api/v1/assets` 自动归一化 `v1 / v2 / v3`，`POST /api/v1/assets/diff` 按需拉取计算行级 LCS Diff 并支持 `v2+` 增量续跑）。

### 3.4 额度自愈（CLI 原地交棒 + `PausedQuota` 休眠复活）
- **一级防线（CLI 撞墙原地交棒）**：`CliPtyWorker` 输出中检测到配额上限（经 ANSI 清理后匹配 `usage limit`、`HTTP 429`、`HTTP 402` 等）时，保留当前 Git Worktree 内已写入的半成品代码，原地切换为 `AgenticCodingWorker`（背后由 DeepSeek / Ollama 接力完成剩余工作并合并）。
- **二级防线（`PausedQuota` 休眠与自动复活）**：全线模型均耗尽时转入非终态 `ProcessState::PausedQuota`（跨重启持久化），立即释放租约锁与临时容器并推送 Webhook；15 秒后台调度器在冷却到期或 60 秒余额探针检测到上游恢复 `Available` 时全自动唤醒续跑。

### 3.5 Web 管理密码门禁、多角色 RBAC 与防篡改审计 (`api.rs` + `aimp-supervisor`)
- **执行授权**。Kernel 按图的所有者构造 `ExecutionScope`，提交和派发时检查 `WorkerAccess`。调度器按节点名、已注册模型、运行环境和标签选取可用节点。Worker 在创建目录前复核授权，模型路由在每次调用时保留授权端点并共享原有 RPM 计数。节点口令可绑定到稳定的名称。详见[节点授权与工作区](DEPLOYMENT.md#节点授权与独立工作区)。
- **节点运维**。登录凭据和调度器共享 `engine/fleet.rs` 的节点目录。身份与维护策略按节点名持久化，实际执行和心跳按临时会话 ID 隔离。WebSocket 注册在调度锁下复核凭据版本。停用前同时检查上报槽位和已分配进程。维护节点不计入可派发空位，选定执行节点时也会再次排除。节点离线告警有 10 秒重连宽限期。详见[节点运维](DEPLOYMENT.md#节点运维与维护模式)。
- **多用户调度**。调度锁保护最近一次成功派发的账号和进程分配。每个账号每轮派发一个可执行进程，系统任务共享一个队列。节点心跳以 Kernel 已分配进程数为下限。并发按进程状态计算，在线等待审批占用槽位，审批会话中断和上游配额休眠释放槽位。
- **跨节点工作区**。`engine/workspace_sync.rs` 在调度时按图所有者和项目名查找最新成功版本，并识别正在使用的工作区。SQLite 的进程 JSON 保留版本、摘要和对象引用。Worker 在独立临时目录里恢复，成功时回传文件集，配额休眠时回传私有进度。Kernel 管理对象存储，下载时核对摘要，按进程尝试次数过滤过期回传。详见[同步与恢复](DEPLOYMENT.md#跨节点工作区同步)。
- **Worker 资源**。每轮调度从已分配的进程重建账号和节点的 Docker 预留，成功派发后立即计入本轮。Kernel 和 Worker 共用 `aimp-proto/src/resources.rs` 的任务和交付物检查。受限 Worker 每次通过内置路由调用模型前，经 WebSocket 发送 `ModelPermitRequest`。Kernel 根据当前进程和连接查找所有者，在 SQLite v6 的 `worker_permits` 表中写入许可时间后再回复。详见[配置示例](DEPLOYMENT.md#按账号限制-worker-资源)。
- **中断恢复**。SQLite v5 增加 `pending_approvals` 和 `milestone_projects`。进程和审批一起提交，阶段与任务图一起提交。Kernel 对中断审批等待人工选择，对未完成的阶段定期复查。节点通过双向心跳检测中断，连接标识隔离新旧会话。详见[恢复与密钥说明](DEPLOYMENT.md#故障恢复与节点密钥)。
- **用量归属**。SQLite 从 v4 起在 `usage_ledger` 保存账号 ID。`engine/quota.rs` 从账本恢复 UTC 月度索引，按进程记录计算交付物容量。并发上限约束派发，月度和容量阈值在记账后约束新提交、新规划和后续派发。详见[配额说明](DEPLOYMENT.md#按账号分配计算资源)。
- **外部 Supervisor 账号与权限**。每个 `[[kernel.supervisors]]` 对应一个稳定 ID。任务图的 `owner_id` 由认证结果决定，子进程和产物通过图继承归属。里程碑推进、迭代、批量唤醒、日志流和费用统计遵守同一范围。全局只读观察者可跨用户查看数据。
- Web 登录使用随机 `HttpOnly; SameSite=Strict` 会话，退出后服务端撤销。单独配置的节点口令只允许连接节点中继。参见[部署与权限说明](DEPLOYMENT.md#5-为每个外部-supervisor-分配独立账号)。
- **SHA-256 哈希链**：所有调度、锁获取、监管裁决、模型调用与进程终态事件串联写入 `aimp-audit.jsonl`，可通过 `aimp audit verify` 离线校验防篡改。

### 3.6 Antigravity 原生插件 v0.2 与 SEP-1865 三页签交互侧边栏 (`aimp-mcp` + `plugins/aimp/`)
- `aimp mcp serve` 使用独立的 `AIMP_SUPERVISOR_TOKEN` 或显式指定的凭据。调用 `aimp_whoami` 核对身份。
- 暴露 **17 个标准 MCP 工具**（含 `aimp_resume_paused_quota`）与 **3 个资源**（含 `ui://aimp/monitor.html`，MIME `text/html;profile=mcp-app`，`hideFloatingComposer: true`）。
- 侧边栏升级为 **3 页签交互应用**（`集群总览` / `审批与休眠` / `快捷下发`），支持在 Antigravity 内直接批准/驳回待审请求、一键唤醒 `PausedQuota` 休眠任务、一句话快捷下发多小组任务，以及通过 `com.google.antigravity/toggle-aux-pane` 一键在侧边栏打开完整 Web 工作台。
