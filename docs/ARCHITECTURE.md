# AIMP (All In My Power) — 系统架构说明书

> **核心范式：Agent as Compiler, AIMP as Operating System**

AIMP 是一个用**纯 Rust** 构建的分布式多模型 AI 操作系统内核。上层规划型 Agent（如 Gemini Antigravity / Codex / Swarm）扮演「编译器」，将复杂工程目标编译为带依赖关系、模型层级、资源锁与验收标准的 **Task IR（DAG）**；AIMP 内核把多台异构机器及其上的容器（Docker / OCI、WSL2 / `wslc`、宿主机受控子进程）抽象为「进程与线程」，统一解决跨机中转、双端口分离、多用户治理、优先级与算力预留、独立存储配额、代码并发冲突与防篡改审计。

---

## 1. 传统 OS 与 AIMP 架构映射（9-Crate Workspace）

| 传统 OS 概念 | AIMP 对应抽象 | 所属 Crate |
| :--- | :--- | :--- |
| 源码 / 编译器 | 自然语言需求 / `00` 总控规划器 / 外部 Agent & Swarm | `aimp-kernel` (`planner.rs`, `swarm.rs`) / `aimp-mcp` |
| 字节码 / 指令集 | **Task IR (`TaskGraph` / `TaskUnit` / `ExecutionScope` / `WorkerLimits`)** | `aimp-proto` |
| 进程与线程 | 隔离执行实例（Docker / WSL2 / `wslc` / HostProcess） | `aimp-runtime` |
| 多用户权限与组 | **RBAC 认证、Supervisor 目录、用户组与权限模板** | `aimp-kernel` (`auth.rs`, `auth/directory.rs`, `auth/groups.rs`) |
| 异构 CPU 调度 | **优先级分层 + 同级公平轮转 + 二分图预留保护 + 标签亲和 + 断线迁移** | `aimp-kernel` (`engine.rs`, `engine/reservations.rs`, `engine/quota.rs`), `aimp-model` |
| 虚拟内存 / 文件锁 | **Git Worktree 写隔离** + **分布式 TTL 租约锁** + **跨节点工作区同步** | `aimp-workspace`, `aimp-kernel` (`engine/workspace_sync.rs`), `aimp-node` |
| 控制面 / 数据面 | **SQLite WAL** + **用户隔离对象存储（`users/<id>/` + 对账清理 + 加密热快照备份）** | `aimp-kernel` (`store.rs`, `object_store.rs`, `artifacts.rs`, `engine/governance.rs`, `engine/reconcile.rs`, `engine/backup.rs`, `engine/vault.rs`) |
| 节点运维与可观测 | **部署向导 + 托管版本升级 + 节点注册表 + 集群监控 + 用户资源看板 + Cron/Webhook** | `aimp-kernel` (`engine/deploy_wizard.rs`, `engine/operations.rs`, `engine/fleet.rs`, `engine/monitor.rs`, `scheduler.rs`, `notifier.rs`), `aimp-cli` (`managed.rs`) |
| 安全监护 / 审计中心 | **PolicyGuard + 强模型监管 + SHA-256 防篡改审计中心与资源账单** | `aimp-supervisor`, `aimp-kernel` (`api.rs`, `engine/governance.rs`) |
| 系统诊断与灾备 | **`aimp doctor` 体检** + **`aimp bench` 压测** + **`aimp backup` 加密备份恢复** + **`aimp node managed`** | `aimp-cli` (`main.rs`, `managed.rs`), `aimp-kernel` (`bench.rs`, `engine/backup.rs`, `engine/vault.rs`) |

---

## 2. 系统拓扑与控制面 / 数据面分离

```mermaid
flowchart TB
  subgraph Compiler["编译与交互层"]
    AGY["Gemini Antigravity\n插件 v0.2 · 17 MCP 工具 · 3-Tab 侧边栏"]
    Web["React 18 + TS + Tailwind v4 11 页管理台\n指挥 · 任务 · 产物 · 资源 · 监控 · 用户组 · 模型 · 节点/升级 · 定时 · 存储/备份 · 审计"]
    CLI["aimp CLI\nkernel serve (--ws-bind) · node join/managed · backup (keygen/encrypt) · doctor · bench"]
  end

  subgraph Kernel["aimp-kernel 控制面（支持 Web :7070 / WS :7071 双端口分离）"]
    Auth["AuthPolicy（双端口共享）\nAdmin · Read-Only · Supervisor · 用户组模板 · 独立节点凭据"]
    Planner["00 总控规划器\nFullAuto / Supervised · Milestone · Follow-Up v2+"]
    Sched["优先级 + 预留调度器\n优先级分桶 · 二分图预留 · 租约锁 · 跨机迁移围栏 · 升级排空"]
    Sup["独立 TaskSupervisor\n确定性 PolicyGuard + 强模型自动审批 + HITL 队列"]
    Ops["集群运维与灾备引擎\n部署向导 · 托管升级策略 · 15m NAS 对账 · AES-256-GCM 定时备份轮换 · 监控告警"]
    Cron["7×24 Cron & 恢复调度器\n(aimp-schedules.json + PausedQuota 唤醒 + 定时加密备份)"]
    Relay["WebSocket Relay Hub\n/ws/node + /ws/logs（可独立绑定 ws_bind）"]
  end

  subgraph Data["存储、审计与通知"]
    SQLite[("SQLite WAL\n状态机 · 账号/组目录 · 节点表 · 成本与许可账本")]
    OSS[("ObjectStore 数据面\nusers/<id>/deliverables & workspaces · 硬配额 · 一键清理")]
    Audit[("系统管理审计中心\nSHA-256 哈希链 · 5 维分类查询 · 用户资源账单")]
    Hook["Webhook / IM 通知\n飞书 · 钉钉 · 企微 · Discord · Telegram"]
  end

  subgraph Nodes["分布式计算节点池（反向 WS 穿透 NAT）"]
    N1["主力机 / macOS Node\nHost (Codex CLI / Worktree)"]
    N2["Windows + WSL2 Node\n隔离沙箱 · DeepSeek Harness"]
    N3["Linux / 群晖 Docker 池\n每容器独立身份 · 标签亲和"]
  end

  AGY & Web & CLI --> Auth --> Planner & Sched & Ops
  Sched --> Sup & Cron & Relay
  Kernel --> SQLite & OSS & Audit & Hook
  Relay <--> N1 & N2 & N3
```

---

## 3. 核心机制说明

### 3.1 Web 端口与 WS 端口分离 (`api.rs` + `engine.rs` + `aimp-cli`)
- **单端口兼容与双端口解耦**：
  - 未配置 `ws_bind` 时，`try_build_router_with_rbac` 在同一监听端口提供全部 HTTP 与 WebSocket 路由；
  - 配置 `[kernel].ws_bind`、`AIMP_WS_BIND` 或 `--ws-bind` 后，`try_build_split_routers_with_rbac` 构建两个共享同一份 `Arc<AuthPolicy>` 的独立路由器：
    - **Web 端口（`bind`）**：仅提供 Web 控制台 `/`、`/health` 与 `/api/v1/*`，请求 `/ws/node` 或 `/ws/logs` 返回 `404`；
    - **WS 端口（`ws_bind`）**：仅提供 `/ws/node`、`/ws/logs` 与 `/health`，请求 `/api/v1/*` 返回 `404`。
- **同域 Cookie 共享与前端自动发现**：浏览器在同一主机名下访问 `http://host:7070` 登录获得的 `aimp_session` Cookie 自动携带至 `ws://host:7071/ws/logs`；`/api/v1/auth/status`、`/api/v1/overview` 与 `/api/v1/nodes/join-command` 返回 `ws_port` / `ws_separated`，前端日志流、节点接入示例和 `--with-local-node` 均自动指向独立 WS 端口。

### 3.2 强弱模型协同、截断自愈与热路由 (`aimp-model`)
- **四档路由与自动升级**：支持 `Supervisor` / `Weak` / `Medium` / `Strong` 独立配置与主备容灾链；弱模型输出未通过校验或监管者裁决 `Escalate` 时自动携诊断升档重试。
- **推理模型与截断续写**：针对推理模型（如 `deepseek-reasoner`）自动放宽 `max_tokens` 至 `32_768`；检测到 `finish_reason == "length"` 自动触发最多 **3 跳无缝续写**，受 `max_tokens_budget` 保护。
- **按授权同步与真实余额探针**：Web 端支持 8 厂商一键预设、在线测速与可选原地回写 `aimp.toml`（`std::fs::write` 兼容 Docker 单文件挂载）；通过 `KernelToNode::UpdateModelTier` 仅向持有专属凭据且获该主档位授权的节点同步密钥。

### 3.3 混合 Worker、测试门禁与两级额度自愈 (`aimp-node`)
1. **`LlmApiWorker` / `AgenticCodingWorker` / `CliPtyWorker`**：分别覆盖纯推理、多轮工具循环编码与真实 ConPTY/PTY 托管外部 CLI（Codex / Claude Code / Gemini CLI）。
2. **`verify_commands` 自动测试门禁**：合并前在隔离 Worktree / 容器中运行验收命令，失败自动把 `stdout/stderr` 注入返工提示，通过并附带 `[verify_gate PASS]` 才放行合并。
3. **两级额度防线**：
   - **一级（CLI 原地交棒）**：`CliPtyWorker` 清洗 ANSI 后命中配额上限关键词时，保留当前 Git Worktree 半成品原地切换为 `AgenticCodingWorker`（DeepSeek / Ollama）续跑。
   - **二级（`PausedQuota` 休眠与复活）**：全线耗尽时转入持久化 `PausedQuota`，立即释放租约与容器并推送 Webhook；15s 调度器与 60s 余额探针在恢复后自动原地唤醒。

### 3.4 多用户权限、用户组模板与优先级预留调度 (`auth/` + `engine/quota.rs` + `engine.rs`)
- **四角色 RBAC 与目录合并**：支持 `Admin`、`ReadOnly`、`Supervisor`、`Node` 四类身份；`auth/directory.rs` 将 TOML 配置与 SQLite `meta.supervisor_directory_v1` 合并管理，随机生成 `HttpOnly` 会话并按账号 `generation` 实现修改权限即时踢下线。
- **用户组与权限模板 (`auth/groups.rs`)**：模板组持久化于 SQLite `meta.supervisor_groups_v1`，支持内置 3 套推荐模板、自定义 CRUD、修改时一键同步全部成员，以及多选用户批量套用模板与批量启停（`/api/v1/admin/groups`）。
- **优先级与按节点能力预留**：
  - `SupervisorLimits` 支持 `priority`（`-100..=100`）、`reserved_slots`、`reserved_docker_cpu_millis` 与 `reserved_docker_memory_mb`。
  - `schedule_ready_tasks` 按有效优先级分桶（高优优先派发；同级内保留 `cursor` 轮转公平队列，系统任务默认 `0` 级，同样遵守预留）。
  - `engine/reservations.rs` 为账号与可用节点建立二分图。派发前后分别计算可分配的预留槽位、Docker CPU 和内存，抵扣提交者本次使用的预留。重叠授权范围共享同一份节点容量。三个维度独立核算，具体任务还要满足自身标签及运行时条件。
- **节点运维与 Worker 限额 (`engine/fleet.rs` + `aimp-proto/src/resources.rs`)**：节点凭据与维护状态（`active` / `maintenance` / `disabled`）按节点名持久化于 `meta.node_registry_v1`，调度锁下复核凭据版本；受限 Worker 的 Docker 预留与 60s 滑动窗口模型许可（`worker_permits`）跨节点跨重启生效。

### 3.5 控制面 / 数据面分离、用户独立 NAS 存储配额与跨节点工作区 (`object_store.rs` + `workspace_sync.rs` + `governance.rs`)
- **用户级命名空间隔离**：
  - Supervisor 交付物与真实文件归档至 `users/<user_id>/deliverables/<graph>_<title>/...`；
  - 跨节点同步工作区快照归档至 `users/<user_id>/workspaces/v1/<blob_id>.json`（兼容读取历史 `_aimp_workspaces/v1/` 路径）；
  - 系统/管理员任务保留原有根前缀路径，向后完全兼容。
- **NAS 容量双层硬限额与清理**：
  - `AccountQuota` 与 `UserStorageUsage` 按记录计量交付物与去重快照。新写入会计入 HTML、ZIP 和快照 JSON。旧记录保留原计量值。
  - 配置 `max_storage_bytes` 后，同时在**任务准入层**（`QuotaExceeded("max_storage_bytes")`）与**对象存储写入前**实施硬拦截，超限时写入 `StorageQuotaExceeded` 审计事件；
  - 通过 `GET /api/v1/storage/users` 查看各用户空间水位，`POST /api/v1/storage/users/:user_id/purge` 先确认对象删除，再事务提交进程记录与 `UserStoragePurged` 事件。失败对象保留引用以便重试。网络等待期间不占用调度锁。
- **通用多文件采集与纯 Rust ZIP**：NodeAgent 在回收容器/Worktree 前采集新增/修改真实文件（过滤 `.git`、`target`、`node_modules`、密钥等），Kernel 用纯 Rust PKZIP 2.0 Store（IEEE CRC-32 + UTF-8 Flag `0x0800`）打包 `_bundle.zip` 并提供单文件/整图下载与 `v1 vs v2` LCS Diff。

### 3.6 系统管理审计中心与防篡改哈希链 (`aimp-supervisor` + `engine/governance.rs`)
- 账号与模板变更、节点策略、手动存储清理将管理事件与状态一起提交到 SQLite。`governance_outbox` 在写入 JSONL 后确认，重复投递按含唯一版本号或操作 ID 的事件去重。账本写入失败时管理台提示待补记。权限事件包含授权前后值，不含签发令牌或其摘要。
- **全覆盖治理事件**：所有账号变更、用户组模板变更（`PermissionGroupChanged`）、系统热配置（`ConfigChanged`）、节点策略与离线（`NodePolicyChanged` / `NodeOffline`）、模型调用与升档、存储超限/清理/对账（`StorageQuotaExceeded` / `UserStoragePurged` / `StorageReconciled`）、控制面备份（`ControlPlaneBackupCreated`）及任务调度事件均串联写入 `aimp-audit.jsonl` 的 SHA-256 哈希链。
- **结构化查询与资源账单**：
  - `GET /api/v1/audit` 支持按 `category`（`permissions` / `nodes` / `resources` / `storage` / `tasks`）、`actor`、`user_id`、`kind`、`since`、`until`、`q`、`limit` 组合过滤；
  - `GET /api/v1/audit/summary` 返回哈希链完整性状态、5 维分类计数、近期关键治理变更及按用户聚合的月度 Token / 费用 / 调用次数 / NAS 空间消耗账单；前端审计中心支持一键导出 CSV 与 JSON。

### 3.7 Antigravity 原生插件 v0.2 与 SEP-1865 三页签侧边栏 (`aimp-mcp` + `plugins/aimp/`)
- `aimp mcp serve` 使用显式 `--auth-token`、`--config` + `--supervisor` 或 `AIMP_SUPERVISOR_TOKEN` 鉴权，绝不隐式提权。
- 暴露 **17 个标准 MCP 工具**（含 `aimp_whoami`、`aimp_resume_paused_quota` 等）与 **3 个资源**（含 `ui://aimp/monitor.html`，MIME `text/html;profile=mcp-app`，`hideFloatingComposer: true`），在 Antigravity 侧边栏提供 `集群总览` / `审批与休眠` / `快捷下发` 3 页签交互与一键唤起 Web 工作台。

### 3.8 集群运维、灾备恢复与可观测性 (`deploy_wizard.rs` + `reconcile.rs` + `backup.rs` + `monitor.rs`)
- **集群部署向导 (`engine/deploy_wizard.rs`)**：提供 `GET /api/v1/cluster/deploy-wizard/presets` 与 `POST /api/v1/cluster/deploy-wizard`，内置 5 套异构机器预设（`win_main`、`macos`、`linux_docker_pool`、`win_wsl`、`pi_synology_kernel`），自动感知 `ws_bind` 独立端口并输出带占位符的 `aimp-worker.toml` / `docker-compose.yml`、各平台启动命令与检查清单（全程零真实密钥）。
- **跨机断线迁移与旧代次围栏 (`failover_tests.rs`)**：节点失联时自动排除 `maintenance` / `disabled` 节点，将进程重排到健康节点并从对象存储恢复同账号受管工作区（核验 SHA-256）；断线节点重连后携带旧会话代次的结果更新会被内核围栏拦截，防止覆盖已迁移进程或新工作区。
- **NAS 自动对账**每 15 分钟只读扫描。`object_store.rs` 解析并校验完整的分页列表，Hybrid 要求两侧成功。`engine/reconcile.rs` 在维护锁内重新核对最新预览，仅删除已确认、无引用且归属明确的用户对象。监控摘要只返回计数。
- **控制面备份**使用 SQLite `VACUUM INTO`。已鉴权管理员可在线创建，CLI 创建和恢复使用 `.aimp-lock` 独占锁。`engine/backup.rs` 核对 ZIP 目录及 CRC、完整文件清单、SHA-256、数据库完整性和记录数、审计链及链头；恢复先暂存，覆盖时保留 `*.pre-restore.*` 现场并在失败时尝试回滚。明文 `.zip` 不含外部数据亦不加密，生产环境应启用 3.9 节所述的 AES-256-GCM `.aimpbak` 加密归档。
- **集群监控聚合与分级告警 (`engine/monitor.rs`)**：`GET /api/v1/monitor/summary` 一次性汇总全局健康度（`healthy` / `degraded` / `critical`）、全集群节点遥测矩阵、按用户聚合的并发/月度/NAS 资源水位、最近一次对账/备份状态，以及按严重级别排序的异常告警流（离线节点、高 CPU/内存负载、账号配额或 NAS 容量超限、`PausedQuota` 休眠、待审批/断线审批、审计链异常、存储对账失败或漂移、自动加密备份失败、上游模型低余额/欠费）。

### 3.9 托管 Worker 升级、定时加密备份与用户资源计量 (`operations.rs` + `vault.rs` + `managed.rs` + `governance.rs`)
- **策略持久化与事务审计 (`engine/operations.rs`)**：将目标 Worker 版本、定时备份周期（1–720 小时）、保留份数（1–365）与自动备份轮换历史持久化到 SQLite `meta.operations_v1`，变更带乐观锁 `revision` 并与管理审计待写事件（`ConfigChanged`）同事务提交。`/api/v1/admin/operations` 与 `/api/v1/admin/backups/run` 仅面向已启用鉴权的管理员。
- **Ed25519 签名托管安装与排空切换 (`aimp-cli/src/managed.rs`)**：发布机离线生成 Ed25519 密钥对（`aimp node keygen`）并签发平台二进制与 `worker.sig`（签名绑定 `aimp-worker-v1` + 平台 + 正式三段版本号 + 二进制 SHA-256）；Worker 端本地启动器（`aimp node managed`）仅信任本地固定公钥，每 15 秒携带独立节点令牌与托管会话 ID 轮询 `POST /api/v1/worker/update`。候选新版本通过签名、平台及 `--version` 自检后，内核为该会话设置最长 90 秒的升级排空窗口（`upgrade_until`），调度器与预留计算均排除排空中会话，待在途进程与审批归零后放行切换；若新进程未完成注册即退出，启动器自动回退上一版本。控制面绝不接受远程脚本、可执行路径或签名私钥。
- **AES-256-GCM 加密封装与安全轮换 (`engine/vault.rs` + `engine/operations.rs`)**：通过 `ring` 将归档封装为 `AIMPBK01` 认证头（AAD）+ 96-bit 随机 nonce + AES-256-GCM 密文（`.aimpbak`），解密验证通过后才解包校验。256-bit 密钥仅从控制面环境 `AIMP_BACKUP_KEY_FILE` 或 `AIMP_BACKUP_KEY` 读取，不写入 SQLite、API 或审计链。后台调度器每 15 秒检查到期时间（失败后 5 分钟退避重试），自动备份强制加密，新密文读回验签后仅轮换本控制面登记且同密钥可解的本地历史自动副本，不误删手动备份、陌生文件、损坏副本或远端 NAS 对象。
- **Supervisor 用户资源看板 (`engine/governance.rs` + `ResourcesPage.tsx`)**：`GET /api/v1/resources/users` 与审计中心共用同一套 `UserResourceConsumption` 聚合逻辑，输出各用户实时槽位/预留、占用节点数、排队/待批/休眠数、Docker 已分配额度、交付物与工作区存储字节，以及 UTC 当月模型调用、输入/输出 Token、估算费用与完成/失败/终止任务数；鉴权层对 Supervisor 强制按当前账号作用域过滤，管理员与只读观察者可查看全局。
