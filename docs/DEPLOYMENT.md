# AIMP 多机与容器部署实战手册

本手册以**通用多机异构集群**视角，说明如何将 AIMP 部署到任意 **Linux / Windows / macOS 物理机、ARM64 单板机、家用 NAS 或云服务器**，并覆盖 **Kernel 控制面部署、各平台 Worker 原生/容器部署、`runtimes` 与 `labels` 差异、代理分流、多用户治理、托管自动升级、NAS 对账与定时加密备份**。

---

## 1. 集群拓扑与接入节点角色总览

### 1.1 控制面、数据面与算力面分工
- **1 台控制面主机（Kernel）**：运行 `aimp kernel serve`，负责 DAG 调度、SQLite 状态机、Web 11 页控制台、权限与配额治理、对象存储归档与防篡改审计。常驻内存仅约 **20–40 MB**，可跑在任意轻量 Linux 主机、ARM64 单板机、NAS Docker 或 VPS 上。
  - 默认监听 Web/API 端口 `0.0.0.0:7070`，强烈建议开启双端口分离将 WebSocket（`/ws/node` + `/ws/logs`）独立到 `0.0.0.0:7071`。
- **1 套对象存储（可选本地目录 / S3 兼容 OSS / Hybrid 双写）**：存放完整交付物、多文件 `.zip`、跨节点工作区快照与备份镜像，仅控制面持有存储凭据，Worker 无需访问 OSS 密钥。
- **N 台计算节点（Worker）**：运行 `aimp node join`（手动更新）或 `aimp node managed`（Ed25519 签名托管升级），通过**反向 WebSocket（`ws://<Kernel_IP>:7071/ws/node`）**主动连回控制面。**子节点无需公网 IP，也无需配置入站端口映射。**

### 1.2 网络接入机器与节点分工总表

下表给出一套典型的异构多机集群接入规划（按需增减，任意子集均可独立运行，单机也可跑通全部功能）：

| 接入机器 / 角色 | 系统与架构 | 推荐部署方式 | 开放 `runtimes` | 推荐 `labels` | 网络接入方式 | 主要负责的工作 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **控制面主机（Kernel）** | Linux (`x86_64` / `arm64`) | Docker 纯控制面（无本地 Worker） | 无（纯调度） | 无 | 暴露 `:7070`（Web/API/升级轮询）与 `:7071`（WS 中继） | 7×24 DAG 调度、SQLite 状态机、11 页控制台、对象归档、定时加密备份与审计 |
| **对象存储节点（OSS）** | 局域网存储机 / S3 服务 / 云 OSS | MinIO / Garage / Silo / 阿里云 OSS | 无 | 无 | 仅控制面经 HTTP(S) 内网/专网读写 | 按 `users/<id>/` 隔离保存交付物、工作区快照与 `_aimp_backups/` 镜像 |
| **Windows 主力开发机** | Windows (`x86_64`) | 宿主机原生进程 + MCP 客户端 | `host_process`（可选 `wsl`） | `os=windows`, `role=primary`, `cli=codex` | 主动连 `ws://<Kernel>:7071/ws/node` + MCP 连 `http://<Kernel>:7070` | 上层 Agent 指挥（Antigravity MCP）、本机 Codex CLI 编码、本地 Git Worktree 零拷贝开发 |
| **Windows 隔离算力机** | Windows + WSL2 (`x86_64`) | 宿主机原生 + 任务计划程序自启 | `host_process`, `wsl` | `os=windows`, `env=wsl`, `harness=deepseek`, `wslc=true` | 主动连 `ws://<Kernel>:7071/ws/node` | DeepSeek Harness 并发编码、WSL2 / `wslc` Linux 沙箱构建测试、可选 Codex CLI 接力 |
| **macOS 开发/算力机** | macOS (`arm64` / `x86_64`) | 宿主机原生 + `launchd` 自启 | `host_process` | `os=macos`, `arch=arm64`, `cli=codex`, `harness=deepseek` | 主动连 `ws://<Kernel>:7071/ws/node` | Apple 生态（Swift/Xcode/iOS）构建、Codex CLI 与 DeepSeek Harness 并发开发 |
| **Linux 宿主机（Docker Runtime / GPU）** | Linux (`x86_64` / `arm64`) | 宿主机原生 + `systemd` 自启 | `docker`, `host_process` | `os=linux`, `env=docker-host`, `gpu=rtx`（如有） | 主动连 `ws://<Kernel>:7071/ws/node` | 按任务动态 `docker run --rm` 切换任意构建镜像（Rust/Python/Node/CUDA）、GPU 推理与隔离压测 |
| **Linux 常驻容器算力池** | Linux (`x86_64` / `arm64`) | Docker Compose 多副本独立容器 | `host_process` | `os=linux`, `env=docker`, `role=pool` | 各容器持独立令牌连 `ws://<Kernel>:7071/ws/node` | 弹性水平扩容并发沙箱、多租户隔离执行、免暴露宿主机 `docker.sock` |
| **轻量 ARM64 / 同机辅助节点** | Linux (`arm64`) | Docker 限额容器（或原生 `systemd`） | `host_process` | `os=linux`, `arch=arm64`, `role=light` | 同机走 `ws://aimp-kernel:7071/ws/node`；跨机走局域网 IP | 7×24 定时巡检、文档整理、轻量调研与脚本任务（严格限制内存避免拖慢控制面） |
| **公网 / 海外 VPS 节点** | Linux (`x86_64` / `arm64`) | Docker 或原生 `systemd` | `host_process` / `docker` | `env=vps`, `net=global` | 经 Tailscale/ZeroTier 虚拟内网或 `wss://` 反代回连 | 需要海外直连依赖/API 的构建、下载与远端探测任务 |

> **极简起步原则**：所有节点跑的都是同一个 `aimp` 二进制，**没有强制的最小机器数**。你可以先只在一台电脑上运行 `aimp kernel serve --with-local-node` 跑通单机流程，后续随时按需把其他机器接入同一集群。

---

### 1.3 `runtimes` 差异与两种 Docker 执行模式

收到任务后，Worker **是在当前容器内部直接跑，还是另外新起一个容器跑**，完全取决于该节点声明的 `runtimes` 以及任务指定的 `runtime_kind`：

| `runtime` 类型 | 执行机制（是否新起容器） | 隔离强度 | 代码/工作区方式 | 典型适用场景 |
| :--- | :--- | :--- | :--- | :--- |
| **`host_process`** | **直接在 Worker 进程所在环境运行**（不新起容器）。若 Worker 本身跑在 Docker 容器里，则**该容器本身就是沙箱** | 宿主机原生较弱（靠独立目录 + Worktree + 监管者）；**跑在常驻 Docker 容器内则具备容器级 CPU/内存硬隔离** | 本地 `git worktree` 零拷贝、受管项目目录或跨节点快照 | 调用本机 Codex/Claude CLI、Git Worktree 编码、DeepSeek Harness、常驻容器池零冷启动执行 |
| **`wsl`** | 在 Windows 节点上**按任务拉起 WSL2 发行版（或 `wslc` 封装容器）执行**，跑完退出回收 | 中（独立 Linux 内核 + `ulimit -v` 内存限额，温启动 ~330ms） | Windows 宿主机独立工作区映射进 Linux，`WSLENV` 自动透传环境变量 | Windows 算力机跑 Linux 工具链（`cargo`/`pytest`/`make`）、防污染宿主机环境 |
| **`docker`** | 在装有 Docker 引擎的**宿主机 Worker** 上**按任务执行 `docker run --rm` 临时起一个全新容器**，跑完即毁 | **最强**（独立根文件系统 + 逐任务 `--cpus` / `--memory` / `--gpus` 硬配额） | 将受管工作区挂载为容器内 `/workspace` | 每个任务需动态切换不同镜像（`rust:1.87` / `python:3.12` / `ubuntu:24.04`）、运行隔离压测 |
| **`mock`** | 内存模拟执行，不启动真实子进程或容器 | 无外部副作用 | 无 | 联调测试、调度压测与 CI 验证 |

> **两种 Docker 用法切勿混淆**：
> 1. **模式一：常驻容器节点（`runtimes = ["host_process"]`，不挂 `/var/run/docker.sock`）**——用 Docker Compose 起 1~N 个 `aimp` 容器，任务**直接在容器内跑**，不套娃起新容器。优点是零冷启动、安全不暴露宿主机 Docker 权限、资源上限由 Compose 控制。
> 2. **模式二：宿主机 Docker Runtime 节点（宿主机直装 `aimp` + `runtimes = ["docker", "host_process"]`）**——任务指定 `runtime_kind = "docker"` 和 `image` 时，Worker 调用宿主机 Docker 引擎**临时拉起指定镜像的新容器，完工即销毁**。优点是镜像高度灵活、支持逐任务独立 CPU/内存/GPU 配额。

---

### 1.4 `--label` / `[node.labels]` 标签体系与区别

`runtimes` 决定节点**能不能以某种隔离方式执行任务**（硬能力），而 `labels`（通过 `aimp-worker.toml` 的 `[node.labels]` 或 CLI `--label key=val` 声明）用于在多台同运行时节点之间做**调度亲和路由**（软/硬筛选标签）。

| 常用标签 Key | 推荐取值示例 | 区分用途与路由场景 |
| :--- | :--- | :--- |
| `os` | `windows` / `macos` / `linux` | 按操作系统派发（例如 Xcode/Swift 仅路由到 `os=macos`，Win32/DirectX 路由到 `os=windows`） |
| `arch` | `x86_64` / `arm64` | 区分架构编译与打包（例如 ARM64 原生构建路由到 `arch=arm64`） |
| `env` | `wsl` / `docker` / `docker-host` / `native` / `vps` | 区分隔离形态（常驻容器 `env=docker` vs 宿主机 Docker 引擎 `env=docker-host` vs WSL2 `env=wsl`） |
| `role` | `primary` / `heavy` / `pool` / `light` | 区分硬件档位（重型编译走 `role=heavy`，轻量 7×24 巡检走 `role=light`） |
| `cli` / `cli_<工具名>` | `cli_codex = "true"`, `cli_agy = "true"`, `cli_claude = "true"` | 标记本机已安装并登录的外部 CLI（**因标签按 `key = value` 精确匹配，多 CLI 共存时请拆成独立开关，勿写成 `cli = "codex,agy"`**） |
| `harness` | `deepseek` / `openai` / `ollama` | 标记该节点配置的本地/直连模型代理特长 |
| `wslc` | `true` | 标记 Windows 节点已安装 `wslc` 容器封装器 |
| `gpu` | `rtx` / `mps` / `none` | 标记具备独立 GPU 或 Apple Silicon 加速的节点（同时在 `[node]` 设置 `gpu_count`） |

---

### 1.5 不同场景走哪份计费？（`toml` API Key vs 订阅套餐速查）

**`wslc` / WSL2 / Docker / HostProcess 都只是执行沙箱，本身不计费**；真正决定走哪份计费通道的是驱动任务的大脑（详见 [多 Agent 协同实战指南](AGENT_HARNESS.md#11-先分清两件常被混淆的事必读)）：

| 场景 | 实际走的计费通道 | 关键注意点 |
| :--- | :--- | :--- |
| **`wslc` / WSL2 / Docker 沙箱编码任务**（`CodingAgent` / `LlmApi`） | **Worker 本机 `aimp-worker.toml` 的 API Key**（如 `DEEPSEEK_API_KEY`） | 由 AIMP 内置 `AgenticCodingWorker` 调模型思考，再把命令放进 `wslc`/Docker 执行 |
| **Codex CLI 任务**（`CliAgent` 托管 `codex`） | **本机 `codex login` 的 ChatGPT 订阅套餐** | 启动该 Worker 时**不要设置余额为 0 的 `OPENAI_API_KEY`**，避免被覆盖走 API 扣费；撞配额墙时自动原地交棒给 `aimp-worker.toml` 的 DeepSeek API 续跑 |
| **Antigravity CLI（`agy`）子任务**（`CliAgent` 托管 `agy -p`） | **本机登录的 Google AI Pro / Ultra 订阅套餐** | 需先在当前登录用户交互执行 `agy` 完成系统钥匙串登录（与桌面端共享 5h/周额度）；撞配额墙同样自动原地交棒给 `aimp-worker.toml` 的 DeepSeek API |
| **Antigravity（Gemini）顶层指挥与派单** | **Google AI Pro / Antigravity 订阅套餐** | 通过 MCP 与 Kernel 通信，不消耗 `GEMINI_API_KEY` |
| **控制面后台 `[supervisor]` 自动拆组与 7×24 审校** | **控制面 `aimp.toml` 的 `[supervisor]` API Key** | Google AI Pro 订阅与 AI Studio API 计费独立、ChatGPT 订阅与 `platform.openai.com` API Credits 独立；后台监工推荐用已充值的直连 API（如 DeepSeek `deepseek-v4-pro` / `deepseek-flash`） |
| **纯命令行构建/单测**（`ShellCommand`） | **0 模型费用** | 直接在目标运行时执行 |

---

## 2. 控制面（Kernel）部署

### 2.1 配置文件 `aimp.toml` 与 4 类密钥分工

先明确控制面 `aimp.toml`（已在 `.gitignore` 中，**严禁提交到 Git**）里 4 类密钥各自的作用（与外部 Antigravity / Codex 订阅账号完全独立）：
- **`[supervisor]` 密钥**：供 `00` 总控规划器、`v2` 迭代规划、**自动审批监管者**及实时余额探测使用；
- **`[models.weak / medium / strong]` 密钥**：供内置并发 Worker 使用（与 `[supervisor]` 同 `provider` + `base_url` 时自动继承）；支持多厂商混搭与 `fallbacks` 跨厂商容灾；
- **`[storage]` 密钥**：供控制面读写 S3 兼容对象存储（MinIO / Silo / Garage / 阿里云 OSS / Hybrid）；
- **`[kernel]` 鉴权与备份密钥**：管理员登录密码（`AIMP_ADMIN_PASSWORD`）、独立节点令牌（推荐在 Web 注册）、备份加密密钥文件（`AIMP_BACKUP_KEY_FILE`）与通知 Webhook（`AIMP_WEBHOOK_URL`）。

基于 [aimp.example.toml](../aimp.example.toml) 准备控制面 `aimp.toml`（支持单厂商或多厂商混搭，下列模型 ID 按你实际接口或中转站 `/v1/models` 填写）：

```toml
[kernel]
bind = "0.0.0.0:7070"                    # 必须监听 0.0.0.0 才能接受其他机器访问
ws_bind = "0.0.0.0:7071"                 # 推荐开启 Web(:7070) / WS(:7071) 双端口分离
db = "/data/aimp-state.db"               # 宿主机原生部署可改为 "aimp-state.db"
audit = "/data/aimp-audit.jsonl"         # 宿主机原生部署可改为 "aimp-audit.jsonl"
admin_password_env = "AIMP_ADMIN_PASSWORD"
heartbeat_timeout_secs = 30
# 节点令牌推荐留空并由 Web「节点运维」逐台签发；如需静态绑定见第 5 节 node_tokens

# 00 总控与自动监工（官方 Google AI Studio 用 "gemini"；走 OpenAI 兼容中转用 "openai_compat" + base_url）
[supervisor]
provider = "gemini"
model = "gemini-2.5-pro"                 # 可替换为你的总控模型 ID
api_key_env = "GEMINI_API_KEY"

# Weak 档（高并发轻量执行）
[models.weak]
provider = "openai_compat"
model = "deepseek-chat"
base_url = "https://api.deepseek.com/v1"
api_key_env = "DEEPSEEK_API_KEY"
max_rpm = 120

# Medium 档（主力开发，限流自动切备用）
[models.medium]
provider = "openai_compat"
model = "gpt-4o"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
max_rpm = 60

[[models.medium.fallbacks]]
provider = "openai_compat"
model = "deepseek-chat"
base_url = "https://api.deepseek.com/v1"
api_key_env = "DEEPSEEK_API_KEY"
max_rpm = 120

# Strong 档（疑难攻坚与升档兜底）
[models.strong]
provider = "openai_compat"
model = "deepseek-reasoner"
base_url = "https://api.deepseek.com/v1"
api_key_env = "DEEPSEEK_API_KEY"
max_rpm = 30

# 对象存储（可选 "local" | "oss" | "hybrid"）
[storage]
backend = "oss"                          # 仅用本机磁盘或挂载目录可改为 "local"
local_dir = "/data/deliverables"
inline_preview_chars = 240
endpoint = "http://<存储机局域网IP>:9000"  # 容器内部勿写 127.0.0.1；阿里云 OSS 填 https://oss-cn-xxx.aliyuncs.com
bucket = "aimp-artifacts"
region = "us-east-1"
prefix = "aimp/deliverables"
access_key_id_env = "AIMP_OSS_ACCESS_KEY_ID"
access_key_secret_env = "AIMP_OSS_ACCESS_KEY_SECRET"
auth_scheme = "s3_v4"                    # 阿里云 OSS 改为 "oss_v4" 且 path_style = false
path_style = true
```

> **提示**：控制面启动后，可随时登录 Web **模型管理（`#/models`）** 直接调整各档模型 ID、`base_url` 与 `fallbacks`，在线点击 **「测试对话」** 验证连通性并一键写回 `aimp.toml`，无需重启容器。

---

### 2.2 API 调用位置与代理 / 直连分流

**控制面与 Worker 各自直连上游 API，Kernel 不转发 Worker 的推理流量**：
- **Kernel 发起**：`[supervisor]` 总控/审批、Web 测试对话、余额探针、Webhook 通知、对象存储读写；
- **Worker 发起**：`[models.weak/medium/strong]` 实际执行与本机外部 CLI（Codex / Claude / Gemini CLI）。

若海外模型（Gemini / OpenAI）需要走代理，同时**国内直连模型（如 DeepSeek）和局域网存储必须绕过代理**，在对应机器或容器环境变量中同时配置 `HTTP_PROXY`、`HTTPS_PROXY` 和 **`NO_PROXY`**（AIMP 底层 `reqwest` 自动识别）：

```bash
HTTP_PROXY=http://<局域网代理IP>:<端口>
HTTPS_PROXY=http://<局域网代理IP>:<端口>
NO_PROXY=127.0.0.1,localhost,aimp-kernel,192.168.0.0/16,10.0.0.0/8,api.deepseek.com,.deepseek.com
no_proxy=127.0.0.1,localhost,aimp-kernel,192.168.0.0/16,10.0.0.0/8,api.deepseek.com,.deepseek.com
```
> **关键注意点**：启用代理时**务必**把局域网网段（含对象存储 IP）与 `api.deepseek.com` 放进 `NO_PROXY`，否则容器访问内网 OSS 或 DeepSeek 会被错送到代理而失败。若使用国内可直连的 OpenAI 兼容聚合中转站，所有端均无需配置代理。

---

### 2.3 Docker 部署纯控制面 Kernel（推荐生产）

GitHub Actions（`.github/workflows/docker-publish.yml`）自动构建 `linux/amd64` 与 `linux/arm64` 双架构官方镜像 `ghcr.io/cairbin/aimpos:latest`（常驻内存约 20–40 MB，内嵌全部 11 页前端，适用于任意 Linux 服务器、ARM64 单板机、NAS Docker 或轻型 VPS），并同步产出离线 `.tar.gz` 导入包（本地离线打包可执行 `./scripts/build-docker-images.sh`）。

**步骤 1：先创建宿主机目录、`aimp.toml` 与备份加密密钥**
```bash
mkdir -p ~/aimp/data ~/aimp/secrets && cd ~/aimp
# 1. 把上一步编辑好的 aimp.toml 放到 ~/aimp/aimp.toml（必须先建文件再启动容器！）
# 2. 拉取镜像（离线环境改用：docker load -i aimp-linux-amd64.tar.gz 或 aimp-linux-arm64.tar.gz）
docker pull ghcr.io/cairbin/aimpos:latest
# 3. 生成控制面备份加密密钥（务必在宿主机外另存一份离线备份，勿放入 data/backups/）
docker run --rm -v "$PWD/secrets:/secrets" ghcr.io/cairbin/aimpos:latest \
  backup keygen --output /secrets/backup.aimp-key
```

**步骤 2：编写 `~/aimp/docker-compose.yml`**（将配置挂在 `/config/aimp.toml`、数据挂在 `/data`，避免嵌套挂载冲突）：
```yaml
services:
  aimp-kernel:
    image: ghcr.io/cairbin/aimpos:latest
    container_name: aimp-kernel
    restart: unless-stopped
    mem_limit: "512m"
    ports:
      - "7070:7070"   # Web 11 页控制台 + REST API + 托管升级轮询端口
      - "7071:7071"   # 独立 WS 端口（节点中继 + 实时日志）
    volumes:
      - ./aimp.toml:/config/aimp.toml
      - ./data:/data
      - ./secrets/backup.aimp-key:/secrets/backup.aimp-key:ro
    environment:
      - RUST_LOG=info
      - AIMP_WS_BIND=0.0.0.0:7071
      - AIMP_ADMIN_PASSWORD=替换为你自己的Web管理员强密码
      - AIMP_BACKUP_KEY_FILE=/secrets/backup.aimp-key
      - AIMP_OSS_ACCESS_KEY_ID=替换为你的OSS_AK
      - AIMP_OSS_ACCESS_KEY_SECRET=替换为你的OSS_SK
      - GEMINI_API_KEY=替换为你的Gemini密钥
      - DEEPSEEK_API_KEY=替换为你的DeepSeek密钥
      - OPENAI_API_KEY=替换为你的OpenAI或中转密钥
      # 需要局域网代理时取消下方注释：
      # - HTTP_PROXY=http://<代理IP>:<端口>
      # - HTTPS_PROXY=http://<代理IP>:<端口>
      # - NO_PROXY=127.0.0.1,localhost,aimp-kernel,192.168.0.0/16,api.deepseek.com,.deepseek.com
      # - no_proxy=127.0.0.1,localhost,aimp-kernel,192.168.0.0/16,api.deepseek.com,.deepseek.com
    command:
      - kernel
      - serve
      - --config
      - /config/aimp.toml
      - --bind
      - 0.0.0.0:7070
    healthcheck:
      test: ["CMD", "curl", "-sf", "http://127.0.0.1:7070/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
```

**步骤 3：启动并体检**
```bash
docker compose up -d
docker exec aimp-kernel aimp doctor --config /config/aimp.toml
```
> 在仓库源码目录使用自带 [docker-compose.yml](../docker-compose.yml) 仅启动纯控制面时，请带上末尾服务名：`docker compose --profile kernel up -d --build kernel`。

---

### 2.4 宿主机原生部署 Kernel（无 Docker 环境）

适合直接在 Linux / macOS / Windows 物理机安装运行：
```bash
# Linux / macOS / WSL2 一键编译安装（Windows PowerShell 使用 .\scripts\install.ps1 -AddToPath）
git clone <你的仓库地址> all_in_my_power && cd all_in_my_power
chmod +x ./scripts/install.sh && ./scripts/install.sh

# 体检并启动（开发单机可附加 --with-local-node；多机生产建议去掉以保持纯控制面）
aimp doctor --config aimp.toml
aimp kernel serve --config aimp.toml --bind 0.0.0.0:7070 --ws-bind 0.0.0.0:7071
```
Windows 主控机需放行防火墙（管理员 PowerShell）：
```powershell
New-NetFirewallRule -DisplayName "AIMP Kernel 7070-7071" -Direction Inbound -Protocol TCP -LocalPort 7070,7071 -Action Allow
```
Linux 宿主机可参考第 3.3 节 `systemd` 模板将 `aimp kernel serve` 注册为系统服务开机自启。

---

### 2.5 Web 端口与 WS 端口分离说明

将 **Web 控制台 / REST API**（`:7070`）与 **WebSocket 通道**（`/ws/node` + `/ws/logs`，`:7071`）拆分监听的优先级为：CLI `--ws-bind` > 环境变量 `AIMP_WS_BIND` > `aimp.toml` `[kernel].ws_bind`。
- 未配置 `ws_bind`（或与 `bind` 相同）时保持单端口兼容；
- 分离后，Web 端口访问 `/ws/node` 或 `/ws/logs` 刻意返回 **`404`**，WS 端口访问 `/api/v1/*` 返回 **`404`**；
- 两个端口共享同一份 `AuthPolicy` 与登录会话；Web 日志流、部署向导与 `--with-local-node` 均自动识别 `ws_port`；**托管升级轮询 `--control-url` 始终填 Web 端口（`7070`）**，而 `kernel_ws_url` 填 **WS 端口（`7071`）**。

---

## 3. 各平台计算节点（Worker）部署实战

> **所有 Worker 共通前置步骤（务必遵守）**：
> 1. **绝不复制控制面 `aimp.toml`、管理员密码或 OSS 密钥到 Worker**——Worker 只需要自己的 `aimp-worker.toml`（仅含 `[models.*]` 和 `[node]`）以及专属的 `AIMP_NODE_TOKEN`。
> 2. 登录 `http://<Kernel_IP>:7070/#/cluster`（**节点运维**）→ 点 **「注册节点」** 为每台机器创建唯一名称，复制**仅显示一次**的独立令牌；上线核对后手动点 **「开放派发」**（也可在同一页点 **「集群部署向导」** 一键生成全部文件与命令）。

---

### 3.1 Windows 节点部署（主力开发机 / WSL2 + `wslc` + Codex + DeepSeek）

#### 场景 A：Windows 主力开发机（Codex CLI + Antigravity MCP + Git Worktree）
适合日常主力机：通过 Antigravity MCP 做上层指挥，同时把本机作为 `host_process` 算力节点运行本机 Codex CLI 与本地 Git Worktree 零拷贝开发。

1. 编译安装 `aimp.exe`（`.\scripts\install.ps1 -AddToPath`）或复制已构建好的 `aimp.exe` 到 `D:\aimp-worker\`。
2. 创建 `D:\aimp-worker\aimp-worker.toml`（配置 DeepSeek / OpenAI 作为 CLI 撞配额墙时的原地交棒兜底模型）：
   ```toml
   [models.weak]
   provider = "openai_compat"
   model = "deepseek-chat"
   base_url = "https://api.deepseek.com/v1"
   api_key_env = "DEEPSEEK_API_KEY"
   max_rpm = 120

   [models.medium]
   provider = "openai_compat"
   model = "deepseek-chat"
   base_url = "https://api.deepseek.com/v1"
   api_key_env = "DEEPSEEK_API_KEY"
   max_rpm = 60

   [models.strong]
   provider = "openai_compat"
   model = "deepseek-reasoner"
   base_url = "https://api.deepseek.com/v1"
   api_key_env = "DEEPSEEK_API_KEY"
   max_rpm = 30

   [node]
   name = "win-main"
   kernel_ws_url = "ws://<Kernel_IP>:7071/ws/node"
   runtimes = ["host_process"]             # 若同时跑 WSL2/wslc 可写 ["host_process", "wsl"]
   max_processes = 6
   workspace_root = "D:/aimp-worker/workspaces"

   [node.labels]
   os = "windows"
   role = "primary"
   # 多 CLI 共存时按工具名拆分独立开关（不要写 cli = "codex,agy"）：
   cli_codex = "true"
   cli_agy = "true"
   ```
3. 启动节点（先用 `where.exe codex`、`where.exe agy` 确认已在 `PATH` 中且各自完成登录；**若用 ChatGPT 订阅额度跑 Codex，请勿在此处设置 `OPENAI_API_KEY`**，避免 Codex 子进程优先走 API Credits）：
   ```powershell
   $env:AIMP_NODE_TOKEN  = "在Web为win-main签发的独立令牌"
   $env:DEEPSEEK_API_KEY = "你的DeepSeek密钥"
   $env:NO_PROXY         = "127.0.0.1,localhost,192.168.0.0/16,api.deepseek.com,.deepseek.com"
   .\aimp.exe node join --config .\aimp-worker.toml
   ```

#### 场景 B：Windows 算力机（DeepSeek Harness + WSL2 / `wslc` 隔离沙箱）
1. 确认本机 WSL2 发行版与 `wslc` 可用：
   ```powershell
   wsl --list --verbose
   where.exe wslc
   ```
   - 当任务指定 `runtime_kind = "wsl"` 且带 `wsl_wrapper = "wslc"` 时，AIMP 自动执行 `wslc exec [--distro <d>] [--workdir <wd>] -- sh -c "<cmd>"`；未指定 `wsl_wrapper` 时走标准 `wsl.exe` 并附带 `ulimit -v` 内存限额与 `WSLENV` 透传。
   - **安全边界提醒**：普通 Supervisor 账号无法自行注入自定义 `wsl_wrapper`（仅管理员/系统任务可用，防止命令注入），普通账号可按 `access.wsl_distros` 授权使用标准 WSL2 发行版。
2. 创建 `D:\aimp-worker\aimp-worker.toml`：
   ```toml
   [models.weak]
   provider = "openai_compat"
   model = "deepseek-chat"
   base_url = "https://api.deepseek.com/v1"
   api_key_env = "DEEPSEEK_API_KEY"
   max_rpm = 120

   [models.medium]
   provider = "openai_compat"
   model = "deepseek-chat"
   base_url = "https://api.deepseek.com/v1"
   api_key_env = "DEEPSEEK_API_KEY"
   max_rpm = 60

   [models.strong]
   provider = "openai_compat"
   model = "deepseek-reasoner"
   base_url = "https://api.deepseek.com/v1"
   api_key_env = "DEEPSEEK_API_KEY"
   max_rpm = 30

   [node]
   name = "win-wsl"
   kernel_ws_url = "ws://<Kernel_IP>:7071/ws/node"
   runtimes = ["host_process", "wsl"]
   max_processes = 6
   workspace_root = "D:/aimp-worker/workspaces"
   gpu_count = 0

   [node.labels]
   os = "windows"
   env = "wsl"
   harness = "deepseek"
   wslc = "true"
   # 若该机同时安装了 Codex CLI，可追加：cli = "codex"
   ```
   > 备选：也可以直接在 WSL2 内部（Ubuntu）按第 3.3 节原生 Linux 方式安装运行 `aimp node join --runtime host --label env=linux`。

#### 场景 C：Windows 开机自动启动（任务计划程序，适配 WSL2）
> **重要**：WSL2 发行版归属于**当前 Windows 用户**，切勿以 `SYSTEM` 系统服务运行，否则找不到 WSL2 发行版；同时必须关闭任务计划程序默认的「72 小时自动终止」限制。

1. 新建 `D:\aimp-worker\start-worker.ps1` 并收紧文件权限：
   ```powershell
   $ErrorActionPreference = "Stop"
   Set-Location "D:\aimp-worker"
   New-Item -ItemType Directory -Force -Path ".\logs" | Out-Null

   $env:AIMP_NODE_TOKEN  = "该节点的独立令牌"
   $env:DEEPSEEK_API_KEY = "你的DeepSeek密钥"
   $env:NO_PROXY         = "127.0.0.1,localhost,192.168.0.0/16,api.deepseek.com,.deepseek.com"
   $env:no_proxy         = $env:NO_PROXY
   $env:RUST_LOG         = "info"

   # 手动更新模式（启用托管升级时可替换为 aimp.exe node managed ...，见 §6.6）
   & ".\aimp.exe" node join --config ".\aimp-worker.toml" *>> ".\logs\worker.log"
   ```
   ```powershell
   icacls "D:\aimp-worker\start-worker.ps1" /inheritance:r /grant:r "${env:USERNAME}:(F)" "Administrators:(F)"
   ```
2. 管理员 PowerShell 一键注册开机自启（含崩溃 1 分钟自动拉起、永不超时杀进程）：
   ```powershell
   $action = New-ScheduledTaskAction `
     -Execute "powershell.exe" `
     -Argument '-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "D:\aimp-worker\start-worker.ps1"' `
     -WorkingDirectory "D:\aimp-worker"
   $trigger = New-ScheduledTaskTrigger -AtStartup
   $trigger.Delay = "PT20S"
   $settings = New-ScheduledTaskSettingsSet `
     -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
     -ExecutionTimeLimit ([TimeSpan]::Zero) `
     -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) -MultipleInstances IgnoreNew
   $cred = Get-Credential -UserName "$env:USERDOMAIN\$env:USERNAME" -Message "输入 Windows 密码以允许开机未登录时运行 WSL2 Worker"

   Register-ScheduledTask -TaskName "AIMP-Worker-win-wsl" `
     -Action $action -Trigger $trigger -Settings $settings `
     -User $cred.UserName -Password $cred.GetNetworkCredential().Password -RunLevel Highest -Force

   # 立即启动并查看日志
   Start-ScheduledTask -TaskName "AIMP-Worker-win-wsl"
   Get-Content "D:\aimp-worker\logs\worker.log" -Tail 50 -Wait
   ```
   *(若使用微软账号 PIN 无本地密码，可将触发器改为 `New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME` 并搭配 `New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive -RunLevel Highest`。)*

---

### 3.2 macOS 节点部署（原生推荐 / Docker 备选）

#### 方式 A：宿主机原生部署（Codex CLI + DeepSeek Harness + Apple 工具链）
1. 一键编译安装：`chmod +x ./scripts/install.sh && ./scripts/install.sh`（确保 `~/.local/bin` 或 `/usr/local/bin` 在 `PATH` 中）。
2. 创建 `~/aimp-worker/aimp-worker.toml`：
   ```toml
   [models.weak]
   provider = "openai_compat"
   model = "deepseek-chat"
   base_url = "https://api.deepseek.com/v1"
   api_key_env = "DEEPSEEK_API_KEY"
   max_rpm = 120

   [models.medium]
   provider = "openai_compat"
   model = "deepseek-chat"
   base_url = "https://api.deepseek.com/v1"
   api_key_env = "DEEPSEEK_API_KEY"
   max_rpm = 60

   [models.strong]
   provider = "openai_compat"
   model = "deepseek-reasoner"
   base_url = "https://api.deepseek.com/v1"
   api_key_env = "DEEPSEEK_API_KEY"
   max_rpm = 30

   [node]
   name = "mac-studio"
   kernel_ws_url = "ws://<Kernel_IP>:7071/ws/node"
   runtimes = ["host_process"]
   max_processes = 6
   workspace_root = "/Users/<你的用户名>/aimp-worker/workspaces"

   [node.labels]
   os = "macos"
   arch = "arm64"                         # Intel Mac 改为 "x86_64"
   cli = "codex"
   harness = "deepseek"
   ```
3. 手动验证连通：
   ```bash
   export AIMP_NODE_TOKEN="在Web为mac-studio签发的独立令牌"
   export DEEPSEEK_API_KEY="你的DeepSeek密钥"
   export NO_PROXY="127.0.0.1,localhost,192.168.0.0/16,api.deepseek.com,.deepseek.com"
   aimp node join --config ~/aimp-worker/aimp-worker.toml
   ```
4. **macOS 开机自启（`launchd` LaunchAgent）**：创建 `~/Library/LaunchAgents/com.aimp.worker.plist`（按实际路径与密钥修改，并用 `chmod 600` 保护）：
   ```xml
   <?xml version="1.0" encoding="UTF-8"?>
   <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
   <plist version="1.0">
   <dict>
     <key>Label</key><string>com.aimp.worker</string>
     <key>WorkingDirectory</key><string>/Users/<你的用户名>/aimp-worker</string>
     <key>ProgramArguments</key>
     <array>
       <string>/usr/local/bin/aimp</string>
       <string>node</string>
       <string>join</string>
       <string>--config</string>
       <string>/Users/<你的用户名>/aimp-worker/aimp-worker.toml</string>
     </array>
     <key>EnvironmentVariables</key>
     <dict>
       <key>PATH</key><string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin</string>
       <key>RUST_LOG</key><string>info</string>
       <key>AIMP_NODE_TOKEN</key><string>你的独立节点令牌</string>
       <key>DEEPSEEK_API_KEY</key><string>你的DeepSeek密钥</string>
       <key>NO_PROXY</key><string>127.0.0.1,localhost,192.168.0.0/16,api.deepseek.com,.deepseek.com</string>
     </dict>
     <key>RunAtLoad</key><true/>
     <key>KeepAlive</key><true/>
     <key>StandardOutPath</key><string>/Users/<你的用户名>/aimp-worker/worker.log</string>
     <key>StandardErrorPath</key><string>/Users/<你的用户名>/aimp-worker/worker.log</string>
   </dict>
   </plist>
   ```
   ```bash
   chmod 600 ~/Library/LaunchAgents/com.aimp.worker.plist
   launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.aimp.worker.plist
   ```
   > macOS 可用内存按空闲页与非活跃页合计估算；若需启用 Docker 容器任务，也可安装 OrbStack / Docker Desktop 并将 `runtimes` 扩展为 `["host_process", "docker"]`。

#### 方式 B：macOS Docker 容器方式
如只想在 macOS 上起隔离 Linux 容器节点（不调用 macOS 原生 Xcode/Codex CLI），直接套用下方 **3.3 方式 A** 的 Docker Compose 即可（`ghcr.io/cairbin/aimpos:latest` 自动匹配 Apple Silicon ARM64）。

---

### 3.3 Linux 节点部署（x86_64 & ARM64 通用，支持 3 种模式）

#### 方式 A：Docker Compose 常驻容器算力池（推荐多并发隔离，免暴露 `docker.sock`）
每个容器本身即独立沙箱（`runtimes = ["host_process"]`，任务直接在容器内跑，不套娃起新容器），**每个容器必须注册独立节点名和独立令牌（切勿用 `--scale` 复制同一身份）**：

1. 准备 `aimp-worker.toml`（所有副本共用模型配置，节点名由启动命令 `--name` 分别覆盖）：
   ```toml
   [models.weak]
   provider = "openai_compat"
   model = "deepseek-chat"
   base_url = "https://api.deepseek.com/v1"
   api_key_env = "DEEPSEEK_API_KEY"
   max_rpm = 120

   [models.medium]
   provider = "openai_compat"
   model = "deepseek-chat"
   base_url = "https://api.deepseek.com/v1"
   api_key_env = "DEEPSEEK_API_KEY"
   max_rpm = 60

   [models.strong]
   provider = "openai_compat"
   model = "deepseek-reasoner"
   base_url = "https://api.deepseek.com/v1"
   api_key_env = "DEEPSEEK_API_KEY"
   max_rpm = 30

   [node]
   name = "linux-pool"
   kernel_ws_url = "ws://<Kernel_IP>:7071/ws/node"
   runtimes = ["host_process"]
   max_processes = 4
   workspace_root = "/data/workspaces"

   [node.labels]
   os = "linux"
   env = "docker"
   role = "pool"
   ```
2. 编写 `docker-compose.worker.yml`（可通过 Web **集群部署向导** 一键生成任意副本数；下例为 2 副本，把令牌放进本机未入库的 `.env`）：
   ```yaml
   services:
     worker-1:
       image: ghcr.io/cairbin/aimpos:latest
       restart: unless-stopped
       cpus: "2.0"
       mem_limit: "2g"
       volumes:
         - ./aimp-worker.toml:/config/aimp-worker.toml:ro
       environment:
         - RUST_LOG=info
         - AIMP_NODE_TOKEN=${AIMP_NODE_TOKEN_1:?Set AIMP_NODE_TOKEN_1}
         - DEEPSEEK_API_KEY=${DEEPSEEK_API_KEY:-}
         - NO_PROXY=127.0.0.1,localhost,192.168.0.0/16,api.deepseek.com,.deepseek.com
       command: ["node", "join", "--config", "/config/aimp-worker.toml", "--name", "linux-1"]

     worker-2:
       image: ghcr.io/cairbin/aimpos:latest
       restart: unless-stopped
       cpus: "2.0"
       mem_limit: "2g"
       volumes:
         - ./aimp-worker.toml:/config/aimp-worker.toml:ro
       environment:
         - RUST_LOG=info
         - AIMP_NODE_TOKEN=${AIMP_NODE_TOKEN_2:?Set AIMP_NODE_TOKEN_2}
         - DEEPSEEK_API_KEY=${DEEPSEEK_API_KEY:-}
         - NO_PROXY=127.0.0.1,localhost,192.168.0.0/16,api.deepseek.com,.deepseek.com
       command: ["node", "join", "--config", "/config/aimp-worker.toml", "--name", "linux-2"]
   ```
   ```bash
   docker compose -f docker-compose.worker.yml up -d
   ```

#### 方式 B：Linux 宿主机原生部署 + `systemd`（适合开启 `--runtime docker` 按任务换镜像 / 直通 GPU）
当你需要节点具备 **`docker` 运行时**（每个任务按镜像临时 `docker run --rm` 跑完即毁）或直通本机 NVIDIA GPU / 系统工具链时，直接装在宿主机：

```bash
# 获取二进制（方式 1：源码编译安装）
./scripts/install.sh
# 获取二进制（方式 2：零编译，直接从官方镜像提取对应架构二进制！）
docker create --name aimp-tmp ghcr.io/cairbin/aimpos:latest && \
  sudo docker cp aimp-tmp:/usr/local/bin/aimp /usr/local/bin/aimp && \
  docker rm aimp-tmp && sudo chmod +x /usr/local/bin/aimp
```
配置 `aimp-worker.toml` 开启 `runtimes = ["docker", "host_process"]`（如有 GPU 则设 `gpu_count = 1`，Worker 每 10 秒通过 `nvidia-smi` 上报利用率），将令牌放进受限环境文件 `/etc/aimp-worker.env`（`chmod 600`），并注册 `systemd`：
```bash
sudo tee /etc/systemd/system/aimp-worker.service >/dev/null <<'EOF'
[Unit]
Description=AIMP Compute Worker
After=network-online.target docker.service
Wants=network-online.target

[Service]
Type=simple
User=aimp
WorkingDirectory=/opt/aimp-worker
EnvironmentFile=/etc/aimp-worker.env
ExecStart=/usr/local/bin/aimp node join --config /opt/aimp-worker/aimp-worker.toml --name linux-docker-host
Restart=always
RestartSec=5

[Install]
WantedBy=multi-user.target
EOF

sudo systemctl daemon-reload
sudo systemctl enable --now aimp-worker
sudo journalctl -u aimp-worker -f
```
> 若启用 `docker` 运行时，请确保运行该服务的 Linux 用户已加入 `docker` 用户组（`sudo usermod -aG docker <user>`）。

#### 方式 C：与 Kernel 部署在同一台 Linux 主机（含 ARM64 单板机 / 小内存设备）
如果把一个轻量 Worker 和 `aimp-kernel` 跑在同一台主机上，有两个关键要点：
1. **容器内网直连，避免 Hairpin NAT 丢包**：将 Worker 放进与 `aimp-kernel` 同一个 Docker Compose 网络中，`kernel_ws_url` 直接写容器名 **`ws://aimp-kernel:7071/ws/node`**（不要绕宿主机局域网 IP，否则部分 Linux 防火墙/网桥会静默丢包导致握手一直挂起）。
2. **严格限制 Worker 内存与并发**：小内存设备务必给 Worker 容器加 `mem_limit: "768m"` 或 `"1g"`、`cpus: "1.5"` 及 `max_processes = 2`，并打上 `role = "light"` 标签，防止编译任务 OOM 把同机控制面拖垮。

---

### 3.4 跨公网 / 云服务器（VPS）节点接入
- **最推荐（零暴露公网端口）**：在控制面主机与云主机安装 **Tailscale / ZeroTier**，云主机节点直接连接控制面虚拟内网 IP（`ws://100.x.x.x:7071/ws/node`）。
- **域名反代**：用 Caddy / Nginx / Cloudflare Tunnel 将 `:7070` 与 `:7071` 分别反代为 `https://aimp.example.com` 与 `wss://ws.aimp.example.com/ws/node`，务必开启管理员密码与独立节点令牌。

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
- 在“策略与定时”启用自动通知和“推送节点离线告警”，或设置 `[notifications].notify_on_node_offline = true` 并配置 Webhook。默认关闭。正常派发的独立节点失去最后一个连接，内核判离线 10 秒后仍未重连才会推送 `node_offline`。短暂重连、维护和停用会静默。发生心跳超时时，10 秒从超时判定后开始计算。
- **单任务执行护栏与防卡死策略（UI 可配、支持无上限）**：管理员可在 Web **策略与定时**（`#/automation`）顶部直接配置 `单任务防卡死超时`（默认 30 分钟，含 `verify_commands` 超时）、`单任务 Token 上限`（默认无上限 `0`）、`CodingAgent 最大轮次`（默认 12 轮）、`重复动作熔断阈值`（默认 3 次）与 `安全拒绝熔断阈值`（默认 3 次）。所有限额均支持勾选 **无上限（`0`）**，通过 `/api/v1/admin/operations` 持久化到 SQLite `meta.operations_v1` 并写入审计链；保存后无需重启 Kernel，自动作用于后续新派发任务以及失败任务的「重试」。即便设为全无上限，CodingAgent 内部的无进展停滞检测器仍会在连续 3 轮无实质代码或错误推进时自动升级模型或止损。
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

下例适合逐步接入多机集群。控制面运行在独立的轻量主机或容器上，对象存储单独部署。为各台算力机分别分配独立口令，保留原来的管理员设置。将示例合并到现有配置时替换相应的账号块，避免重复声明同一个 ID。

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

1. 控制面主机只启动 `kernel` 服务，持久化 SQLite、审计文件和配置。对象存储（如 S3/MinIO/Silo）凭据只提供给控制面。未配置任何身份时 CLI 仅允许回环监听。跨机器传输请使用受保护的网络或 HTTPS/WSS 反代。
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

**多机存储建议**。控制面独自连接局域网或云端私有对象存储，沿用 `[storage]` 的 `local`、`oss` 或 `hybrid`。使用 `local` 时，可把网络共享目录挂载到 Kernel 的 `local_dir`。使用 S3 兼容 OSS 时，Supervisor 工作区对象自动隔离位于原 prefix 下的 `users/<user_id>/workspaces/v1/`（同时兼容读取历史 `_aimp_workspaces/v1/` 路径）。Worker 通过已认证的 WebSocket 传输文件，无需对象存储凭据。开启前确认整个前缀没有公开读权限，并通过可信网络或 WSS 传输。切换存储后端或前缀前，需同时迁移工作区对象与 SQLite，交付物迁移功能不会单独搬运这些快照。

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

在 Web 控制台进入 **集群与治理 → 节点运维**（`#/cluster`），点击 **「集群部署向导」** 即可免手写生成各平台节点的配置与启动命令：
1. 选择目标机器预设：
   - **Windows 主力机**（`win_main`：`Host` + Codex CLI + Antigravity）
   - **macOS 主力机**（`macos`：`Host` + Codex + DeepSeek Harness）
   - **Linux Docker 算力池**（`linux_docker_pool`：生成 `aimp-worker.toml` 与每个容器使用独立名称和令牌的 Compose）
   - **Windows WSL2 / `wslc` 节点**（`win_wsl`：`host,wsl` 双运行时与 `env=wsl` 标签）
   - **通用轻量控制面容器**（`pi_synology_kernel`：免 `git clone` Compose 与 `amd64`/`arm64` 拉取及离线导入命令）
2. 填写内核局域网主机 IP、节点名、副本数与可选标签；若内核已启用 `--ws-bind` 双端口分离，向导会自动将 Web 与 WS 端口分别填入生成产物。勾选 **「托管更新模式」（`managed_updates`）** 时，向导自动切换为 `aimp node managed` 命令并为 Docker 容器池追加逐容器独立状态目录（`./managed/worker-{index}:/data/.aimp-managed`）与只读发布目录挂载。
3. 控制面与对象存储分机部署时，向导中的存储端点应填写对象存储机地址，例如 `http://storage.lan:9000`。留空使用本地存储。启用 OSS 时还须核对 bucket、前缀和凭据。Web 与 WS 同端口只映射一次，TLS 地址需要自行配置反向代理。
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

## 8. 上线验收与常见排障清单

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

### 常见排障速查

| 现象 | 常见根因 | 排查与解决 |
| :--- | :--- | :--- |
| Worker 日志报 `HTTP error: 404 Not Found` | Kernel 开启了双端口分离（`7070` / `7071`），但 Worker 仍连向 Web 端口 `7070` | 将 `aimp-worker.toml` 的 `kernel_ws_url` 改为 `ws://<Kernel_IP>:7071/ws/node` |
| 同机 Docker Worker 日志卡在 `Model Tier ...` 无反应，Kernel 无记录 | 同机容器绕宿主机局域网 IP 触发 Hairpin NAT / 防火墙静默丢包 | 将 Worker 放入与 `aimp-kernel` 同一 Docker 网络，改用 `ws://aimp-kernel:7071/ws/node` |
| 容器内 `curl /ws/node` 返回 `101 Switching Protocols`，但 Kernel 仍未注册节点 | 令牌绑定的节点名与 Worker 的 `--name` / `aimp-worker.toml` `name` 不一致（或节点已停用） | 核对 Web「节点运维」里的精确节点名称与状态，确保逐字一致 |
| 启用代理后内网 OSS 超时或 DeepSeek 被绕到海外代理 | 未配置 `NO_PROXY` | 在环境变量中设置 `NO_PROXY=127.0.0.1,localhost,aimp-kernel,192.168.0.0/16,api.deepseek.com,.deepseek.com` |
| Windows 开机自启 Worker 找不到 WSL2 发行版或 3 天后被杀 | 任务以 `SYSTEM` 运行或保留了计划任务默认 72 小时限制 | 改为以当前 Windows 用户身份运行并设 `-ExecutionTimeLimit ([TimeSpan]::Zero)` |
