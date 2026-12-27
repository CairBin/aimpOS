# AIMP 多机与容器部署实战手册（v0.1.0）

本手册指导你把 AIMP 从 GitHub 拉取并部署到 **主控机 + 多台物理机 / WSL2 / 局域网 NAS Docker / 云主机**，同时配置 **RBAC 双角色鉴权、NAS Silo / OSS 对象存储、7×24 定时自治与 Webhook 通知**。

---

## 1. 部署拓扑总览

- **1 台主控机（Kernel）**：运行 `aimp kernel serve`，负责 DAG 调度、SQLite 状态机、Web 工作台、Silo/OSS 归档与监管审计，监听 `0.0.0.0:7070`。
- **N 台计算节点（Node）**：运行 `aimp node join`，通过 **反向 WebSocket（`ws://<Kernel_IP>:7070/ws/node`）** 主动连回主控机。**子节点无需公网 IP，无需配置入站端口映射。**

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

## 5. 上线验收清单

在每台新部署的机器上依次执行：
```bash
# 1. 全项体检（配置脱敏 + 实时余额 + OSS 读写探针 + Git/Docker/WSL + SQLite + SHA-256 审计链）
aimp doctor --config aimp.toml

# 2. 真实隔离容器并发压测（可换 --runtime wsl / docker / host）
aimp bench --runtime wsl --concurrency 4 --iterations 6 --memory-mb 256
```
全部 `PASS` 且在 Web 控制台 `内核运维页` 看到所有节点在线及标签正确显示，即表示集群就绪。
