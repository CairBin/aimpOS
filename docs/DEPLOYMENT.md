# AIMP 多机与容器部署实战手册（v0.1.0）

本手册指导你把 AIMP 从 GitHub 拉取并部署到 **主控机 + 多台物理机 / WSL2 / 局域网 NAS Docker / 云主机**，同时配置 **RBAC 多角色鉴权、NAS Silo / OSS 对象存储、7×24 定时自治与 Webhook 通知**。

---

## 1. 部署拓扑总览

- **1 台主控机（Kernel）**：运行 `aimp kernel serve`，负责 DAG 调度、SQLite 状态机、Web 工作台、Silo/OSS 归档与监管审计，监听 `0.0.0.0:7070`。
- **N 台计算节点（Node）**：运行 `aimp node join`，通过 **反向 WebSocket（`ws://<Kernel_IP>:7070/ws/node`）** 主动连回主控机。**子节点无需公网 IP，无需配置入站端口映射。**

### 1.1 各类计算节点的区别与 Docker 的两种用法

**所有计算节点运行的都是同一个 `aimp node join` 程序，没有主次等级之分**；区别仅在于它们各自所处的隔离环境、硬件能力、代码同步方式与 `--label` 标签：

| 节点类型 | 隔离强度 | 代码同步方式 | 最适合承担的任务 |
| :--- | :--- | :--- | :--- |
| **主力机 Host 节点**（含 `--with-local-node`） | 较弱（靠目录边界 + 监管者 + Worktree） | 本地 `git worktree` 零拷贝（最快） | 调用本机已装的 **Codex CLI**、IDE 工具链与本地项目直接开发 |
| **WSL2 节点** | 中（独立 Linux 内核 + `ulimit` 内存限额，温启动 ~330ms） | 本地挂载目录或独立克隆 | Linux 工具链构建、Python/Rust 测试、防污染 Windows 宿主机 |
| **Docker 容器节点** | **最强**（独立文件系统 + CPU/内存/GPU 硬配额） | 挂载 Worktree 或远程 `repo_url` 克隆 | 固定镜像环境（`rust:1.85`/`node:22`/`python:3.12`）、隔离压测、NAS 并发扩容 |
| **局域网 NAS / 云主机远程节点** | 物理级隔离（独立机器） | 克隆 `repo_url` → WS Relay 回传 `git diff` Patch 合流 | 7×24 夜跑 Cron、独立 GPU 跑本地 Ollama、海外机直连外网依赖 |

> **Docker 的两种对等用法（和 WSL2 一样灵活）**：
> 1. **宿主机托管模式**：在装有 Docker 的机器上跑 `aimp node join --runtime docker,host`，每个 `runtime_kind: "docker"` 任务自动 `docker run` 现拉现跑，完工即毁（适合按任务切不同镜像）。
> 2. **容器常驻节点模式（推荐用于 NAS）**：直接用仓库里的 `docker-compose.yml` 把 `aimp node join --runtime host` 跑进常驻容器内部——**零冷启动、无需 Docker 套娃**，容器本身就提供独立环境与 CPU/内存上限。

> **关于模型协同与容器部署的关系**：如果你只想先在一台电脑上跑「Gemini 指挥 + Codex 写核心 + DeepSeek 并发写测试」，**无需安装 Docker 或部署多台机器**，直接单机 `Host` 模式即可上手；后续需要更强隔离或借用 NAS/闲置机算力时，再按本文第 3 节随时把新节点加入同一个集群。

---

## 2. 主控机（Kernel）部署步骤

### 2.1 一键编译安装
```powershell
# Windows (PowerShell)
git clone <你的 GitHub 仓库地址> all_in_my_power
cd all_in_my_power
.\scripts\install.ps1 -AddToPath
```
```bash
# Linux / macOS / WSL2
git clone <你的 GitHub 仓库地址> all_in_my_power
cd all_in_my_power
chmod +x ./scripts/install.sh && ./scripts/install.sh
```

### 2.2 填写主控机 `aimp.toml`（已被 `.gitignore` 忽略，绝不提交到 Git）

先明确 `aimp.toml` 中 **4 类密钥各自的作用**（与 Antigravity 登录账号、Codex CLI 订阅账号完全独立）：
- **`[supervisor]` 密钥**：给 AIMP 的 `00` 总控规划器、`v2` 迭代规划、**自动审批监管者（替你审核 Codex 弹窗与代码合并）** 以及实时余额查询使用；
- **`[models.weak / medium / strong]` 密钥**：给 AIMP 内置的并发 AI 工人（如 DeepSeek `CodingAgent` / `LlmApi`）使用；与 `[supervisor]` 同厂商同 BaseURL 时自动继承，不必重复填写；
- **`[storage]` 密钥**：给局域网 NAS Silo / MinIO / 阿里云 OSS 做签名读写使用，用于大体积成品落盘与资产库 Diff；
- **`[kernel]` `auth_token` / `readonly_token` 与 `[notifications]` `webhook_url`（可选）**：分别用于多机集群全局角色鉴权（Supervisor 与节点的独立配置见第 5 节）与飞书/钉钉/企微推送通知。

基于 [aimp.example.toml](../aimp.example.toml) 编辑 `aimp.toml`：

```toml
[kernel]
bind = "0.0.0.0:7070"                    # 必须监听 0.0.0.0 才能接受其他机器连接
db = "aimp-state.db"
audit = "aimp-audit.jsonl"
# 下方环境变量由 Kernel 进程读取，账号配置见第 5 节
admin_password_env = "AIMP_ADMIN_PASSWORD"
node_token_env = "AIMP_NODE_TOKEN"
# readonly_token_env = "AIMP_READONLY_TOKEN"

[supervisor]
# 推荐：有独立 Gemini API Key 且需要关电脑 7×24 后台监工时，可改为：
# provider = "gemini"
# model = "gemini-2.5-pro"
# api_key_env = "GEMINI_API_KEY"
# 若复用 Antigravity (Gemini) 做总监工 + DeepSeek 做毫秒级一线值班（详见 AGENT_HARNESS.md §1.2）：
provider = "openai_compat"
model = "deepseek-chat"
base_url = "https://api.deepseek.com/v1"
api_key = "sk-你的DeepSeek密钥"

[models.weak]
provider = "openai_compat"
model = "deepseek-chat"
base_url = "https://api.deepseek.com/v1"
max_rpm = 120

[models.medium]
provider = "openai_compat"
model = "deepseek-chat"
base_url = "https://api.deepseek.com/v1"
max_rpm = 60

[models.strong]
provider = "openai_compat"
model = "deepseek-reasoner"
base_url = "https://api.deepseek.com/v1"
max_rpm = 30

[node]
name = "main-pc"
runtimes = ["host_process", "wsl", "docker", "mock"]
max_processes = 8
[node.labels]
role = "primary"
```

> **提示**：当 `[models.*]` 与 `[supervisor]` 共用相同的 `provider` 和 `base_url` 时，会自动继承 `[supervisor]` 的 `api_key`，无需重复粘贴 4 遍。

### 2.3 配置对象存储（NAS Silo / MinIO / 阿里云 OSS / Hybrid）
在 `aimp.toml` 中追加 `[storage]`（控制面 SQLite 瘦身，所有完整交付物自动存对象存储）：

```toml
# 示例 A：局域网 NAS Silo / MinIO（S3 v4 + Path-Style）
[storage]
backend = "oss"                          # 也可设为 "hybrid" 同时双写本地/SMB容灾
local_dir = "deliverables"
inline_preview_chars = 240
endpoint = "http://192.168.x.x:9000"     # 替换为你的 NAS Silo / MinIO 地址
bucket = "testaimp"
region = "us-east-1"
prefix = "aimp/deliverables"
access_key_id = "你的AccessKey"
access_key_secret = "你的SecretKey"
auth_scheme = "s3_v4"
path_style = true

# 示例 B：阿里云 OSS（OSS v4 + Virtual-Hosted）
# [storage]
# backend = "oss"
# endpoint = "https://oss-cn-hangzhou.aliyuncs.com"
# bucket = "your-bucket"
# region = "cn-hangzhou"
# prefix = "aimp/deliverables"
# access_key_id_env = "AIMP_OSS_ACCESS_KEY_ID"
# access_key_secret_env = "AIMP_OSS_ACCESS_KEY_SECRET"
# auth_scheme = "oss_v4"
# path_style = false
```

### 2.4 防火墙放行与启动主控机
Windows 管理员 PowerShell 放行局域网 `7070` 端口（只需执行一次）：
```powershell
New-NetFirewallRule -DisplayName "AIMP Kernel 7070" -Direction Inbound -Protocol TCP -LocalPort 7070 -Action Allow
```
体检并启动：
```powershell
aimp doctor --config aimp.toml
aimp kernel serve --config aimp.toml --bind 0.0.0.0:7070 --with-local-node
```
打开 `http://127.0.0.1:7070/` → `内核运维页` → 点击 **「一键加入子节点命令」**，即可直接复制当前局域网接入命令。

---

## 3. 多机与容器计算节点（Node）部署方式

> 节点机器只需要模型配置和独立的 `AIMP_NODE_TOKEN`，不要复制控制面的配置文件、OSS 凭据或管理员口令。下文命令假设已在节点进程环境中设置该变量。

### 方式 A：局域网 Windows / Linux / macOS 物理机
```bash
git clone <你的 GitHub 仓库地址> all_in_my_power
cd all_in_my_power
./scripts/install.sh   # Windows 用 .\scripts\install.ps1

# 加入集群（按机器特长打 --label 标签）
aimp node join --config aimp.toml \
  --kernel ws://<主控机局域网IP>:7070/ws/node \
  --name gpu-workstation \
  --runtime host,docker \
  --label gpu=rtx --label role=heavy
```

### 方式 B：Windows 本机或远程机的 WSL2 节点
- **Windows 侧托管 WSL2**：
  ```powershell
  aimp node join --config aimp.toml \
    --kernel ws://<主控机IP>:7070/ws/node \
    --name wsl-sandbox \
    --runtime wsl,host \
    --label env=wsl
  ```
- **或直接在 WSL2 内部跑原生 Linux 节点**：在 Ubuntu 里执行 `./scripts/install.sh` 后运行 `aimp node join --kernel ws://<Windows宿主机IP>:7070/ws/node --runtime host --label env=linux`。

### 方式 C：局域网 NAS / Linux 服务器用 Docker Compose 一键拉起多容器集群（推荐！）
仓库根目录已内置 [Dockerfile](../Dockerfile) 与 [docker-compose.yml](../docker-compose.yml)：

1. 在 Linux Worker 主机上准备只含 `[models]` 的 `aimp-worker.toml`，可用 `AIMP_WORKER_CONFIG` 指定其他路径。通过环境变量或本机未入库的 `.env` 提供 `AIMP_NODE_TOKEN` 和各模型的密钥。
2. 一行命令横向拉起 **4 个独立资源配额（每容器 2 核 / 2GB）的常驻 Worker 容器** 连回你的主控机：
   ```bash
   KERNEL_WS_URL="ws://<主控机局域网IP>:7070/ws/node" \
   WORKER_ROLE="nas" \
   docker compose up -d --build --scale worker=4 worker
   ```
3. 如果想把 **Kernel 主控面本身也部署在 NAS 上** 7×24 常驻开机：
   ```bash
   docker compose --profile kernel up -d --build kernel
   ```

### 方式 D：跨公网 / 云服务器（VPS / 算力平台）
- **最推荐（零暴露公网端口）**：在主控机与云主机安装 **Tailscale / ZeroTier**，云主机节点直接连接主控机的虚拟内网 IP（`ws://100.x.x.x:7070/ws/node`）。
- **域名反代**：用 Caddy / Nginx / Cloudflare Tunnel 反代 `7070` 为 `wss://aimp.example.com/ws/node`，务必开启 `auth_token`。

---

## 4. 7×24 定时自治与 Webhook / IM 通知

支持在 `aimp.toml` 配置，也可直接在 Web 控制台 `内核运维页` 免重启热配置并测试：
```toml
[notifications]
enabled = true
provider = "feishu"          # "feishu" | "dingtalk" | "wecom" | "discord" | "telegram" | "generic"
webhook_url_env = "AIMP_WEBHOOK_URL"
notify_on_complete = true
notify_on_failure = true
notify_on_approval = true
notify_on_low_balance = true
```

---

## 5. 为每个外部 Supervisor 分配独立账号

每个 Antigravity、Codex 等上层指挥端使用一个固定的账号 ID 和独立随机口令。重连、换机器或轮换口令时保持 ID 不变。同一个 ID 的所有客户端共享任务，不能将退役 ID 分配给其他人。内核自动规划和审校使用的 `[supervisor]` 仍是模型配置。

### 控制面配置

将下列设置合入控制面的 `aimp.toml`，已有 `[kernel]` 时不要重复声明。把实际口令分别注入 Kernel 环境。Compose 透传下列变量，新增账号时也要把它对应的环境变量加到 kernel 服务。不要将真实口令写进 Git 或插件 JSON。

```toml
[kernel]
bind = "0.0.0.0:7070"
admin_password_env = "AIMP_ADMIN_PASSWORD"
node_token_env = "AIMP_NODE_TOKEN"
# readonly_token_env = "AIMP_READONLY_TOKEN"

[[kernel.supervisors]]
id = "gemini-win"
token_env = "AIMP_SUP_GEMINI"
allow_execution = false
# 以下限额仅为示例，去掉 limits 即可使用默认的无限额配置
limits = { max_concurrent = 2, monthly_tokens = 5000000, monthly_cost_usd = 15.0, max_output_bytes = 1073741824 }

[[kernel.supervisors]]
id = "codex-mac"
token_env = "AIMP_SUP_CODEX"
allow_execution = false
```

账号 ID 为 1 到 64 个英文字母、数字、点、短横线或下划线。Supervisor 和节点口令用独立的高熵可见 ASCII 字符串。已声明的 Supervisor 或节点凭据缺失、账号重名或口令重复会阻止启动。更改账号或轮换口令后重新启动 Kernel，Compose 环境变化需要重建容器。已有任务保留原归属，删除账号不会终止在途任务。

| 身份 | 能力与边界 |
|---|---|
| 管理员 | 全局任务、模型、存储、定时任务、通知、节点与压测配置。旧任务和系统定时任务归系统管理 |
| Supervisor | 提交、查询、审批、迭代、停止和唤醒自己的任务。只能访问自己的日志、资产、用量、审计记录及资源锁。可了解共享节点状态 |
| 全局只读观察者 | 可查看所有用户的数据、下载产物和比较版本。不要将此口令当成普通用户账号 |
| 计算节点 | 指定 `node_token_env` 后只有节点口令能接入 `/ws/node`，不能登录 Web 或访问任务 API。未设置时兼容旧管理员 Bearer 接入 |

默认只允许模型任务。只有完全可信的指挥端才能设置 `allow_execution = true`，该权限可运行 Shell、CLI、CodingAgent、Git 工作树、挂载目录与验证命令。它能接触执行用户可访问的宿主机文件和进程环境。需要运行不受信任代码时应另建隔离执行环境。节点也属于受信任基础设施，能接收调度给它的内容和热更新的模型密钥。

### 按账号分配计算资源

调度器在各个 Supervisor 和系统队列之间轮转。每轮每个账号最多成功派发一个进程，同一账号的多个客户端、多个任务图共享队列。账号内优先派发较早提交的就绪进程。缺少匹配节点、依赖尚未完成或租约被占用的进程可以暂时跳过。只有一个账号有可运行的任务时，它可以连续获得空位。新接入的账号从下一个可用空位参与轮转，运行中的任务不会被抢占。公平性按派发机会计算，长任务和短任务各占一次机会。

在对应的 `[[kernel.supervisors]]` 内添加 `limits`。以下四项均可单独省略，省略表示不限制。数值为 0 表示该项没有可用额度。配置修改后需重启 Kernel。

| 字段 | 统计范围 | 达到上限后的行为 |
|---|---|---|
| `max_concurrent` | 全集群的已派发、运行、迁移和等待审批进程 | 新任务可以提交，释放槽位后按轮次派发 |
| `monthly_tokens` | UTC 自然月内上报的输入和输出 Token 之和 | 暂停后续派发，月初自动重新检查 |
| `monthly_cost_usd` | UTC 自然月按内置模型单价估算的费用，单位为美元 | 同上，值必须有限且非负 |
| `max_output_bytes` | 历史结果正文 UTF-8 字节数和交付文件清单的字节数之和，含归档任务 | 暂停后续派发，需提高或取消容量限制 |

Token、费用和容量按已入账数据控制新工作。达到其中任一上限后，新提交和新规划返回 HTTP 429，响应的 `blocked_by` 指明字段。之前提交的进程保留在队列里。已开始的规划、执行和审校可以继续消耗额度，实际用量可能超出设定值。模型调用未上报的用量和外部 CLI 订阅费用无法计入。容量统计不重复计算预览、压缩包和提取的 HTML，也不包含数据库、日志和备份。NAS 物理空间仍需由存储端管理。

上游模型限流产生的 `PausedQuota` 会释放并发槽位。手动唤醒和自动重试都需要重新通过账号配额检查。停用账号后，该账号的待派发进程保留，恢复同一 ID 后可以继续。取消代码执行权限也会阻止重启后派发旧的代码任务。审批队列和里程碑编排仍有下文说明的重启限制。

首次启动新版时 SQLite 自动升级到 v4。已有用量按当时任务图的所有者回填。历史记录缺少可关联任务图时只计入全局统计。新记录会直接保存账号 ID，包括只预览的规划、规划回退和里程碑规划。升级前建议备份数据库。

在 Web 的计算节点页查看账号资源用量，或读取 `aimp_whoami` 的 `quota` 和 `GET /api/v1/overview` 的 `account_quotas`。普通 Supervisor 只能看自己的配额。管理员和全局只读观察者能查看所有账号。等待数量包含尚未满足依赖的进程。

### 接入与验收

1. 树莓派或群晖只启动 `kernel` 服务，持久化 SQLite、审计文件和配置。NAS 的 `testaimp/aimp/deliverables` 凭据只提供给控制面。未配置任何身份时 CLI 仅允许回环监听。跨机器传输请使用受保护的网络或 HTTPS/WSS 反代。
2. Windows 主力机给 Antigravity 进程设置 `AIMP_SUPERVISOR_TOKEN`，值与 Kernel 的 `AIMP_SUP_GEMINI` 一致。macOS 上的另一个指挥端使用 `AIMP_SUP_CODEX` 对应的值。将插件中的 `--kernel` 指向实际内核地址。仅作为计算节点的客户端不需要 Supervisor 口令。
3. MCP 解析顺序为显式 `--auth-token`、显式 `--config <文件> --supervisor <id>` 指定的环境变量、未传配置文件时的 `AIMP_SUPERVISOR_TOKEN`。配置文件只有一个账号时可以省略 `--supervisor`。不再从父目录、`AIMP_ADMIN_PASSWORD` 或 `AIMP_AUTH_TOKEN` 自动取管理员口令。
4. 各客户端调用 `aimp_whoami` 或 `GET /api/v1/auth/whoami` 核对 `user_id`、`role`、`can_execute`，再各自下发一个任务。用另一个账号读取图或下载 ZIP 应得 404，修改全局配置应得 403。管理员可以按账号查找两组任务。Web 使用同一口令登录，随机会话最长 7 天，退出或重启后失效，URL 查询参数不再接受口令。
5. 四台计算主机分别设置 `AIMP_NODE_TOKEN`。Windows 第二台可用 `--runtime host,wsl`，也支持重复传入 `--runtime`。Linux 运行四个 Worker 时使用单独的 `aimp-worker.toml`。请先用普通模型任务验证链路，再对可信指挥端开放代码执行。

任务所有权由内核在认证后写入 SQLite，提交方提供的 `owner_id` 会被覆盖。审计按账号过滤后存在序号间隔，由 Kernel 校验全链。历史数据没有所有者时仅全局角色可见。归档标记随 SQLite 恢复。未完成的里程碑编排和审批队列仍在内存中，重启前请先确认这些任务的状态。

---

## 6. 通用产物在 NAS Silo OSS / 本地目录的存放结构

当任务生成真实文件（`.rs`、`.toml`、`.py`、`.json`、`.png`、`.exe` 等）或总结报告时，内核自动按以下结构归档到你配置的 ObjectStore（如 `oss://testaimp/aimp/deliverables`）：
```text
<prefix>/<完整graph UUID>_<项目名>/
  ├── 01_<task_id>.md                # 任务总结文档
  ├── 01_<task_id>_bundle.zip        # 该小组完整 UTF-8 ZIP 产物包
  └── 01_<task_id>/files/            # 真实目录树（保持原相对路径）
      ├── Cargo.toml
      ├── src/lib.rs
      └── assets/sprite.bin
```
除了直接从 NAS 对象存储浏览器或 `rclone`/`mc` 拉取外，也可随时通过 Web **产物中心** 或 `GET /api/v1/graphs/{graph_id}/bundle.zip` 一键打包下载整张任务图。

---

## 6. 上线验收清单

在每台新部署的机器上依次执行：
```bash
# 1. 全项体检（配置脱敏 + 实时余额 + OSS 读写探针 + Git/Docker/WSL + SQLite + SHA-256 审计链）
aimp doctor --config aimp.toml

# 2. 真实隔离容器并发压测（可换 --runtime wsl / docker / host）
aimp bench --runtime wsl --concurrency 4 --iterations 6 --memory-mb 256
```
全部 `PASS` 且在 Web 控制台 `内核运维页` 看到所有节点在线及标签正确显示，即表示集群就绪。
