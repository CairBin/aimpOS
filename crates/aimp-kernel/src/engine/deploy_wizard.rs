//! Cluster Deployment Wizard: generates per-machine configuration files, Docker Compose
//! templates, and OS-specific startup commands without ever exposing live secrets.
use super::{detect_lan_ip, KernelEngine};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeployWizardPreset {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub os_hint: String,
    pub default_node_name: String,
    pub default_runtimes: Vec<String>,
    pub default_labels: BTreeMap<String, String>,
    pub default_scale: u32,
    pub default_max_processes: u32,
    pub default_gpu_count: u32,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DeployWizardRequest {
    #[serde(default = "default_profile")]
    pub profile: String,
    #[serde(default)]
    pub node_name: Option<String>,
    #[serde(default)]
    pub kernel_host: Option<String>,
    #[serde(default)]
    pub storage_endpoint: Option<String>,
    #[serde(default)]
    pub web_port: Option<u16>,
    #[serde(default)]
    pub ws_port: Option<u16>,
    #[serde(default)]
    pub use_tls: bool,
    #[serde(default)]
    pub managed_updates: bool,
    #[serde(default)]
    pub runtimes: Option<Vec<String>>,
    #[serde(default)]
    pub labels: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub scale: Option<u32>,
    #[serde(default)]
    pub gpu_count: Option<u32>,
    #[serde(default)]
    pub max_processes: Option<u32>,
}

fn default_profile() -> String {
    "win_main".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneratedConfigFile {
    pub filename: String,
    pub language: String,
    pub description: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneratedCommand {
    pub title: String,
    pub os: String,
    pub shell: String,
    pub command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeployWizardBundle {
    pub profile: String,
    pub summary: String,
    pub kernel_web_url: String,
    pub kernel_ws_url: String,
    pub files: Vec<GeneratedConfigFile>,
    pub commands: Vec<GeneratedCommand>,
    pub checklist: Vec<String>,
}

pub fn deploy_wizard_presets() -> Vec<DeployWizardPreset> {
    vec![
        DeployWizardPreset {
            id: "win_main".into(),
            title: "Windows 主力机（Antigravity + Codex）".into(),
            subtitle: "本机 Host 运行 Codex CLI 与本地 Git Worktree，适合核心代码开发与 GUI 联调"
                .into(),
            os_hint: "Windows 11 / PowerShell".into(),
            default_node_name: "win-main".into(),
            default_runtimes: vec!["host_process".into()],
            default_labels: BTreeMap::from([
                ("role".into(), "primary".into()),
                ("os".into(), "windows".into()),
                ("cli".into(), "codex".into()),
            ]),
            default_scale: 1,
            default_max_processes: 6,
            default_gpu_count: 0,
        },
        DeployWizardPreset {
            id: "macos".into(),
            title: "macOS 主力机（Codex + DeepSeek）".into(),
            subtitle: "macOS 原生 Host 节点，执行 Codex CLI、Swift/Rust/Node 构建与并发子任务"
                .into(),
            os_hint: "macOS / zsh".into(),
            default_node_name: "mac-main".into(),
            default_runtimes: vec!["host_process".into()],
            default_labels: BTreeMap::from([
                ("os".into(), "macos".into()),
                ("cli".into(), "codex".into()),
            ]),
            default_scale: 1,
            default_max_processes: 6,
            default_gpu_count: 0,
        },
        DeployWizardPreset {
            id: "linux_docker_pool".into(),
            title: "Linux 服务器（Docker 多容器算力池）".into(),
            subtitle: "通过 Docker Compose 一键横向扩缩多个资源隔离的 Worker 容器（2 核 / 2GB）"
                .into(),
            os_hint: "Linux / Docker Compose".into(),
            default_node_name: "docker-worker".into(),
            default_runtimes: vec!["host_process".into()],
            default_labels: BTreeMap::from([
                ("env".into(), "docker".into()),
                ("role".into(), "worker".into()),
            ]),
            default_scale: 4,
            default_max_processes: 4,
            default_gpu_count: 0,
        },
        DeployWizardPreset {
            id: "win_wsl".into(),
            title: "Windows 算力机（WSL2 + Codex + DeepSeek）".into(),
            subtitle: "同时提供宿主机与 WSL2 Linux 隔离沙箱，兼顾 Linux 构建测试与 Codex 编码"
                .into(),
            os_hint: "Windows + WSL2".into(),
            default_node_name: "win-wsl".into(),
            default_runtimes: vec!["host_process".into(), "wsl".into()],
            default_labels: BTreeMap::from([
                ("env".into(), "wsl".into()),
                ("cli".into(), "codex".into()),
            ]),
            default_scale: 1,
            default_max_processes: 6,
            default_gpu_count: 0,
        },
        DeployWizardPreset {
            id: "pi_synology_kernel".into(),
            title: "树莓派 / 群晖 NAS（纯控制面 Kernel）".into(),
            subtitle: "7×24 常驻控制面 Docker 容器（Web 7070 + WS 7071，约 20–40 MB 内存）".into(),
            os_hint: "Raspberry Pi ARM64 / Synology x86_64".into(),
            default_node_name: "aimp-kernel".into(),
            default_runtimes: vec![],
            default_labels: BTreeMap::new(),
            default_scale: 1,
            default_max_processes: 0,
            default_gpu_count: 0,
        },
    ]
}

fn kernel_host(raw: &str) -> Result<String, String> {
    let address = raw
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw);
    if let Ok(ip) = address.parse::<std::net::Ipv6Addr>() {
        return Ok(format!("[{ip}]"));
    }
    if raw.len() > 253
        || !raw.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err("Kernel 地址只接受 IP 或主机名，请单独填写端口".into());
    }
    Ok(raw.to_string())
}

fn storage_origin(raw: &str) -> Result<String, String> {
    let message = "NAS 端点需为 HTTP(S) 地址，可包含端口，请勿包含凭据、路径或查询串";
    let url = reqwest::Url::parse(raw).map_err(|_| message)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port() == Some(0)
        || raw.chars().any(|c| c.is_control())
    {
        return Err(message.into());
    }
    kernel_host(url.host_str().unwrap_or_default())?;
    Ok(url.origin().ascii_serialization())
}

impl KernelEngine {
    pub fn generate_deploy_wizard(
        &self,
        req: DeployWizardRequest,
    ) -> Result<DeployWizardBundle, String> {
        let presets = deploy_wizard_presets();
        let preset = presets
            .iter()
            .find(|p| p.id == req.profile)
            .ok_or_else(|| "未知的部署模板".to_string())?;

        let web_bind = self.inner.public_bind_addr.read().unwrap().clone();
        let detected_web_port = web_bind
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .unwrap_or(7070);
        let (detected_ws_port, separated) = self.ws_endpoint_info();
        let web_port = req.web_port.unwrap_or(detected_web_port);
        let ws_port = req
            .ws_port
            .or(detected_ws_port.filter(|_| separated))
            .unwrap_or(web_port);
        if web_port == 0 || ws_port == 0 {
            return Err("端口必须在 1 到 65535 之间".into());
        }

        let default_host = detect_lan_ip().unwrap_or_else(|| "192.168.1.10".to_string());
        let host = kernel_host(
            req.kernel_host
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&default_host),
        )?;

        let http_scheme = if req.use_tls { "https" } else { "http" };
        let ws_scheme = if req.use_tls { "wss" } else { "ws" };
        let kernel_web_url = format!("{http_scheme}://{host}:{web_port}");
        let kernel_ws_url = format!("{ws_scheme}://{host}:{ws_port}/ws/node");

        let node_name = req
            .node_name
            .as_deref()
            .unwrap_or(&preset.default_node_name);
        if !aimp_proto::valid_account_name(node_name)
            || !aimp_proto::valid_workspace_name(node_name)
            || node_name.starts_with('-')
        {
            return Err("节点名无效，请使用 1 到 64 位字母、数字、下划线、点或短横线".into());
        }
        let mut runtimes = req
            .runtimes
            .unwrap_or_else(|| preset.default_runtimes.clone());
        for runtime in &mut runtimes {
            *runtime = match runtime.trim().to_ascii_lowercase().as_str() {
                "host_process" | "host" => "host_process",
                "wsl" | "wsl2" => "wsl",
                "docker" => "docker",
                "mock" => "mock",
                _ => return Err("未知的节点运行时".into()),
            }
            .to_owned();
        }
        if runtimes.is_empty() && preset.id != "pi_synology_kernel" {
            return Err("至少选择一种运行时".into());
        }
        let labels = req.labels.unwrap_or_else(|| preset.default_labels.clone());
        let scale = req.scale.unwrap_or(preset.default_scale).clamp(1, 32);
        let max_processes = req
            .max_processes
            .unwrap_or(preset.default_max_processes.max(1))
            .clamp(1, 64);
        let gpu_count = req.gpu_count.unwrap_or(preset.default_gpu_count).min(16);

        let rt_list = runtimes
            .iter()
            .map(|r| format!("\"{r}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let labels_toml = if labels.is_empty() {
            String::new()
        } else {
            let mut s = String::from("\n[node.labels]\n");
            for (k, v) in &labels {
                if k.trim().is_empty()
                    || v.trim().is_empty()
                    || k.chars().chain(v.chars()).any(char::is_control)
                {
                    return Err("标签键值不能为空或包含控制字符".into());
                }
                s.push_str(&format!(
                    "{} = {}\n",
                    serde_json::json!(k),
                    serde_json::json!(v)
                ));
            }
            s
        };
        let runtime_arg = runtimes.join(", ");

        let worker_toml = format!(
            r#"# AIMP Worker Node Configuration ({node_name})
# Generated by AIMP Cluster Deployment Wizard — keep real API keys in environment variables!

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
name = "{node_name}"
kernel_ws_url = "{kernel_ws_url}"
workspace_root = "aimp-workspaces"
runtimes = [{rt_list}]
max_processes = {max_processes}
gpu_count = {gpu_count}{labels_toml}"#
        );

        if preset.id == "pi_synology_kernel" {
            let storage = if let Some(endpoint) = req
                .storage_endpoint
                .as_deref()
                .map(str::trim)
                .filter(|e| !e.is_empty())
            {
                let origin = storage_origin(endpoint)?;
                format!(
                    r#"[storage]
backend = "oss"
local_dir = "deliverables"
inline_preview_chars = 240
endpoint = "{origin}"
bucket = "testaimp"
region = "us-east-1"
prefix = "aimp/deliverables"
access_key_id_env = "AIMP_OSS_ACCESS_KEY_ID"
access_key_secret_env = "AIMP_OSS_ACCESS_KEY_SECRET"
auth_scheme = "s3_v4"
path_style = true
"#
                )
            } else {
                r#"[storage]
backend = "local"
local_dir = "deliverables"
"#
                .to_string()
            };
            let extra_port = if ws_port == web_port {
                String::new()
            } else {
                format!(
                    r#"
      - "{ws_port}:{ws_port}""#
                )
            };
            let kernel_toml = format!(
                r#"# AIMP Pure Control-Plane Kernel Configuration (Raspberry Pi ARM64 / Synology NAS)
[kernel]
bind = "0.0.0.0:{web_port}"
ws_bind = "0.0.0.0:{ws_port}"
db = "aimp-state.db"
audit = "aimp-audit.jsonl"
admin_password_env = "AIMP_ADMIN_PASSWORD"
heartbeat_timeout_secs = 30

[supervisor]
provider = "openai_compat"
model = "deepseek-chat"
base_url = "https://api.deepseek.com/v1"
api_key_env = "DEEPSEEK_API_KEY"

{storage}"#
            );
            let compose_yml = format!(
                r#"services:
  aimp-kernel:
    image: ghcr.io/cairbin/aimpos:latest
    container_name: aimp-kernel
    restart: unless-stopped
    mem_limit: "512m"
    ports:
      - "{web_port}:{web_port}"{extra_port}
    volumes:
      - ./aimp.toml:/data/aimp.toml
      - ./data:/data
    environment:
      - RUST_LOG=info
      - AIMP_BACKUP_KEY_FILE
      - AIMP_WS_BIND=0.0.0.0:{ws_port}
      - AIMP_ADMIN_PASSWORD=${{AIMP_ADMIN_PASSWORD:?Set AIMP_ADMIN_PASSWORD}}
      - DEEPSEEK_API_KEY=${{DEEPSEEK_API_KEY:-}}
      - AIMP_OSS_ACCESS_KEY_ID=${{AIMP_OSS_ACCESS_KEY_ID:-}}
      - AIMP_OSS_ACCESS_KEY_SECRET=${{AIMP_OSS_ACCESS_KEY_SECRET:-}}
    command:
      - kernel
      - serve
      - --config
      - /data/aimp.toml
      - --bind
      - 0.0.0.0:{web_port}
    healthcheck:
      test: ["CMD", "curl", "-sf", "http://127.0.0.1:{web_port}/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 10s
"#
            );
            return Ok(DeployWizardBundle {
                profile: preset.id.clone(),
                summary: format!(
                    "树莓派 / 群晖纯控制面部署包：Web 控制台 {kernel_web_url}，WS 中继 {kernel_ws_url}"
                ),
                kernel_web_url,
                kernel_ws_url,
                files: vec![
                    GeneratedConfigFile {
                        filename: "aimp.toml".into(),
                        language: "toml".into(),
                        description: "控制面核心配置（启动容器前必须先创建此文件）".into(),
                        content: kernel_toml,
                    },
                    GeneratedConfigFile {
                        filename: "docker-compose.yml".into(),
                        language: "yaml".into(),
                        description: "免 git clone 精简 Compose（群晖 Container Manager 可直接粘贴）".into(),
                        content: compose_yml,
                    },
                ],
                commands: vec![
                    GeneratedCommand {
                        title: "在线拉取多架构镜像并启动（自动匹配 amd64 / arm64）".into(),
                        os: "Linux / 树莓派 / 群晖 SSH".into(),
                        shell: "bash".into(),
                        command: "mkdir -p data\ndocker pull ghcr.io/cairbin/aimpos:latest\ndocker compose up -d\ndocker exec aimp-kernel aimp doctor --config /data/aimp.toml".to_string(),
                    },
                    GeneratedCommand {
                        title: "离线镜像导入（适用于无外网或离线 Release 包）".into(),
                        os: "树莓派 ARM64 / 群晖 x86_64".into(),
                        shell: "bash".into(),
                        command: "docker load -i aimp-linux-arm64.tar.gz   # 群晖 x86_64 请换 aimp-linux-amd64.tar.gz\ndocker compose up -d".into(),
                    },
                ],
                checklist: vec![
                    "将配置和 Compose 文件放在同一目录，先设置 AIMP_ADMIN_PASSWORD，再从该目录运行命令".into(),
                    format!("确认路由器或防火墙放行 Web 端口 {web_port} 与WS 端口 {ws_port}"),
                    "未填写 NAS 端点时使用本地目录。使用 Silo/MinIO 时请核对存储桶并设置两个 OSS 凭据环境变量".into(),
                    "在 Web「节点运维」中依次为其他 4 台算力机注册独立节点名称并签发 AIMP_NODE_TOKEN".into(),
                ],
            });
        }

        let install_note = if req.managed_updates {
            "使用支持 node managed 的启动器。在当前目录放置可信公钥 worker.pub 和只读 releases 共享目录，提前发布对应平台的签名包，并确保可连接内核 Web 端口。"
        } else {
            "当前采用手动更新。若要跟随控制面指定的版本，请在部署向导中选择托管更新。"
        };
        if preset.id == "linux_docker_pool" {
            let mut compose_worker = String::from("services:\n");
            let mut registration = Vec::new();
            for index in 1..=scale {
                let (name, token) = if scale == 1 {
                    (node_name.to_string(), "AIMP_NODE_TOKEN".to_string())
                } else {
                    (
                        format!("{node_name}-{index}"),
                        format!("AIMP_NODE_TOKEN_{index}"),
                    )
                };
                if !aimp_proto::valid_account_name(&name) {
                    return Err("请缩短节点名，为容器序号留出空间".into());
                }
                registration.push(format!("{name} → {token}"));
                let (extra_mounts, command) = if req.managed_updates {
                    (
                        format!(
                            r#"
      - ./worker.pub:/worker.pub:ro
      - ./releases:/releases:ro
      - ./managed/worker-{index}:/data/.aimp-managed"#
                        ),
                        serde_json::json!([
                            "node",
                            "managed",
                            "--config",
                            "/data/aimp-worker.toml",
                            "--name",
                            name,
                            "--repository",
                            "/releases",
                            "--public",
                            "/worker.pub",
                            "--control-url",
                            kernel_web_url
                        ]),
                    )
                } else {
                    (
                        String::new(),
                        serde_json::json!([
                            "node",
                            "join",
                            "--config",
                            "/data/aimp-worker.toml",
                            "--name",
                            name
                        ]),
                    )
                };
                compose_worker.push_str(&format!(
                    r#"  worker-{index}:
    image: ghcr.io/cairbin/aimpos:latest
    restart: unless-stopped
    cpus: "2.0"
    mem_limit: "2g"
    volumes:
      - ./aimp-worker.toml:/data/aimp-worker.toml:ro{extra_mounts}
    environment:
      - RUST_LOG=info
      - AIMP_NODE_TOKEN=${{{token}:?Set {token}}}
      - DEEPSEEK_API_KEY=${{DEEPSEEK_API_KEY:-}}
    command: {command}
"#
                ));
            }
            return Ok(DeployWizardBundle {
                profile: preset.id.clone(),
                summary: format!(
                    "Linux Docker 算力池（{scale} 个隔离容器），连接至 {kernel_ws_url}"
                ),
                kernel_web_url,
                kernel_ws_url: kernel_ws_url.clone(),
                files: vec![
                    GeneratedConfigFile {
                        filename: "aimp-worker.toml".into(),
                        language: "toml".into(),
                        description: "Worker 专属模型与标签配置（不含控制面与 OSS 密钥）".into(),
                        content: worker_toml,
                    },
                    GeneratedConfigFile {
                        filename: "docker-compose.worker.yml".into(),
                        language: "yaml".into(),
                        description: format!("可横向扩缩 {scale} 副本的 Worker 容器编排"),
                        content: compose_worker,
                    },
                ],
                commands: vec![
                    GeneratedCommand {
                        title: format!("启动 {scale} 个隔离 Worker 容器"),
                        os: "Linux".into(),
                        shell: "bash".into(),
                        command: "docker compose -f docker-compose.worker.yml pull\ndocker compose -f docker-compose.worker.yml up -d".into(),
                    },
                    GeneratedCommand {
                        title: "查看容器健康状态与日志".into(),
                        os: "Linux".into(),
                        shell: "bash".into(),
                        command: "docker compose -f docker-compose.worker.yml ps\ndocker compose -f docker-compose.worker.yml logs -f --tail 50".into(),
                    },
                ],
                checklist: vec![
                    format!("在「节点运维」逐一注册并设置独立令牌环境变量（节点名 → 变量名） {}", registration.join("，")),
                    install_note.into(),
                    "另请设置 DEEPSEEK_API_KEY，不要复制 Kernel 的 admin_password 或 NAS OSS 凭据".into(),
                    format!("确认 Linux 主机可连通 {kernel_ws_url}，上线后在「节点运维」将节点从维护切换为开放派发"),
                ],
            });
        }

        // Host / macOS / Windows+WSL2 physical nodes
        let is_windows = preset.id.starts_with("win");
        let join_cmd_body = if req.managed_updates {
            format!("aimp node managed --config aimp-worker.toml --repository ./releases --public worker.pub --control-url {kernel_web_url}")
        } else {
            "aimp node join --config aimp-worker.toml".to_string()
        };

        let commands = if is_windows {
            vec![
                GeneratedCommand {
                    title: "PowerShell 启动计算节点".into(),
                    os: "Windows".into(),
                    shell: "powershell".into(),
                    command: join_cmd_body,
                },
                GeneratedCommand {
                    title: "配置 Antigravity MCP Supervisor 令牌（仅主力机需要）".into(),
                    os: "Windows".into(),
                    shell: "powershell".into(),
                    command: format!("aimp mcp serve --kernel {kernel_web_url}"),
                },
            ]
        } else {
            vec![
                GeneratedCommand {
                    title: "zsh / bash 启动计算节点".into(),
                    os: "macOS / Linux".into(),
                    shell: "bash".into(),
                    command: join_cmd_body,
                },
                GeneratedCommand {
                    title: "验证 Codex CLI 与本机环境".into(),
                    os: "macOS / Linux".into(),
                    shell: "bash".into(),
                    command: "codex --version && aimp doctor --config aimp-worker.toml".into(),
                },
            ]
        };

        Ok(DeployWizardBundle {
            profile: preset.id.clone(),
            summary: format!(
                "{} 节点 `{node_name}` 配置包（运行时: {runtime_arg}，目标 WS: {kernel_ws_url}）",
                preset.title
            ),
            kernel_web_url,
            kernel_ws_url,
            files: vec![GeneratedConfigFile {
                filename: "aimp-worker.toml".into(),
                language: "toml".into(),
                description: "该机器专用节点配置（支持直接下载保存）".into(),
                content: worker_toml,
            }],
            commands,
            checklist: vec![
                format!("在 Web「节点运维」注册节点 `{node_name}`，设置环境变量 AIMP_NODE_TOKEN 和 DEEPSEEK_API_KEY。MCP 另需 AIMP_SUPERVISOR_TOKEN"),
                install_note.into(),
                "节点首次连入默认处于「维护中」，核对 CPU/内存/运行时与模型后点击「开放派发」".into(),
                "如需运行 Codex CLI，确保本机已执行 `codex login` 并可在终端直接调用 `codex`".into(),
            ],
        })
    }
}
