# AIMP 多机与容器部署实战手册（v0.1.0）

本手册指导你把 AIMP 从 GitHub 拉取并部署到 **主控机 + 多台物理机 / WSL2 / 局域网 NAS Docker / 云主机**，同时配置 **RBAC 双角色鉴权、NAS Silo / OSS 对象存储、7×24 定时自治与 Webhook 通知**。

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
- **`[kernel]` `auth_token` / `readonly_token` 与 `[notifications]` `webhook_url`（可选）**：分别用于多机集群 RBAC 门禁鉴权（管理员 vs 只读观察者）与飞书/钉钉/企微推送通知。

基于 [aimp.example.toml](../aimp.example.toml) 编辑 `aimp.toml`：

```toml
[kernel]
bind = "0.0.0.0:7070"                    # 必须监听 0.0.0.0 才能接受其他机器连接
db = "aimp-state.db"
audit = "aimp-audit.jsonl"
# 强烈建议多机部署开启双角色 RBAC：
auth_token = "请替换为管理员与节点接入强密码"
readonly_token = "可选：给团队只读围观网页的密码"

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

> **子节点配置文件极简原则**：子节点不需要 SQLite、不需要 OSS 密钥，只需提供 `[models]` 密钥（甚至可通过主控机热同步覆盖）。

### 方式 A：局域网 Windows / Linux / macOS 物理机
```bash
git clone <你的 GitHub 仓库地址> all_in_my_power
cd all_in_my_power
./scripts/install.sh   # Windows 用 .\scripts\install.ps1

# 加入集群（按机器特长打 --label 标签）
aimp node join --config aimp.toml \
  --kernel ws://<主控机局域网IP>:7070/ws/node \
  --auth-token "你的管理员强密码" \
  --name gpu-workstation \
  --runtime host,docker \
  --label gpu=rtx --label role=heavy
```

### 方式 B：Windows 本机或远程机的 WSL2 节点
- **Windows 侧托管 WSL2**：
  ```powershell
  aimp node join --config aimp.toml \
    --kernel ws://<主控机IP>:7070/ws/node \
    --auth-token "你的管理员强密码" \
    --name wsl-sandbox \
    --runtime wsl,host \
    --label env=wsl
  ```
- **或直接在 WSL2 内部跑原生 Linux 节点**：在 Ubuntu 里执行 `./scripts/install.sh` 后运行 `aimp node join --kernel ws://<Windows宿主机IP>:7070/ws/node --runtime host --label env=linux`。

### 方式 C：局域网 NAS / Linux 服务器用 Docker Compose 一键拉起多容器集群（推荐！）
仓库根目录已内置 [Dockerfile](../Dockerfile) 与 [docker-compose.yml](../docker-compose.yml)：

1. 在 NAS / Linux 机器拉取代码并准备只含 `[models]` 的 `aimp.toml`；
2. 一行命令横向拉起 **4 个独立资源配额（每容器 2 核 / 2GB）的常驻 Worker 容器** 连回你的主控机：
   ```bash
   KERNEL_WS_URL="ws://<主控机局域网IP>:7070/ws/node" \
   AIMP_AUTH_TOKEN="你的管理员强密码" \
   WORKER_ROLE="nas" \
   docker compose up -d --build --scale worker=4 worker
   ```
3. 如果想把 **Kernel 主控面本身也部署在 NAS 上** 7×24 常驻开机：
   ```bash
   AIMP_AUTH_TOKEN="你的管理员强密码" \
   AIMP_READONLY_TOKEN="只读密码" \
   docker compose --profile kernel up -d --build --scale worker=2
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

## 5. Web 控制台管理密码登录门禁（防局域网/公网未授权访问）

在 `aimp.toml` 的 `[kernel]` 段配置 `admin_password`（或环境变量 `AIMP_ADMIN_PASSWORD`，也可用 CLI `--admin-password`）：
```toml
[kernel]
admin_password = "你的强管理密码"       # 或 admin_password_env = "AIMP_ADMIN_PASSWORD"
readonly_token = "只读访客口令"         # 可选：输入此口令仅能查看，写接口返回 403
```
开启后：
- 浏览器访问 `http://<IP>:7070/` 将立即弹出 **全屏登录验证门禁**，未登录前所有 `/api/v1/*` 返回 `401`，不泄露任何集群数据；
- 验证通过后内核下发 **派生 SHA-256 的 `HttpOnly; SameSite=Lax` Cookie（`aimp_session`）**，Cookie 中绝不保存明文密码；
- 顶部栏自动显示 **「退出登录」** 按钮，一键注销会话并重新锁屏；
- 远程计算节点 (`aimp node join --auth-token`) 与 MCP Server 仍复用同一个管理员口令；
- 登录后的 Web 工作台采用 **React + TypeScript + Tailwind 左侧导航多页面架构**（8 个独立页面：`团队指挥`、`任务中心`、`产物中心`、`模型管理`、`节点与压测`、`定时与通知`、`存储与体检`、`日志与审计`）；
- 在 **「模型管理」** 页可一键套用 DeepSeek / OpenAI / Anthropic / Gemini / OpenRouter / 硅基流动 / Ollama / vLLM 预设、管理各档位主备容灾链、安全更新 API Key（可选同步写回本地 `aimp.toml`），并直接执行单模型实时对话测速；
- Antigravity 插件 (`aimp mcp serve`) 自动读取 `aimp.toml` 的 `admin_password` 或环境变量 `AIMP_ADMIN_PASSWORD`，无需手动重复配置密钥即可在 3 页签侧边栏实时监控、审批与快捷下发任务。

---

## 6. 通用产物在 NAS Silo OSS / 本地目录的存放结构

当任务生成真实文件（`.rs`、`.toml`、`.py`、`.json`、`.png`、`.exe` 等）或总结报告时，内核自动按以下结构归档到你配置的 ObjectStore（如 `oss://testaimp/aimp/deliverables`）：
```text
<prefix>/<graph短ID>_<项目名>/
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
