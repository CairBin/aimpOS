# AIMP 多机与容器部署实战手册

本手册指导你把 AIMP 部署到 **树莓派 / 群晖 NAS 控制面 + 多台物理机 / WSL2 / Linux Docker / 云主机**，同时配置 **集群部署向导、托管 Worker 自动升级、Web/WS 双端口分离、多用户与用户组、优先级与算力预留、Supervisor 用户资源看板、独立 NAS 存储配额与自动对账、定时加密备份轮换、集群监控大盘与系统管理审计中心**。

---

## 1. 部署拓扑总览

- **1 台主控机（Kernel）**：运行 `aimp kernel serve`，负责 DAG 调度、SQLite 状态机、Web 11 页控制台、Silo/OSS 归档与监管审计，默认监听 `0.0.0.0:7070`（推荐通过 `ws_bind` 将 WebSocket 独立到 `0.0.0.0:7071`）。
- **N 台计算节点（Node）**：运行 `aimp node join`（手动更新）或 `aimp node managed`（签名托管升级），通过 **反向 WebSocket（`ws://<Kernel_IP>:<WS端口>/ws/node`）** 主动连回主控机。**子节点无需公网 IP，无需配置入站端口映射。**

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
Windows 管理员 PowerShell 放行局域网 `7070`（Web/API）与 `7071`（可选独立 WS）端口（只需执行一次）：
```powershell
New-NetFirewallRule -DisplayName "AIMP Kernel 7070-7071" -Direction Inbound -Protocol TCP -LocalPort 7070,7071 -Action Allow
```
体检并启动：
```powershell
aimp doctor --config aimp.toml
# 单端口模式
aimp kernel serve --config aimp.toml --bind 0.0.0.0:7070 --with-local-node

# 或开启 Web / WS 双端口分离模式（推荐生产环境）
aimp kernel serve --config aimp.toml --bind 0.0.0.0:7070 --ws-bind 0.0.0.0:7071 --with-local-node
```
打开 `http://127.0.0.1:7070/` → `节点运维` → 点击 **「查看节点接入命令」**，即可直接复制当前局域网接入命令（已自动填充独立 WS 端口）。

### 2.5 Web 端口与 WS 端口分离部署

生产环境可将 **Web 控制台 / REST API**（如 `:7070`）与 **WebSocket 通道**（`/ws/node` 节点中继 + `/ws/logs` 实时日志流，如 `:7071`）拆分到两个独立端口，方便反向代理、TLS 卸载或防火墙按网段隔离：

- **配置方式（优先级由高到低）**：
  1. CLI 参数：`--ws-bind 0.0.0.0:7071`
  2. 环境变量：`AIMP_WS_BIND=0.0.0.0:7071`
  3. `aimp.toml` `[kernel]` 段：`ws_bind = "0.0.0.0:7071"`
- **行为与安全约定**：
  - 未配置 `ws_bind`（或与 `bind` 相同）时保持单端口向后兼容；
  - 分离后，Web 端口访问 `/ws/node` 或 `/ws/logs` 返回 `404`，WS 端口访问 `/api/v1/*` 返回 `404`；
  - 两个端口共享同一份 `AuthPolicy`、动态用户/节点目录与登录会话（同主机名下的 `aimp_session` Cookie 自动跨端口携带）；未配置密码保护时，两个端口均拒绝非回环监听；
  - Web 前端日志流、`GET /api/v1/nodes/join-command`、节点运维页接入示例及 `--with-local-node` 均通过 `/api/v1/auth/status` 中的 `ws_port` / `ws_separated` 自动指向独立 WS 端口。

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
2. 单容器使用仓库 Compose，指定与令牌匹配的 `WORKER_NAME`。多容器请从集群部署向导生成 `docker-compose.worker.yml`，按清单分别注册节点。例如 `docker-worker-1` 与 `docker-worker-2` 分别使用 `AIMP_NODE_TOKEN_1` 与 `AIMP_NODE_TOKEN_2`。从生成目录执行 `docker compose -f docker-compose.worker.yml up -d`。不要用 `--scale` 复制同一身份。
3. 如果想把 **Kernel 主控面本身也部署在树莓派 / 群晖 NAS 上** 7×24 常驻开机，请直接参考下方专属指南。

### 树莓派与群晖 NAS Docker 部署

GitHub Actions（`.github/workflows/docker-publish.yml`）会自动并行构建 `linux/amd64`（群晖 x86_64）与 `linux/arm64`（树莓派 4/5 64 位 / ARM64 群晖）双架构镜像至 `ghcr.io/cairbin/aimpos:latest`，并同步产出离线导入包 `aimp-linux-amd64.tar.gz` 与 `aimp-linux-arm64.tar.gz`。如需在自己的 Linux/macOS 机器本地离线打包，直接执行 `./scripts/build-docker-images.sh` 即可输出到 `target/docker-images/`。

> **关键注意点**：必须在启动容器前先创建好宿主机 `./aimp.toml` 文件（`bind = "0.0.0.0:7070"`，NAS OSS 地址填局域网 IP 而非 `127.0.0.1`），`kernel` 容器以可写模式挂载该文件以支持 Web 端「模型管理」持久化回写。

**免 `git clone` 精简 `docker-compose.yml`（直接粘贴至群晖 Container Manager「项目」或树莓派目录）：**
```yaml
services:
  aimp-kernel:
    image: ghcr.io/cairbin/aimpos:latest
    container_name: aimp-kernel
    restart: unless-stopped
    mem_limit: "512m"
    ports:
      - "7070:7070"   # Web 控制台与 REST API
      - "7071:7071"   # 可选：独立 WS 端口（节点中继 + 实时日志）
    volumes:
      - ./aimp.toml:/data/aimp.toml
      - ./data:/data
    environment:
      - RUST_LOG=info
      - AIMP_WS_BIND=0.0.0.0:7071
    command:
      - kernel
      - serve
      - --config
      - /data/aimp.toml
      - --bind
      - 0.0.0.0:7070
    healthcheck:
      test: ["CMD", "curl", "-sf", "http://127.0.0.1:7070/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
```
- **群晖离线导入**：Container Manager → 映像 → 操作 → 导入 → 从文件添加 `aimp-linux-amd64.tar.gz`，导入后标签即为 `ghcr.io/cairbin/aimpos:latest`。
- **树莓派 64 位离线导入**：`docker load -i aimp-linux-arm64.tar.gz && docker compose up -d`。
- **在源码仓库内仅启动纯控制面**：务必带上末尾服务名 `docker compose --profile kernel up -d --build kernel`（避免误拉起 `worker` 容器）。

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

账号 ID 为 1 到 64 个英文字母、数字、点、短横线或下划线。Supervisor 和节点口令用独立的高熵可见 ASCII 字符串。已声明的 Supervisor 或节点凭据缺失、账号重名或口令重复会阻止启动。更改 TOML 账号或轮换环境变量中的口令后重新启动 Kernel，Compose 环境变化需要重建容器。已有任务保留原归属，删除账号不会终止在途任务。

| 身份 | 能力与边界 |
|---|---|
| 管理员 | 全局任务、模型、存储、定时任务、通知、节点与压测配置。旧任务和系统定时任务归系统管理 |
| Supervisor | 提交、查询、审批、迭代、停止和唤醒自己的任务。只能访问自己的日志、资产、用量、审计记录及资源锁。可查看获准使用的新版节点和模型 |
| 全局只读观察者 | 可查看所有用户的数据、下载产物和比较版本。不要将此口令当成普通用户账号 |
| 计算节点 | 配置独立凭据、控制台签发凭据或共享凭据后只有节点口令能接入 `/ws/node`，不能登录 Web 或访问任务 API。没有任何节点凭据时兼容旧管理员 Bearer 接入 |

默认只允许模型任务。只有完全可信的指挥端才能设置 `allow_execution = true`，该权限可运行 Shell、CLI、CodingAgent 和验证命令。使用外部工作区、Git 工作树或自定义挂载还需要单独授权。代码可以接触执行用户可访问的宿主机文件和进程环境。需要运行不受信任代码时应另建隔离执行环境。节点也属于受信任基础设施，能接收调度给它的内容。模型密钥只同步给显式获准接收对应档位的节点。

### 用控制台管理 Supervisor 与用户组模板

Kernel 使用 SQLite 并配置管理员凭据后，管理员登录 Web，打开 **集群与治理 → 用户与用户组**（`#/accounts`）。开放模式下进入该页会展示开启 `admin_password` 的配置提示；全局只读观察者、Supervisor 和计算节点均无法管理用户或用户组。支持按名称分配 TOML 独立节点和控制台注册的节点。

1. 为每个指挥端新建独立用户。例如在 Windows 主力机上给 Gemini 和 Codex 分别分配 `gemini-win` 和 `codex-win`，给 Mac 上的 Codex 分配 `codex-mac`。ID 创建后固定，停用时保留历史和队列。
2. 在 **「用户组与权限模板」** Tab 中，可基于 3 套内置预设（`模型调研组` / `受控研发组` / `核心主力组`）一键建组或自定义模板，将节点范围、运行环境、调度优先级、算力预留与 NAS 空间限额打包复用。
3. 回到 **「Supervisor 账号」** Tab，通过左侧多选复选框勾选多个账号，即可一键 **批量套用权限模板**、**批量启用** 或 **批量停用**；修改权限模板时勾选「立即批量同步到全部组成员」可一次更新整组权限。
4. 把仅在签发时显示的令牌保存到该客户端的 `AIMP_SUPERVISOR_TOKEN`，重启对应的 MCP 客户端，调用 `aimp_whoami` 确认 ID 和授权。登录 Web 也使用此令牌。控制台签发的令牌丢失后请重置，旧令牌随即失效。SQLite 只保留签发令牌的摘要。
5. 保存修改或批量套用模板后，受影响用户原有 Web 登录立即失效，其他用户不受影响。排队任务按最新权限、优先级与预留规则重新匹配节点。停用会拒绝新登录和新派发，运行中的进程不会被强制终止。

- 权限模板组持久化在 SQLite `meta.supervisor_groups_v1` 中，由 `GET/POST /api/v1/admin/groups` 管理（支持 `create` / `update` / `delete` / `apply` / `batch_status`），每次变更写入审计事件 `permission_group_changed`。删除组时仅解除成员的 `group_id` 关联，不破坏成员当前权限。

**待复核与升级**

- 组和成员授权在同一 SQLite 事务内保存。批量启停、下发或同步只要包含待复核账号就整体拒绝。管理台的批量勾选会跳过这些账号。删除组只解除成员关系，账号仍需单独复核或恢复配置。
- `_system` 和 `_batch` 为保留名称，大小写不敏感。若旧配置或已保存目录存在同名 Supervisor，启动校验将失败。升级前请先在副本上核对账号、历史任务归属与存储前缀。请勿直接改写数据库键、覆盖或合并历史对象。
- 恢复备份时让 SQLite、对象存储和审计文件对应同一时间点。积压的审计事件会在服务启动、下一次治理变更或刷新审计中心时补写。

**配置来源和恢复**

- 控制台新建的用户和权限覆盖保存在 SQLite 的 `meta.supervisor_directory_v1` 记录中。只运行一个写入该库的 Kernel，备份时使用一致的 SQLite 快照。恢复旧备份后应复核权限并重新轮换受影响的令牌。有托管记录时必须提供管理员凭据，目录损坏或身份冲突会阻止启动。
- TOML 账号的口令仍由 `token_env` 指定的环境变量提供。Web 保存该账号的完整授权覆盖，不写入 TOML。点击“恢复 TOML 配置”会清除覆盖并重新启用该账号。修改 TOML 后需要重启 Kernel。已有覆盖的 TOML 账号定义变动时会暂停使用，管理员需复核或恢复配置。移除 TOML 账号后，留存的权限覆盖无法单独登录。
- 只有管理员可以读写 `/api/v1/admin/accounts`。GET 返回账号和可分配节点，POST 使用最新的 `revision` 和操作 `create`、`update`、`rotate` 或 `reset`。版本过期返回 HTTP 409，重新加载后再保存。变更写入审计事件 `supervisor_account_changed`，其中只包含账号、操作、启用状态和版本。不要记录签发响应正文。
- TOML 中的 `access.nodes` 仅能引用同一配置的 `node_tokens`。请在控制台中授权 Web 注册的节点。共享节点口令无法用于按名授权。删除节点时请先更新相关用户的节点范围。若已保存的覆盖或控制台账号仍引用已移除节点，账号会暂时停用并标为待复核。

### 节点运维与维护模式

使用受保护的管理员账号打开 **节点运维**（`#/cluster`）。连接视图展示内核收到的实际 Worker 会话。独立节点的名称固定，重连后会换会话 ID。同名连接共用维护状态。离线记录会保留最后心跳，Kernel 重启后不会把历史快照当作在线会话。Supervisor 只能看获准使用的在线节点，无法查看管理目录、注册或停用节点。

**接入新节点**

1. 已在 `node_tokens` 配置的节点会自动列出，继续使用原有环境变量。首次启用控制台签发前，应移除旧的共享 `node_token_env` 并重启 Kernel，断开没有独立身份的连接。配置独立身份后，旧管理员 Bearer 无法接入 Worker 通道。需要随内核启动的本地 Worker 请事先为其配置同名 `node_tokens`。
2. 点击“注册节点”，每个 Worker 使用独立名称。例如 Windows 主机用 `win-main`，Mac 用 `mac`，Linux 上的四个 Worker 分别用 `linux-01` 到 `linux-04`，第二台 Windows 用 `win-wsl`。内核主机和仅提供存储的 NAS 不占 Worker 席位。
3. 把仅显示一次的节点令牌注入该 Worker 的 `AIMP_NODE_TOKEN`，不要写入命令行或前端配置。使用真实内核地址和 Worker 配置文件接入。内核仅监听回环地址时，其他机器无法直连。下面的地址是示例。

```shell
aimp node join --config aimp-worker.toml --kernel ws://192.168.1.10:7070/ws/node --name linux-01 --runtime docker
```

4. 新签发节点初始为维护模式。确认连接、运行时、资源和模型，再到“用户与节点”分配权限，最后点击“开放派发”。不限节点的用户也可以使用新开放的计算资源。控制台节点使用 Worker 自身的模型配置，不会收到 Kernel 模型密钥。需要按档位下发密钥时使用 TOML 绑定节点与 `node_model_tiers`。

| 操作 | 连接与派发行为 |
|---|---|
| 进入维护 | 保持心跳，已有进程继续运行。系统和所有用户均不能派发新任务到该节点，故障迁移也会跳过它 |
| 停用 | 仍有进程或在线审批时拒绝停用。空闲时关闭同名连接，拒绝后续接入，重启仍生效 |
| 轮换令牌 | 仅控制台签发且已经停用的节点可操作。更新 Worker 环境并重启该进程。TOML 节点仍在原环境变量中轮换 |
| 启用并维护 | 允许重新连接，保留维护状态。核对 Worker 后再开放派发 |
| 开放派发 | 立即重新检查排队任务，继续遵守用户限制、资源额度和运行环境要求 |

**监控与告警**

- 负载曲线按会话保留最近 60 次采样，每秒最多记录一次。断线或重启后曲线重新开始。槽位以 Worker 上报和 Kernel 已分配数量的较大者为准。图中空位不保证满足特定任务的全部要求。
- CPU 和内存来自 Worker 所在系统。macOS 可用内存按空闲页与非活跃页合计估算。容器可能看到宿主机级数据。配置 `[node].gpu_count` 大于 0 时，Worker 约每 10 秒尝试调用本地 `nvidia-smi` 读取可见 GPU 平均利用率，超时或不可用时显示未上报。GPU 数量仍需自行配置。
- 在“定时与通知”启用自动通知和“推送节点离线告警”，或设置 `[notifications].notify_on_node_offline = true` 并配置 Webhook。默认关闭。正常派发的独立节点失去最后一个连接，内核判离线 10 秒后仍未重连才会推送 `node_offline`。短暂重连、维护和停用会静默。发生心跳超时时，10 秒从超时判定后开始计算。
- 意外离线时，非审批进程重新寻找符合条件的节点，断线审批仍需人工处理。切换维护模式不会迁移运行中的进程。重新派发可能重复执行已有外部副作用的任务，执行端应支持幂等。
- 仅受保护的管理员可读写 `/api/v1/admin/nodes`。POST 提交 GET 返回的 `revision`、节点 `name` 和 `action`（`register`、`rotate`、`set_mode`）。切换模式时提供 `mode`（`active`、`maintenance`、`disabled`）。并发修改冲突返回 HTTP 409。SQLite 的 `meta.node_registry_v1` 存储策略与令牌摘要，操作写入 `node_policy_changed` 审计记录。迁移 Kernel 时应同时迁移一致的状态库，恢复旧备份后复核授权并轮换凭据。

### 按账号分配计算资源、优先级与算力预留

调度器按优先级从高到低派发，同级账号与系统队列轮转。系统任务优先级为 0，也受预留约束。调度器按在线节点、授权范围、运行时、工作区和 Worker 限额能力计算可用容量，分别检查槽位、Docker CPU 和内存。仅能使用 Windows A 的用户，其预留不能由无权访问的 Linux B 抵扣。没有符合条件的节点时，任务仍要排队。预留不会抢占运行中的任务，也无法保证未来任务的特殊标签、显卡或多项资源一定能同时满足。

在对应的 `[[kernel.supervisors]]` 内添加 `limits`（或在 Web **用户与用户组** 页可视化配置）。以下字段均可单独省略，省略表示不限制：

| 字段 | 统计范围 / 取值 | 行为说明 |
| :--- | :--- | :--- |
| `priority` | `-100..=100`（默认 `0`） | 数值越高越先获得派发；推荐档位：低 `-10` / 普通 `0` / 高 `50` / 核心 `100` |
| `reserved_slots` | 非负整数（不得超过 `max_concurrent`） | 为该启用且未超限的用户预留的集群最小并发槽位数；其他用户不能抢占这部分余量 |
| `reserved_docker_cpu_millis` | 毫核（不得超过 `worker.docker_cpu_millis`） | 为该用户预留的 Docker CPU 算力余量 |
| `reserved_docker_memory_mb` | MiB（不得超过 `worker.docker_memory_mb`） | 为该用户预留的 Docker 内存余量 |
| `max_concurrent` | 全集群已派发、运行、迁移和在线等待审批进程 | 新任务可以提交，释放槽位后按优先级与轮次派发 |
| `monthly_tokens` | UTC 自然月内上报的输入和输出 Token 之和 | 暂停后续派发，月初自动重新检查 |
| `monthly_cost_usd` | UTC 自然月按内置模型单价估算的费用（美元） | 同上，值必须有限且非负 |
| `max_output_bytes` | 历史结果正文 UTF-8 字节数与交付文件清单字节数之和 | 暂停后续派发，需提高或取消容量限制 |
| `max_storage_bytes` | 单个 Kernel 管理的每用户对象字节上限 | 达到上限后拒绝新提交。上传前预留容量，并发上传共享余额，超额写入会记录 `storage_quota_exceeded`。 |

### 独立 NAS 存储空间管理与系统审计中心

- **用户独立命名空间与一键清理**：
  - Supervisor 的交付物与工作区快照分别隔离存放于 `users/<user_id>/deliverables/` 与 `users/<user_id>/workspaces/v1/`；
  - 在 Web **存储与备份**（`#/storage`）下方可实时查看每个用户的交付物占用、工作区快照占用、上限水位条，并可一键清理终态交付物或全部历史快照（对应 API：`GET /api/v1/storage/users` 与 `POST /api/v1/storage/users/:user_id/purge`，操作写入 `user_storage_purged` 审计事件）。
- **系统管理审计中心（`#/audit`）**：
  - 内置 3 个视图：**系统管理审计**（按 `权限与配置` / `节点操作` / `资源消耗` / `存储治理` / `任务调度` 分类过滤，支持按用户 ID、操作者与关键词筛选并一键导出 **CSV / JSON**）、**用户资源消耗账单**（按月汇总各用户调用次数、Token、估算费用、优先级/预留与 NAS 空间进度条）、**实时集群日志流**（自动连接独立 WS 端口）。
  - 对应 REST API：`GET /api/v1/audit?category=&actor=&user_id=&kind=&q=&since=&until=&limit=` 与 `GET /api/v1/audit/summary`。

**配额与清理的边界**

- Token 和费用按上报数据控制新工作。达到上限后新提交和新规划返回 HTTP 429，原有任务留在队列。已开始的模型调用可能超支，外部 CLI 订阅费用及模型未上报的消耗无法计入。
- 对新对象按 Markdown、提取的 HTML、实际文件、ZIP 和序列化快照的字节数计量。同步工作区发布新版本时，需要同时容纳新旧两份快照。新版本提交后，旧快照删除成功才释放相应空间。大段正文无法上传时仍可能保留在 SQLite。实际文件未能归档时，任务标记失败。
- 旧版记录没有完整的 HTML、ZIP 和序列化快照大小，升级不会自动扫描或重写 NAS。数据库、日志、镜像副本、备份、NAS 历史版本和崩溃后无引用对象不在账内。同一个前缀仅由一个 Kernel 写入，物理容量另在 NAS 侧设置上限。
- 清理请求须明确提交 JSON，例如 `{"scope":"deliverables"}`。`workspaces` 与 `all` 会删除已完成项目的最新快照，存在非终态工作区引用时会拒绝。清理后该项目从空工作区重新开始。请先确认快照已有备份。
- 核对 `deleted_objects`、`failed_objects`、`reclaimed_bytes` 和 `remaining_bytes`。删除失败的对象保留引用和配额，恢复原存储连接后对同一范围重试。Hybrid 必须两端都确认删除。数据库提交失败时刷新页面并重试。
- 审计页预览最近 200 条。CSV 和 JSON 导出会重新查询所有匹配记录，大规模账本可用 API 的 `since`、`until` 缩小范围。`audit_pending=true` 时请检查磁盘空间与审计文件权限，刷新并等待补记后再导出。

上游模型限流产生的 `PausedQuota` 会释放并发槽位。手动唤醒和自动重试都需要重新通过账号配额检查。停用账号后，该账号的待派发进程保留，恢复同一 ID 后可以继续。取消代码执行权限也会阻止重启后派发旧的代码任务。中断会话的审批也会释放并发槽位，恢复方式见下文。

首次启动新版时 SQLite 自动升级到 v6。已有用量按当时任务图的所有者回填。历史记录缺少可关联任务图时只计入全局统计。新记录会直接保存账号 ID，包括只预览的规划、规划回退和里程碑规划。升级前建议备份数据库。

在 Web 的计算节点页查看账号资源用量，或读取 `aimp_whoami` 的 `quota` 和 `GET /api/v1/overview` 的 `account_quotas`。普通 Supervisor 只能看自己的配额。管理员和全局只读观察者能查看所有账号。等待数量包含尚未满足依赖的进程。

### 按账号限制 Worker 资源

`limits.worker` 的五个字段均可省略。已有 `limits = { ... }` 时，将 `worker = { ... }` 加到同一个内联表里，或者把整个账号改为下例的分表写法。先更新 Worker 再重启 Kernel。启用这些限制的账号只会使用上报 `supports_worker_limits = true` 的节点。

```toml
[[kernel.supervisors]]
id = "linux-build"
token_env = "AIMP_SUP_BUILD"
allow_execution = true
access = { nodes = ["docker-worker"], runtimes = ["docker"], docker_images = ["ubuntu:24.04"] }

[kernel.supervisors.limits]
max_concurrent = 4
max_output_bytes = 1073741824

[kernel.supervisors.limits.worker]
docker_cpu_millis = 2000
docker_memory_mb = 4096
docker_gpus = 0
max_rpm = 30
max_task_output_bytes = 8388608
```

此例需要在 `[kernel].node_tokens` 中绑定 `docker-worker`，并让该 Worker 能访问 Docker 引擎且启用 `--runtime docker`。通过 MCP 编译任务或向 `POST /api/v1/swarm/compile-submit` 提交以下内容。

```json
{
  "title": "构建报告",
  "tasks": [
    {
      "id": "report",
      "description": "生成构建状态文件",
      "runtime_kind": "docker",
      "image": "ubuntu:24.04",
      "cpus": 0.5,
      "memory_mb": 512,
      "command": "echo ready > status.txt"
    }
  ]
}
```

- **资源预留**。上例占用 500 毫核和 512 MiB，四个这样的任务会用完账号的 CPU 额度。配置了 CPU 或内存上限后，Docker 任务必须提交对应的正数。CPU 最小值 0.01 核，精度为 0.001 核。单任务超出上限会返回 403。当前预留不足时任务排队，其他能放下的任务可以先运行。进程结束、配额休眠或执行会话中断后释放预留。在线待审批仍占用资源。
- **GPU**。启用 `docker_gpus` 后，任务只可使用十进制数量字符串，如 `"gpus": "1"`。省略表示不用 GPU，设置上限 0 禁止申请 GPU。启用 GPU 的 Worker 应在该机 `[node]` 下设置 `gpu_count`，默认为 0。调度器检查节点声明的容量，Docker 负责实际分配。设备并非独占，多副本共享一台宿主机时不要重复申报整机容量。
- **作用范围**。上限按账号跨 Worker 汇总，Docker CPU 和内存由运行时传入容器。Host、WSL 和外部 CLI 不受 Docker 限制。Linux 上运行四个 Worker 容器时，在容器内运行的 `host_process` 依赖 Worker 容器自己的资源限制。需要强制使用 Docker 的账号应只授权 `docker` 运行时并限制镜像。
- **模型调用**。内置 Worker 每尝试一次模型都要申请一份许可，包括同档备用、升档、续写和编程循环。Kernel 在 60 秒滑动窗口内按账号发放，SQLite v6 保留近期许可，重启不会重置。额度用完时等待并重新申请，等待期间占用进程槽位。已发放的许可不会因调用失败或任务取消退回。0 禁用内置 Worker 模型调用。总控规划、监督审批、外部 CLI 和命令自行发起的调用不参与此计数。
- **交付物**。`max_task_output_bytes` 限制单次成功结果的正文（含节点名前缀，按 UTF-8 计算）和回传文件原始字节数。超限后任务失败，不归档本次结果。账号累计容量仍按 `max_output_bytes` 在记账后限制新工作。两项都不限制工作区临时文件、镜像、日志或 ZIP 额外占用的物理空间。
- **核对**。在 Web 集群页查看资源预留和近 60 秒许可数。调用 `aimp_whoami` 或 `GET /api/v1/auth/whoami` 查看 `quota.limits.worker`、`quota.docker_reserved` 和 `quota.worker_calls_last_minute`。Docker 等待只影响相应任务，账号的 `blocked_by` 可能仍为空。

### 节点授权与独立工作区

建议先升级 Worker，再升级 Kernel。新版 Worker 会在注册时上报可用模型，模型热更新后刷新清单。旧 Worker 无法检查账号权限，只接收系统任务。没有匹配节点的账号任务留在队列中。升级前先检查旧任务里的绝对路径、Git 工作树和 Docker 挂载。

下例适合逐步接入六机部署。控制面在树莓派或群晖上运行，NAS 只提供对象存储。为四台计算机各分配独立口令，保留原来的管理员设置。将示例合并到现有配置时替换相应的账号块，避免重复声明同一个 ID。

```toml
[kernel]
admin_password_env = "AIMP_ADMIN_PASSWORD"
node_tokens = { win-main = "AIMP_NODE_WIN", mac = "AIMP_NODE_MAC", docker-worker = "AIMP_NODE_LINUX", win-wsl = "AIMP_NODE_WSL" }
heartbeat_timeout_secs = 30
# 可选，只向指定节点分发对应的主档位配置与密钥
# node_model_tiers = { win-main = ["weak"], mac = ["medium", "strong"] }

[[kernel.supervisors]]
id = "gemini-win"
token_env = "AIMP_SUP_GEMINI"
allow_execution = true
limits = { max_concurrent = 2 }
[kernel.supervisors.access]
nodes = ["win-main", "docker-worker"]
runtimes = ["host_process"]
tiers = ["weak", "medium"]
models = ["deepseek-chat", "deepseek-reasoner"]

[[kernel.supervisors]]
id = "codex-mac"
token_env = "AIMP_SUP_CODEX"
allow_execution = true
[kernel.supervisors.access]
nodes = ["mac", "win-wsl"]
runtimes = ["host_process", "wsl"]
wsl_distros = ["Ubuntu"]
```

- **独立节点口令**。在 Kernel 设置 `node_tokens` 中列出的环境变量。每台 Worker 只获得自己的值，存入该机的 `AIMP_NODE_TOKEN`，并通过 `--name win-main` 等选项指定与口令绑定的名称。旧的共享 `node_token_env` 和 `node_tokens` 只能选其一。使用 `access.nodes` 时必须选择独立口令。停用旧口令后重启 Kernel。控制面与 Worker 仍需使用可信网络或 HTTPS/WSS。
- **Linux Docker Worker**。Compose 的四个副本默认共用 `docker-worker` 名称和同一台主机的口令，按组授权。容器内执行的 `host_process` 使用该容器的环境。若要区分四个副本，应分别配置名称和口令。直接运行 Docker 任务需要在宿主 Worker 开启 `--runtime docker`，并在账号中允许 `docker`。可用 `docker_images = ["ubuntu:24.04"]` 固定允许的镜像。
- **访问范围**。省略某个列表即允许该项的所有值，空列表禁止该项。可指定 `nodes`、`runtimes`、`tiers`、`models`、`docker_images`、`wsl_distros`。名称按配置精确匹配。档位和模型名约束 Worker 的模型路由，包括同档备用、跨档升级和 CLI 转交给 CodingAgent 后的模型。Kernel 内部规划和审校仍使用管理员配置的模型。外部 CLI 自己的模型调用由该 CLI 的登录账号控制。WSL 发行版限制要求任务显式填写 `wsl_distro`。CLI 终端任务只支持 `host_process`，Supervisor 不能指定 WSL 包装程序。
- **工作区**。在 Worker 的 `[node]` 中设置 `workspace_root`，默认是启动目录下的 `aimp-workspaces`。账号提交的 `workdir` 或 `workspace_dir` 使用相对项目名，如 `demo/game`，实际路径为 `<root>/user-<id>.ws/projects/demo/game`。同账号在同一节点可复用项目。省略时，执行任务使用 `<root>/user-<id>.ws/tasks/<进程 UUID>`。仅文本推理无需工作目录。Docker 任务将该目录挂入容器的 `/workspace`。默认只保存在当前 Worker 上，容器重建时不保证保留。可以为单个稳定 Worker 配持久卷，也可以为指定账号开启下文的跨节点同步。
- **信任边界**。默认拒绝绝对路径、上级目录、用户传入的 Docker 挂载和 Git 工作树。只有需要使用原有宿主目录、挂载或 Git 仓库的可信账号才能在 `[kernel.supervisors.access]` 中显式开启 `external_workspaces = true`，同时需要 `allow_execution = true`。开启后会沿用原始路径，跳过独立工作区分配。目录分配和路径检查不能约束任意 Shell、CLI 或 WSL 命令读取其系统账号有权限访问的文件和环境变量。执行不受信任的代码需要独立的低权限系统账号或隔离容器。节点本身必须可信，应只给确有需要的节点配置模型密钥同步。

验收时用 `aimp_whoami` 查看 `access`，用 `GET /api/v1/nodes` 检查可见节点及模型。禁用的运行环境、模型档位或路径应返回 403。合法任务在目标节点离线时应保持等待，重新上线后再派发。不同账号在同一个项目名下写入同名文件，应分别保留各自的内容。

### 接入与验收

1. 树莓派或群晖只启动 `kernel` 服务，持久化 SQLite、审计文件和配置。NAS 的 `testaimp/aimp/deliverables` 凭据只提供给控制面。未配置任何身份时 CLI 仅允许回环监听。跨机器传输请使用受保护的网络或 HTTPS/WSS 反代。
2. Windows 主力机给 Antigravity 进程设置 `AIMP_SUPERVISOR_TOKEN`，值与 Kernel 的 `AIMP_SUP_GEMINI` 一致。macOS 上的另一个指挥端使用 `AIMP_SUP_CODEX` 对应的值。将插件中的 `--kernel` 指向实际内核地址。仅作为计算节点的客户端不需要 Supervisor 口令。
3. MCP 解析顺序为显式 `--auth-token`、显式 `--config <文件> --supervisor <id>` 指定的环境变量、未传配置文件时的 `AIMP_SUPERVISOR_TOKEN`。配置文件只有一个账号时可以省略 `--supervisor`。不再从父目录、`AIMP_ADMIN_PASSWORD` 或 `AIMP_AUTH_TOKEN` 自动取管理员口令。
4. 各客户端调用 `aimp_whoami` 或 `GET /api/v1/auth/whoami` 核对 `user_id`、`role`、`can_execute`，再各自下发一个任务。用另一个账号读取图或下载 ZIP 应得 404，修改全局配置应得 403。管理员可以按账号查找两组任务。Web 使用同一口令登录，随机会话最长 7 天，退出或重启后失效，URL 查询参数不再接受口令。
5. 四台计算主机分别设置 `AIMP_NODE_TOKEN`，使用独立口令时核对每台机器的 `--name`。Windows 第二台可用 `--runtime host,wsl`，也支持重复传入 `--runtime`。Linux 运行四个 Worker 时使用单独的 `aimp-worker.toml`。请先用普通模型任务验证链路，再对可信指挥端开放代码执行。

任务所有权由内核在认证后写入 SQLite，提交方提供的 `owner_id` 会被覆盖。审计按账号过滤后存在序号间隔，由 Kernel 校验全链。历史数据没有所有者时仅全局角色可见。归档标记、待审批请求和里程碑项目随 SQLite 恢复。

### 跨节点工作区同步

需要在 Windows、macOS、Linux 间交接小型项目时，可在对应账号的 `access` 里开启 `sync_workspaces = true`。默认关闭。先升级 Worker，再重启 Kernel。同步要求 `allow_execution = true` 且不开启 `external_workspaces`。同一个受管项目可以在已授权节点之间传递，外部目录、Git 工作树和自定义挂载沿用独立的授权机制。

下例替换已有的同名账号块，节点名须在 `[kernel].node_tokens` 中绑定。多个指挥端各用独立的账号 ID。跨机交接使用同一账号提交不同的任务，两个账号即便使用同一个项目名也不会共享快照。

```toml
[[kernel.supervisors]]
id = "gemini-win"
token_env = "AIMP_SUP_GEMINI"
allow_execution = true

[kernel.supervisors.access]
sync_workspaces = true
nodes = ["win-main", "mac", "docker-worker", "win-wsl"]
runtimes = ["host_process", "docker", "wsl"]
```

**六机部署建议**。树莓派或群晖上的 Kernel 独自连接 NAS 的私有对象存储。沿用 `[storage]` 的 `local`、`oss` 或 `hybrid`。使用 `local` 时，可把 NAS 共享目录挂载到 Kernel 的 `local_dir`。使用 Silo OSS 时，Supervisor 工作区对象自动隔离位于原 prefix 下的 `users/<user_id>/workspaces/v1/`（同时兼容读取历史 `_aimp_workspaces/v1/` 路径）。Worker 通过已认证的 WebSocket 传输文件，无需 NAS 凭据。开启前确认整个前缀没有公开读权限，并通过可信网络或 WSS 传输。切换存储后端或前缀前，需同时迁移工作区对象与 SQLite，交付物迁移功能不会单独搬运这些快照。

**使用与验证**

1. 调用 `aimp_whoami` 核对账号、`access.sync_workspaces` 和可用节点。Web 集群页显示 Worker 是否支持同步。指定了同步项目的任务会等待具备该能力的节点。
2. 编译任务时填 `workdir = "demo/game"`，自动规划时填 `workspace_dir = "demo/game"`。账号 ID 与项目名共同确定工作区。斜杠统一为 `/`，大小写有区别。首次运行从空目录开始，不会导入、覆盖或发布同名本地目录。省略项目名时沿用普通任务目录。
3. 在第一台 Worker 上生成文件并等任务成功。切换到另一台授权 Worker，再以同一账号、同一项目名提交读取任务。在 Web 进程抽屉的“检查点与审批”查看版本、文件数和字节数。存在先后顺序的任务仍需设置 `depends_on`。
4. 同账号同项目一次只派发一个进程，不同账号或项目可并行。每次执行都解包到新的临时目录。成功时发布完整文件集，后续版本能反映文件删除。Kernel 写入对象后再提交 SQLite 中的进程状态和快照引用，随后尝试清理被替换的对象。旧版本记录只供追踪，不提供版本回滚。崩溃可能留下无人引用的对象。

**中断恢复**。上游配额休眠时，单独保存该进程的私有快照。唤醒会检查原项目是否已更新，若已更新则停止并提示重新提交，避免覆盖他人的改动。失败、终止或突然断电时没有新的已提交版本，后续任务使用最近保存的完整版本。审批会话中断后批准重试仍会重新执行任务。下载、校验或上传失败时任务失败，保留原版本。此功能不保存活动进程、终端状态或两次保存之间的编辑。

**适用范围**。每个快照最多 256 个文件、合计 4 MiB、路径深度 16 层，遍历上限 4096 项。超限、文件不可读、重名冲突或路径不兼容时整次同步失败。空目录和符号链接不传输。会排除 `.git`、`node_modules`、`target`、`.env*`、常见私钥和凭据文件等，普通交付物采集沿用相同过滤规则。请勿将密钥写入其他普通文件。快照与交付物单独保存，快照占用未计入 `max_output_bytes`。大型仓库建议使用现有 Git 工作树流程，或把任务绑定到有持久卷的节点。

### 故障恢复与节点密钥

- **升级前**。先处理旧版本内存中的审批和里程碑，备份数据库与审计文件，确保容器重建时仍挂载同一数据目录。旧库里缺少审批详情的等待进程会标记为失败，需核实执行结果后重新提交。旧版未保存的路线图无法补回。审批内容和阶段摘要可能包含敏感数据，请限制数据库及备份的访问权限。
- **节点失联**。在 `[kernel]` 设置 `heartbeat_timeout_secs`，默认 30 秒，允许 10 到 3600 秒。Kernel 按有效心跳判断掉线，在线日志不会延长时限。新版 Worker 收不到回执也会尝试取消本会话的任务。正常执行中断后，调度器按当前权限、配额和可用节点重新派发。外部操作可能重复，部署、写库等任务应自行保证幂等。启用工作区同步的任务从已提交的快照恢复，重派时不会复制失联 Worker 上尚未保存的改动。
- **人工审批**。仍连接时按原流程回复。Kernel 重启或节点掉线后，`GET /api/v1/approvals` 返回的中断请求带 `detached: true`，释放并发槽位和租约。核对已发生的操作后再选择“批准重试”。手动调用 REST 时在审批 URL 追加 `?expected_detached=true`，MCP 在 `aimp_decide_approval` 参数中传 `expected_detached: true`。会话状态与审核时不一致时返回 409，需重新查看审批。任务会重新排队，敏感操作仍需重新审批，原 PTY 和标准输入无法恢复。“拒绝重试”会标为失败，“终止任务”会标为已终止。
- **里程碑**。路线图和阶段摘要归属原账号。新阶段与对应任务图和进程在同一事务里保存。重启后立即检查未完成的项目，之后约每 15 秒复查。已有任务图继续执行，尚未创建任务图的阶段会重新规划。账号停用或配额不足时等待，当前阶段任务失败或被终止后项目停止推进。未提交成功的规划请求可能再次调用模型。
- **模型同步**。`node_model_tiers` 默认空，只有配置了同名 `node_tokens` 的节点才能加入。共享口令节点沿用本机配置。注册、重连与热更新时只同步授权的主档位，备用链仍在节点本地配置。除 Mock 外，需要在对应档位显式设置 `api_key` 或有效的 `api_key_env`。Kernel 不会为节点借用总控密钥。节点可接收哪些档位与账号可使用哪些档位分别配置。
- **密钥轮换**。切换供应商或接口地址时重新指定密钥。自定义接口不再自动读取厂商默认环境变量。本机的路由、余额查询、测试和探测仅在未指定密钥来源且供应商和接口地址与总控完全相同时才可沿用总控密钥。脱敏覆盖文件不保存密钥，重启后请检查基础配置与环境变量是否仍匹配。取消授权只能阻止后续同步，已经下发的密钥应在供应商处轮换，更新配置并重启相关进程。

---

## 6. 集群部署、托管升级、对账、加密备份与资源监控

### 6.1 集群部署向导（自动生成多机配置与启动命令）

在 Web 控制台进入 **集群与治理 → 节点运维**（`#/cluster`），点击 **「集群部署向导」** 即可免手写生成全部 6 机拓扑的节点配置与启动命令：
1. 选择目标机器预设：
   - **Windows 主力机**（`win_main`：`Host` + Codex CLI + Antigravity）
   - **macOS 主力机**（`macos`：`Host` + Codex + DeepSeek Harness）
   - **Linux Docker 算力池**（`linux_docker_pool`：生成 `aimp-worker.toml` 与每个容器使用独立名称和令牌的 Compose）
   - **Windows WSL2 / WSLC 节点**（`win_wsl`：`host,wsl` 双运行时与 `env=wsl` 标签）
   - **树莓派 / 群晖 Kernel 容器**（`pi_synology_kernel`：免 `git clone` Compose 与双架构拉取/离线导入命令）
2. 填写内核局域网主机 IP、节点名、副本数与可选标签；若内核已启用 `--ws-bind` 双端口分离，向导会自动将 Web 与 WS 端口分别填入生成产物。勾选 **「托管更新模式」（`managed_updates`）** 时，向导自动切换为 `aimp node managed` 命令并为 Docker 容器池追加逐容器独立状态目录（`./managed/worker-{index}:/data/.aimp-managed`）与只读发布目录挂载。
3. 树莓派和 NAS 分机部署时，向导中的 NAS 端点应填写存储机地址，例如 `http://nas.lan:9000`。留空使用本地存储。启用 OSS 时还须核对 bucket、前缀和凭据。Web 与 WS 同端口只映射一次，TLS 地址需要自行配置反向代理。
4. 复制生成的配置文件与 OS 启动命令（全程使用环境变量占位符，不含真实密钥）；对应 REST 接口为 `GET /api/v1/cluster/deploy-wizard/presets` 与 `POST /api/v1/cluster/deploy-wizard`。

### 6.2 节点断线与跨机任务迁移要点

- 当持有受管工作区任务的节点（如 `node-a`）意外断线超过 `heartbeat_timeout_secs` 后，内核自动跳过 `maintenance` / `disabled` 节点，将任务重新派发至具备同步能力的健康节点（如 `node-b`），从对象存储还原最新已提交快照并核验 SHA-256。
- 若原失联节点恢复连接并延迟上报旧会话的结果或进度，内核会按会话代次围栏（fencing）直接拒收，避免脏数据覆盖新节点状态。
- 断线时若进程处于人工审批状态，审批项会标记 `detached: true` 并释放并发槽位；管理员在核对副作用后批准重试，任务自动迁移至健康节点重新执行（不会发往维护态节点）。

### 6.3 NAS 自动对账与孤立文件清理

内核后台每 **15 分钟** 自动执行一次只读对账（也可随时在 Web **存储与备份 → NAS 自动对账与孤立文件清理** 面板手动触发）：
- **发现三类异常**：
  1. **孤立对象（`orphaned_objects`）**：存在于本地/NAS 对象存储中、但 SQLite 中已无任何进程或工作区引用的历史遗留文件；
  2. **缺失引用（`missing_references`）**：SQLite 中仍登记了 URI，但物理存储侧已被误删的对象；
  3. **容量漂移（`user_drifts`）**：按用户对比物理存储字节数与 SQLite 账面计量字节数的偏差（`physical - tracked`）。
- **清理前先预览**。用 `GET /api/v1/storage/reconcile?refresh=true` 查看 `prunable` 和 `scan_id`。只有开启鉴权的管理员可以删除。向 `POST /api/v1/storage/reconcile` 发送 `{"prune_orphans":true,"scan_id":"<本次预览 UUID>","user_id":"alice"}`。省略 `user_id` 会处理预览里的全部用户。仅最新预览有效，15 分钟过期，换存储后需要重扫。
- **删除范围**。系统重新列举并核对引用，按路径、URI 和字节数匹配已预览的 AIMP 用户交付物和工作区。跳过活跃用户、在途上传、备份、探针、旧版无作用域路径和普通文件。请给每个 Kernel 使用独立存储前缀，避免其他程序写入同名同大小文件。对账无法检测这种替换。
- **异常处理**。Hybrid 两侧都须列举成功。列表不完整时取消本轮并使旧预览失效。检查 `failed_deletions` 和剩余对象，异常对账和清理会写入 `storage_reconciled` 审计事件。

### 6.4 控制面一致性备份与故障恢复

**在线备份**可在已启用鉴权的管理员控制台进入 **「存储与备份」**（`#/storage`）。默认只写到 SQLite 所在目录的 `backups/`；勾选另存后，系统也会尝试写入当前存储的 `_aimp_backups/`，核对返回的 URI（`local://` 表示本地副本）。创建、列表、下载、校验分别使用 `POST/GET /api/v1/admin/backups`、`GET /api/v1/admin/backups/:filename/download` 和 `POST /api/v1/admin/backups/:filename/verify`。创建请求体可用 `{}`（也可传 `{"encrypt": true}` 生成加密归档）。

归档包含数据库事务快照、审计链、定时任务和可选的 `aimp.overrides.json`，不包含外部交付物、工作区对象、`aimp.toml` 和环境变量（请分别备份）。明文 `.zip` 未加密，任务内容和通知地址可能包含敏感数据，**生产环境建议按 6.7 节启用 AES-256-GCM 加密（`.aimpbak`）与定时轮换**。明文归档请控制访问权限并另存可信摘要；多个文件之间没有跨文件事务，重要升级建议先暂停派发、等在途任务结束后做离线备份。

**CLI 备份和恢复**要求停止 Kernel，在其工作目录执行。数据库文件旁的 `.aimp-lock` 用于阻止新版 Kernel 并发打开，旧版进程和外部 SQLite 客户端仍须单独停止。配置中的相对路径、定时任务和覆盖文件均相对于工作目录。

```bash
# 创建到默认目录，并输出到不存在的指定文件。需上传时另加 --upload-to-oss
aimp backup create --config aimp.toml --output pre-upgrade.zip
aimp backup verify --archive pre-upgrade.zip

# 仅在确认需要恢复时执行。先核验来源及从可信途径保存的 SHA-256
aimp backup restore --archive pre-upgrade.zip --config aimp.toml
```

默认拒绝覆盖已有文件。确认需要覆盖时才加 `--force`。恢复会先校验和暂存所有文件，把旧数据库、审计、计划、覆盖和 SQLite 旁路文件改名为 `*.pre-restore.<时间戳>-<UUID>`。恢复失败时会尝试回滚。若遇断电或报告回滚失败，先检查保护副本再启动。恢复后核对账号权限、节点令牌与存储配置，执行 `aimp doctor --config aimp.toml` 后再恢复派发。

### 6.5 集群监控大盘与异常告警（`#/monitor`）

打开 Web 左侧导航 **集群与治理 → 集群监控**（对应 API `GET /api/v1/monitor/summary`），集中掌握整套 6 机集群运行态势：
- **全局健康度与核心指标**：实时呈现 `healthy / degraded / critical` 状态、在线/维护/离线节点数、总并发槽位占用、最近一次 NAS 对账漂移与最近一次控制面备份状态。
- **分级异常告警中心**：按 `critical / warning / info` 自动聚合离线节点、高 CPU/内存负载（≥85%）、用户配额或 NAS 空间超限、`PausedQuota` 休眠任务、挂起/断线审批、审计链异常、存储对账失败或漂移、**自动加密备份失败**及上游模型低余额/欠费，并支持一键跳转对应治理页面处置。
- **机器状态矩阵与用户资源水位**：并排展示每台计算节点的在线会话、CPU/内存/GPU 采样、标签与运行时能力，以及各 Supervisor 的并发槽位、月度 Token/费用与 NAS 存储配额使用率。

### 6.6 托管 Worker 安装和升级

需要支持 `node managed` 的启动器、每台机器独立的节点令牌和只读发布目录。现有 `node join` 继续使用手动更新。控制面只保存目标版本，不接受远程脚本或可执行文件地址。仓库中的通用 Worker Compose 保留手动模式，部署向导能生成托管模式的多容器配置。

**在可信发布机上**生成一次 Ed25519 签名密钥。私钥放在受限的本地目录，不能上传到共享目录或 Worker。将公钥通过可信途径分发给 Worker，并核对生成时显示的 SHA-256。每次发布请使用新的正式版本号，已有版本目录会拒绝覆盖。

```bash
aimp node keygen --private release.aimp-signing-key --public worker.pub
# 发布当前 aimp 二进制。命令自动识别平台和版本
aimp node publish --repository ./releases --private release.aimp-signing-key

# 可在同一发布机签发其他平台已构建的可信二进制
aimp node publish --repository ./releases --private release.aimp-signing-key \
  --binary ./dist/linux-arm64/aimp --platform linux-aarch64 --release-version 0.2.0
```

发布目录结构为 `<系统>-<架构>/<版本>/aimp[.exe]` 和 `worker.sig`。系统可用 `windows`、`linux`、`macos`，架构可用 `x86_64` 或 `aarch64`。发布机需要写权限，Worker 只需读取。签名覆盖平台、版本及二进制 SHA-256。

**在每台 Worker 上**将共享目录挂载到 `./releases`，将公钥单独存为 `worker.pub`，配置 `aimp-worker.toml` 和该节点的 `AIMP_NODE_TOKEN`。用受信任的网络或 HTTPS/WSS，控制面地址填写 Web 端口。启动器在前台运行，可交给现有服务管理器托管。

```bash
# 可选的离线预装，完成后退出
aimp node managed --repository ./releases --public worker.pub --install-only 0.2.0

# 启动并跟随控制台目标版本
aimp node managed --config aimp-worker.toml --repository ./releases \
  --public worker.pub --control-url https://kernel.lan:7070
```

- 首次启动需能访问控制面。没有指定目标时，安装与启动器同版的签名包。多个本机实例应分别配置 `--state-dir` 和工作区。托管 Docker 模板为每个容器分别挂载状态目录，启动镜像必须包含新版启动器。
- 在「节点运维 → Worker 版本管理」输入目标版本并保存。托管进程每 15 秒检查一次。候选文件通过签名、平台和 `--version` 检查后，内核暂停给对应会话派发任务，已有任务和审批处理完毕才允许切换。若启动器失联，暂停派发的临时许可会在 90 秒内失效。
- 新进程注册成功后写入版本指针。启动失败或在确认注册前退出时，会尝试退回上一版本。旧版可执行文件保留在本机。首次安装没有可回退版本。若进程仍运行但始终无法注册，请核对令牌、网络和启动器日志。清空目标暂停新升级，低版本目标不会触发降级。
- 启动器自身和 Docker 基础镜像由运维人员部署。各平台的正式发布包、密钥和 Worker 令牌需由部署方准备。本项目不会将签名私钥或访问令牌下发给控制面。

### 6.7 加密备份与保留策略

在控制面生成一次专用的 256 位备份密钥，另存一份离线副本。它与 Worker 发布私钥用途不同。不要将密钥放进备份目录。设置 Kernel 和离线恢复命令的 `AIMP_BACKUP_KEY_FILE` 为密钥文件的绝对路径，也支持 `AIMP_BACKUP_KEY` 提供 64 位十六进制密钥。两者都存在时优先读取文件。Docker 需额外挂载密钥文件，并配置容器内部路径。

```bash
aimp backup keygen --output backup.aimp-key
export AIMP_BACKUP_KEY_FILE="$PWD/backup.aimp-key"
# PowerShell 请用 $env:AIMP_BACKUP_KEY_FILE = (Resolve-Path ./backup.aimp-key).Path
```

设置环境变量后启动 Kernel，进入「存储与备份 → 定时加密备份」。定时任务默认关闭，间隔可选 1–720 小时，保留最近 1–365 份。首次启用且没有成功记录时会尽快备份。调度器每 15 秒检查，失败后 5 分钟重试。手动点击「立即执行」也会应用当前轮换策略。

- 自动备份始终加密为 `.aimpbak`。使用 AES-256-GCM、随机 96 位 nonce 和认证头 `AIMPBK01`。未配置有效密钥时拒绝启用，运行时读取失败不会回退到明文。
- 新文件读回校验后，只对本控制面登记的自动副本执行轮换。手动归档、陌生文件、被修改的副本和旧密钥无法解开的文件保留在磁盘，须另行核查。自动轮换范围限 SQLite 旁的 `backups/`，不删除远端对象。需要异机容灾时请独立同步密文，并单独保管密钥。
- 手动 Web 备份可勾选加密。CLI 离线备份使用下列命令。恢复环境要有对应的旧密钥。恢复会还原快照时的策略，重新上线前请复核版本目标和保留数量。

```bash
aimp backup create --config aimp.toml --encrypt --output before-change.aimpbak
aimp backup verify --archive before-change.aimpbak
# 确认目的地为空且 Kernel 已停止之后
aimp backup restore --archive before-change.aimpbak --config aimp.toml
```

### 6.8 用户资源看板

`#/resources` 每 15 秒刷新。管理员和集群观察者可筛选用户或组，Supervisor 只能查看自己的记录。`GET /api/v1/resources/users` 由服务端执行相同的账号过滤。页面汇总只计入当前筛选的 Supervisor，系统任务另见审计中心。

- 实时数据包括分配槽位、预留槽位、节点数、排队、待批、配额暂停、Docker 资源分配和存储字节数。Docker 显示分配量，整机 CPU 和内存采样留在集群监控。
- UTC 自然月数据包括模型调用、输入与输出 Token、估算费用和按进程最后更新时间统计的完成、失败、终止数量。外部 CLI 未回传的计费数据不会计入。

---

## 7. 通用产物在 NAS Silo OSS / 本地目录的存放结构

当任务生成真实文件（`.rs`、`.toml`、`.py`、`.json`、`.png`、`.exe` 等）或总结报告时，内核自动按以下结构归档到你配置的 ObjectStore（如 `oss://testaimp/aimp/deliverables`）：
```text
# Supervisor 任务自动按用户独立命名空间隔离（管理员/系统任务直接落在 <prefix>/ 下）
<prefix>/users/<user_id>/deliverables/<完整graph UUID>_<项目名>/
  ├── 01_<task_id>.md                # 任务总结文档
  ├── 01_<task_id>_bundle.zip        # 该小组完整 UTF-8 ZIP 产物包
  └── 01_<task_id>/files/            # 真实目录树（保持原相对路径）
      ├── Cargo.toml
      ├── src/lib.rs
      └── assets/sprite.bin

# 同账号跨节点工作区快照同样按用户独立隔离并计入 max_storage_bytes 配额
<prefix>/users/<user_id>/workspaces/v1/<snapshot_uuid>.json

# 控制面一致性备份镜像（对账清理跳过该前缀；加密备份扩展名为 .aimpbak）
<prefix>/_aimp_backups/aimp-backup-<时间戳>.zip
<prefix>/_aimp_backups/aimp-backup-<时间戳>.aimpbak
```
除了直接从 NAS 对象存储浏览器或 `rclone`/`mc` 拉取外，也可随时通过 Web **产物中心** 或 `GET /api/v1/graphs/{graph_id}/bundle.zip` 一键打包下载整张任务图，或在 **存储与备份** 页一键清理释放单用户空间、执行 NAS 对账与管理定时加密备份。

---

## 8. 上线验收清单

在每台新部署的机器上依次执行：
```bash
# 1. 全项体检（配置脱敏 + 实时余额 + OSS 读写探针 + Git/Docker/WSL + SQLite + SHA-256 审计链）
aimp doctor --config aimp.toml

# 2. 真实隔离容器并发压测（可换 --runtime wsl / docker / host）
aimp bench --runtime wsl --concurrency 4 --iterations 6 --memory-mb 256

# 3. 仅在已停止的控制面工作目录中演练备份与校验（启用加密时附带 --encrypt 与 AIMP_BACKUP_KEY_FILE）
aimp backup create --config aimp.toml --encrypt --output init-check.aimpbak
aimp backup verify --archive init-check.aimpbak
```
全部 `PASS` 且在 Web 控制台 **集群监控**、**用户资源** 与 **节点运维** 看到所有节点在线、版本与标签正确显示，即表示集群就绪。
