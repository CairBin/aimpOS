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
| 安全监护 / Auditd | **PolicyGuard + 强模型自动监管 + RBAC 双角色鉴权 + SHA-256 哈希链** | `aimp-supervisor`, `aimp-kernel` (`api.rs`) |
| 系统诊断与压测 | **`aimp doctor` 环境体检** + **`aimp bench` 真实隔离压测** | `aimp-cli`, `aimp-kernel` (`bench.rs`) |

---

## 2. 系统拓扑与控制面 / 数据面分离

```mermaid
flowchart TB
  subgraph Compiler["编译与交互层"]
    AGY["Gemini Antigravity\n(MCP 15 工具 + SEP-1865 侧边栏)"]
    Web["三视图 Web 工作台\n团队指挥页 · 成果资产库 · 内核运维页"]
    CLI["aimp CLI\ndoctor · bench · audit · serve"]
  end

  subgraph Kernel["aimp-kernel 控制面（RBAC: Admin / Read-Only）"]
    Planner["00 总控规划器\nFullAuto / Supervised · Milestone · Follow-Up v2+"]
    Sched["DAG 调度器\n标签亲和 + 负载均衡 + 租约锁 + 故障迁移"]
    Sup["独立 TaskSupervisor\n确定性 PolicyGuard + 强模型自动审批 + HITL 队列"]
    Cron["7×24 后台 Cron 调度器\n(aimp-schedules.json)"]
    Relay["WebSocket Relay Hub\nNAT 穿透 + 实时日志 + 模型热广播"]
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
- **免重启热同步 & 真实余额监控**：支持在运维页直接热切换任意档位协议/模型/BaseURL，并通过 `KernelToNode::UpdateModelTier` 广播给所有在线节点；内置 DeepSeek `/user/balance` 与 OpenRouter `/api/v1/auth/key` 真实账户余额查询与低余额告警。

### 3.2 混合 Worker 与自动化测试门禁 (`aimp-node` + `aimp-model`)
1. **`LlmApiWorker`**：支持 2 轮 Supervisor 自动返工与升级。
2. **`AgenticCodingWorker`**：多轮工具调用自主编码（读写文件、列目录、删多余产物、跑命令），支持目录作用域防越界。
3. **`CliPtyWorker`（`portable-pty`）**：在真实 Windows ConPTY / POSIX PTY 中托管外部 Coding Agent CLI（如 **Codex CLI** / Claude Code / Gemini CLI），自动捕获审批提示并提交 Supervisor 裁决。
4. **`verify_commands` 前置测试门禁**：进入 Git Merge Gate 之前，自动在隔离 Worktree / 容器中执行验收命令（如 `cargo test`、`pytest`、`npm test`）；任一失败自动把完整 `stdout/stderr` 注入下一轮返工提示，驱动 `CodingAgent` 自愈重跑，全部通过后附带 `[verify_gate PASS]` 凭证才放行合并。

### 3.3 控制面 / 数据面分离与成果资产库 (`object_store.rs` + `engine.rs`)
- **纯 Rust 签名对象存储**：内置 RFC 2104 `HMAC-SHA256`，原生同时支持 **S3/MinIO/NAS Silo/R2 (`AWS4-HMAC-SHA256`)**、**阿里云 OSS (`OSS4-HMAC-SHA256`)**、本地/SMB 目录，以及 **`hybrid` 双写容灾模式**（任一端临时失联自动读写降级）。
- **SQLite 极致瘦身**：完成产物自动落盘对象存储，SQLite 仅存 URI 与 `<=240` 字预览；提供 `POST /api/v1/storage/migrate-db` 一键迁移历史大字段并执行 `VACUUM`。
- **成果资产库与版本对比**：`GET /api/v1/assets` 跨全历史任务图自动归一化 `v1 / v2 / v3` 版本家族；`POST /api/v1/assets/diff` 按需从 OSS 拉取双版完整成品计算精确行级 LCS Diff，并支持双沙箱 `<iframe>` 并排网页对比与 `v2+` 增量续跑（`POST /api/v1/graphs/:id/follow-up`）。

### 3.4 多角色 RBAC 鉴权与防篡改审计 (`api.rs` + `aimp-supervisor`)
- **双角色 RBAC**：
  - `auth_token`（管理员）：全部读写 API、节点接入 `/ws/node`、审批裁决、热改配置与压测。
  - `readonly_token`（只读观察者）：仅允许 `GET` 查询、`/api/v1/assets/diff` 与 `/ws/logs`，任何写操作与 `/ws/node` 严格返回 `403 Forbidden`，Web 控制台根据 `/api/v1/auth/whoami` 自动锁定只读观察者态。
- **SHA-256 哈希链**：所有调度、锁获取、监管裁决、模型调用与进程终态事件串联写入 `aimp-audit.jsonl`，可通过 `aimp audit verify` 离线校验防篡改。

### 3.5 Antigravity 原生插件与 SEP-1865 MCP App (`aimp-mcp` + `plugins/aimp/`)
- `aimp mcp serve` 暴露 **15 个标准 MCP 工具** 与 **3 个资源**（含 `ui://aimp/monitor.html`，MIME `text/html;profile=mcp-app`）。
- `aimp_open_monitor` 声明 `aux_pane`（右侧边栏）与 `global`（左侧全局栏）入口，遵循严格默认 CSP，通过 `postMessage` JSON-RPC 2.0 实时同步集群状态、任务图进度与 DeepSeek 真实余额。
