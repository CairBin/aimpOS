# Gemini Antigravity + Codex GPT + DeepSeek Harness 协同实战指南

本指南展示如何用 **Gemini Antigravity** 担任「总架构师与编译器」，通过 AIMP 的原生插件与 MCP 协议，同时指挥 **OpenAI Codex CLI（GPT）** 与 **DeepSeek Harness** 在隔离 Git Worktree 中并行写代码、跑单测验收与多版本迭代。

---

## 1. 黄金分工模式

```text
[总指挥 / 架构师 / 编译器] Gemini Antigravity
   │ 1. 与你聊透架构，输出硬性 SPEC.md
   │ 2. 调用 MCP `aimp_compile_and_submit` 编译混合 TaskGraph DAG
   ▼
[操作系统内核 + 监管审计] AIMP Kernel (http://127.0.0.1:7070)
   ├── 进程 A (CliAgent / ConPTY)  ──▶ Codex CLI (GPT)
   │      · 主攻核心复杂模块、关键算法与架构骨架
   │      · AIMP Supervisor 自动拦截 PTY 审批提示，硬拦截高危操作
   │      · 独立 Git Worktree + 文件独占锁 + `verify_commands` 单测门禁
   │
   └── 进程 B/C (CodingAgent)      ──▶ DeepSeek Harness (deepseek-chat / reasoner)
          · 并行承担边界单元测试、脚手架、文档、重构与代码审查
          · 同样受 Worktree 隔离、`verify_commands` 失败自动返工与 Silo OSS 归档保护
```

### 1.1 先分清两件常被混淆的事（必读）

#### ① 「Gemini 指挥 + Codex/DeepSeek 干活」和「多机/Docker 容器部署」是什么关系？
它们是**上下解耦的两层**，不是二选一，可以按需自由组合：
- **智能协同层（Gemini + Codex + DeepSeek）** 决定 **「谁是大脑、谁是员工」**，解决智商分工与成本优化，**完全不强制要求装 Docker 或准备多台机器**；
- **算力与隔离层（Host / WSL2 / Docker / 多台机器）** 决定 **「给每个员工分配哪间独立办公室」**，解决并发写文件冲突、环境污染与单机 CPU 瓶颈。

| 组合档位 | 怎么搭 | 适合场景 |
| :--- | :--- | :--- |
| **档位 1：单机轻装版（推荐先上手）** | 本机 Windows 跑 AIMP (`Host` + Git Worktree) + 本机 Codex CLI + DeepSeek | 日常开发最省心，零容器开销，靠 Worktree + 文件锁防并发冲突 |
| **档位 2：单机安全隔离版** | Codex/DeepSeek 写代码，编译/单测/危险脚本派给本机 **WSL2** 或 **Docker** 沙箱 | 怕 AI 误改宿主机环境，或不同项目需要独立 Linux/Python/Rust 镜像 |
| **档位 3：多机满血集群版** | 主力机跑 Gemini + Codex；局域网 NAS / 闲置机用 Docker Compose 起 4 个容器节点给 DeepSeek 并发跑测试、构建和夜跑，成果统一归档 NAS Silo | 多项目高并发、7×24 无人值守夜跑，随时加减机器而无需改动上层指令 |

#### ② 执行环境、驱动大脑与计费通道对照（`toml` API Key vs 订阅套餐，必读！）

先记住一条核心原则：**`wslc` / `WSL2` / `Docker` / `HostProcess` 都只是“执行环境（沙箱）”，本身不计费**；真正决定花哪份额度的，是**驱动该任务的“大脑”（上层指挥端或 `WorkerKind`）**：

| 使用场景 / 环节 | 实际驱动大脑 | 计费与额度归属 | 是否消耗 `toml` 里的 API Key？ |
| :--- | :--- | :--- | :--- |
| **Antigravity（Gemini）做总指挥 / 拆解 `SPEC.md` / MCP 派单** | Antigravity 客户端 | **Google AI Pro / Antigravity 订阅套餐** | **不消耗** |
| **Codex CLI 子任务**（`WorkerKind::CliAgent`，`codex login` 账号登录） | 宿主机 PTY 托管的 `codex` 进程 | **ChatGPT Plus / Pro 订阅额度**（5h / 周配额） | **不消耗**（除非环境里强行配了 `OPENAI_API_KEY`） |
| **Antigravity CLI（`agy`）/ Gemini CLI / Claude Code 子任务**（`WorkerKind::CliAgent`） | 宿主机 PTY 托管的对应 CLI | **对应 CLI 账号订阅额度**（如 `agy` 走 Google AI Pro 的 Gemini 4 Neon/Carbon/Hydrogen） | **不消耗** |
| **`wslc` / WSL2 / Docker / Host 沙箱编码与推理**（`CodingAgent` / `LlmApi`） | AIMP 内置 `AgenticCodingWorker` / `LlmApiWorker` | **该 Worker 本机 `aimp-worker.toml` 的 API Key**（如 DeepSeek `deepseek-flash` / `deepseek-v4-pro`） | **是（消耗 Worker 的 `toml` API Key）** |
| **Codex CLI 撞 5h/周配额墙后的自动交棒续跑** | 原地保留 Worktree 切换为 `AgenticCodingWorker` | **自动从 ChatGPT 订阅切为 Worker `toml` 的 API Key**（如 DeepSeek） | **交棒后消耗 Worker 的 `toml` API Key** |
| **Kernel 后台 `00` 总控规划 & 7×24 自动审校监工** | 控制面 `aimp.toml` → `[supervisor]` | **控制面 `aimp.toml` 的 `[supervisor]` API Key** | **是（消耗 Kernel 的 `toml` API Key）** |
| **纯 Shell 构建 / 单测任务**（`ShellCommand` 跑在 `wslc` / Docker / Host） | 无模型调用，直接执行命令 | **0 模型费用** | **不消耗** |
| **NAS / S3 对象存储归档**（`[storage]`）与 **Webhook 通知** | 控制面存储/通知模块 | 私有 NAS 免费 / 公有云按对象存储计费 | 仅控制面持有存储凭据，Worker 无需配置 |

> **两个最常踩的实战大坑（务必注意）**：
> 1. **客户端订阅套餐 ≠ 开发者 API Key 额度**：
>    - 开通 **Google AI Pro** 套餐只能用于 Antigravity / 网页版 Gemini / Gemini CLI，**不能**让 AI Studio 的 `GEMINI_API_KEY` 免费调用 `gemini-4-neon` 等付费 API 模型（未在 GCP 绑卡升级 Paid Tier 仍会报 `Free Tier limit: 0`）；
>    - 同理，开通 **ChatGPT Plus / Pro** 套餐只能用于网页版与登录态 **Codex CLI**，**不能**替代 `platform.openai.com` 的按量 API Credits（未单独充值仍会报 `credit_balance_exhausted`）。
>    - **最划算搭配**：顶层指挥用 **Antigravity（Google Pro 订阅）**，核心编码用主力机 **Codex CLI（ChatGPT 订阅）**，`wslc` / WSL2 / Docker 并发沙箱与树莓派 7×24 `[supervisor]` 后台监工用已充值的 **DeepSeek API（`deepseek-flash` / `deepseek-v4-pro`）**。
> 2. **主力机跑 Codex 走订阅时，切勿设置 `OPENAI_API_KEY`**：
>    - 若你的 `platform.openai.com` 没有 API 余额、想让主力机 `Codex CLI` 走 ChatGPT 订阅额度，**请不要在主力机 Worker 的启动环境里设置 `OPENAI_API_KEY`**（只留 `AIMP_NODE_TOKEN` 与 `DEEPSEEK_API_KEY`），避免 `codex` 子进程继承该变量后切去扣 API 余额导致 `credit_balance_exhausted`。
> 3. **Codex 与 `wslc` 怎么协同？**
>    - AIMP 的 `WslRuntime`（`wslc`）直接由 `CodingAgent`（`toml` API Key 模型）驱动执行；`CliAgent`（Codex 交互终端）跑在宿主机 `host_process` 下，既可以在 DAG 中与 `CodingAgent + wslc` 拆成上下游子任务分工，也可以由 Codex 自己在终端里调用 `wslc exec ...` 跑 Linux 编译单测（此时思考仍走 Codex 订阅额度）。

### 1.2 让 Gemini 当监工的 3 种模式（无人值守细节对比）

AIMP 原生设计支持 **Gemini 担任监工**，具体有 3 种落地模式，按你是否有独立 `GEMINI_API_KEY` 与是否需要「关电脑夜跑」灵活选择：

| 对比维度 | 模式 A：Antigravity（Gemini）直接无人值守监工 | 模式 B：`aimp.toml` `[supervisor]` 配 Gemini API | 模式 C（推荐）：双层混合监工 |
| :--- | :--- | :--- | :--- |
| **工作原理** | 在 Antigravity 用 `/goal` 下发任务并挂后台定时器（每 30～60s 唤醒），自动调 `aimp_list_approvals` 审 Diff/命令并调 `aimp_decide_approval` 批复，直至全图完工；也可用 `/schedule` 定时巡检 | 在 `aimp.toml` 把 `[supervisor]` 设为 `provider = "gemini"`，由 AIMP 内核直接实时调用 Gemini API 裁决每一次 PTY 弹窗与 Git Merge | **`[supervisor]` 配低成本 DeepSeek** 负责毫秒级值班（秒回 Codex PTY 确认防超时、拦截硬危险）；**Antigravity（Gemini）** 通过 `/goal` 负责架构 `SPEC.md`、巡检关键合并门禁与终审/发起 `v2` 迭代 |
| **能否关电脑 / 关客户端** | 不能（需保持主力机不休眠、Antigravity 桌面端常开） | **可以**（内核放 NAS/服务器，关机也能 7×24 跑） | 需保持 Antigravity 在线做终审；关机时底层自动无缝退化为模式 B（DeepSeek 独立夜跑） |
| **审批响应速度** | 几十秒级（定时轮询；若外部 CLI 弹窗超时极短可能等待） | **~1 秒级实时拦截响应**，零超时 | **~1 秒级**（日常由内核秒回）+ 关键节点 Gemini 深度把关 |
| **长跑上下文压力** | 连续几十轮审批会消耗对话上下文（建议长跑适时 `/compact`），受客户端配额约束 | **无状态独立请求**，无上下文膨胀，可无限夜跑 | 琐碎确认不占 Antigravity 上下文，极省配额 |
| **额外 API 费用** | **0 额外 Gemini API 费**（直接复用 Antigravity 订阅） | 需单独的 `GEMINI_API_KEY`（或中转站额度） | **0 额外 Gemini API 费** + 极低 DeepSeek API 消耗 |

**模式 B 的 `aimp.toml` 片段示例（7×24 纯 Gemini 后台监工）：**
```toml
[supervisor]
provider = "gemini"
model = "gemini-2.5-pro"         # 也可换 gemini-2.5-flash，或用 openai_compat 接中转站
api_key_env = "GEMINI_API_KEY"   # 或直接填 api_key = "AIza..."
```
> 也可在 Web 控制台 `内核运维页` 的「模型热管理」中随时把 `supervisor` 档位免重启热切换为 `gemini` 或 `deepseek`。

---

## 2. 3 分钟前置准备

### 2.1 安装并登录 Codex CLI（在需要跑 Codex 的节点上执行）
确保已安装 Node.js（v18+），执行：
```bash
npm install -g @openai/codex
codex login
codex --version
```
> 若没有 ChatGPT Plus/Pro 订阅、改用 OpenAI / OpenRouter API：可设置 `OPENAI_API_KEY`，或直接在 `aimp.toml` 中把 `[models.strong]` 设为 GPT 模型、`[models.weak]` 设为 DeepSeek，直接通过 AIMP 的 `CodingAgent` 模式按强弱档位混合调用，无需 CLI。

### 2.2 安装并启用 Antigravity 原生插件
在主力机执行一键脚本（自动同步 `plugins/aimp/` 到 `~/.gemini/config/plugins/aimp/` 并解耦插件二进制）：
```powershell
# Windows
.\scripts\install.ps1
```
```bash
# Linux / macOS / WSL2
./scripts/install.sh
```
然后在 Antigravity 的 **Plugins / Customizations** 中确认 `aimp` 插件已启用。

### 2.3 启动 AIMP 内核
```bash
aimp kernel serve --config aimp.toml --bind 127.0.0.1:7070 --with-local-node
```

---

## 3. 17 个 MCP 工具与实时侧边栏

插件启用后，Antigravity 自动获得以下核心工具与侧边栏能力：

| 工具名 | 作用 |
| :--- | :--- |
| `aimp_open_monitor` | 呼出 **SEP-1865 实时侧边栏监视器**（`ui://aimp/monitor.html`），查看节点、任务图、DeepSeek 实时余额与 OSS 状态 |
| `aimp_compile_and_submit` | **核心编排工具**：把定制多模型混合 DAG（Codex CLI + DeepSeek + Worktree + `verify_commands` + `required_labels`）编译提交给内核 |
| `aimp_goal_plan_and_run` | 一句话交由 `00` 总控自动拆组并全自动完成（`full_auto`） |
| `aimp_milestone_start` | 大型项目多里程碑滚动推进（`M1 → M2 → M3`） |
| `aimp_follow_up_graph` | 自动从 Silo OSS 拉取上一版干净产物，一键发起 `v2 / v3` 增量迭代 |
| `aimp_provider_balances` | 实时查询上游模型商真实账户余额，避免中途欠费 |
| `aimp_get_graph_status` / `aimp_cluster_status` | 追踪各小组进度、Checkpoint、在线节点与运行时 |
| `aimp_list_approvals` / `aimp_decide_approval` | 处理监管者升级的人工审批队列 |
| `aimp_list_leases` / `aimp_kill_process` | 查看分布式资源锁、终止异常进程 |
| `aimp_cost_summary` / `aimp_audit_trail` | 审计 Token 成本与校验 SHA-256 哈希链 |

---

## 4. 实战下发模板：Codex 写核心 + DeepSeek 写测试与文档

直接在 Antigravity 对话里告诉它按以下结构调用 `aimp_compile_and_submit`（或在 Web 控制台 `内核运维页` → `+ Swarm 编译提交` 直接粘贴）：

```json
{
  "title": "codex-plus-deepseek-hybrid",
  "autonomy": "full_auto",
  "tasks": [
    {
      "id": "core_by_codex",
      "description": "使用 Codex GPT 按 SPEC.md 实现核心业务模块",
      "model_tier": "strong",
      "runtime_kind": "host_process",
      "cli_program": "codex",
      "cli_args": ["exec", "--full-auto"],
      "prompt": "严格按 SPEC.md 实现 src/core.rs 并保证代码干净无警告。",
      "worktree_repo": "e:/path/to/your/git/repo",
      "worktree_base_branch": "main",
      "lock_paths": ["src/core.rs"],
      "verify_commands": ["cargo test --lib"]
    },
    {
      "id": "tests_and_docs_by_deepseek",
      "description": "使用 DeepSeek CodingAgent 并行补齐边界单测与文档",
      "depends_on": ["core_by_codex"],
      "model_tier": "weak",
      "runtime_kind": "host_process",
      "coding_agent": true,
      "max_turns": 8,
      "prompt": "阅读 src/core.rs，补齐边界条件单元测试并更新 README/API 文档。",
      "worktree_repo": "e:/path/to/your/git/repo",
      "worktree_base_branch": "main",
      "lock_paths": ["tests/core_test.rs", "docs/api.md"],
      "verify_commands": ["cargo test"]
    }
  ]
}
```

### 支持任意外部 CLI（含 Antigravity CLI `agy`、Codex、Claude、Gemini 等）

AIMP 的 `WorkerKind::CliAgent`（`CliPtyWorker`）是通用的本机 PTY（Windows ConPTY / Linux・macOS PTY）进程托管器，**不限于 Codex**——只要某 CLI 在目标 Worker 的 `PATH` 中可执行（Windows 自动兼容 `npm -g` 的 `.cmd`/`.bat` 包装脚本），即可通过 `cli_program` + `cli_args` 调度，并在撞配额墙时自动保留 Worktree 原地交棒给 `aimp-worker.toml` 里的模型（如 DeepSeek）。

- **多 CLI 节点标签写法**：因为 `required_labels` 做的是 `key = value` 精确匹配，当一台机器同时装了 Codex 和 `agy` 时，在 `aimp-worker.toml` 的 `[node.labels]` 中拆成独立开关（不要写 `cli = "codex,agy"`）：
  ```toml
  [node.labels]
  cli_codex = "true"
  cli_agy = "true"
  ```
- **推荐非交互单次执行参数**（`CliPtyWorker` 靠子进程退出判定完工，避免卡在全屏 TUI）：
  - **Codex CLI**：`"cli_program": "codex"`, `"cli_args": ["exec", "--full-auto"]`, `"required_labels": { "cli_codex": "true" }`
  - **Antigravity CLI（`agy`）**：先在当前登录用户交互运行一次 `agy` 缓存 Google 登录态（无头模式依赖本机钥匙串，不能跑在无登录态裸容器里），将提示词直接传给 `-p`（不填外层 `prompt` 字段，具体参数以本机 `agy --help` 为准）：
    ```json
    {
      "id": "core_by_agy",
      "description": "用 Antigravity CLI (Google Pro 订阅) 实现核心模块",
      "runtime_kind": "host_process",
      "required_labels": { "cli_agy": "true" },
      "cli_program": "agy",
      "cli_args": ["-p", "严格按 SPEC.md 实现 src/core.rs 并跑通单测", "--mode", "auto"],
      "worktree_repo": "e:/path/to/your/git/repo",
      "worktree_base_branch": "main",
      "verify_commands": ["cargo test"]
    }
    ```
  - **Claude Code / Gemini CLI**：`"cli_program": "claude"` 或 `"gemini"`，配合 `["-p", "<提示词>"]` 及对应自动放行参数。
- **权限与运行时边界**：`CliAgent` 仅支持宿主机 `host_process` 运行时，且提交方须具备 `allow_execution = true`（操作本机已有 Git 仓库还须 `external_workspaces = true`）。

### 交互式监管托管模式（让 AIMP 自动替你点确认）
若希望 Codex 停在每个敏感命令/补丁前由 AIMP 监管者审核并记入 SHA-256 审计链，将 `cli_args` 改为：
```json
"cli_args": ["--approval-mode", "suggest"]
```
`CliPtyWorker` 会自动检测确认提示并请求内核 `TaskSupervisor` 裁决（安全操作自动放行、危险命令自动拦截、不确定的操作推到网页审批队列）。

---

## 5. 成果对比与 `v2+` 增量演进

1. 每一轮任务完成后，完整交付物自动归档至 Silo OSS / Local ObjectStore；
2. 打开 Web 工作台 `http://127.0.0.1:7070/` → **`团队指挥`** 点击 **「继续迭代 (v2)」**（或让 Antigravity 调用 `aimp_follow_up_graph`），自动以 v1 干净产物为基线派生 `· v2`；
3. 切到顶部 **`产物中心`** → **`版本对比 (v1 vs v2)`**，一键点击 **「自动配对最新两版」**，即可直接查看 `v1 vs v2` 的 **行级红绿代码 Diff** 与 **双沙箱并排实时预览**。

---

## 6. 额度撞墙无缝接力与全线耗尽自动休眠复活（`PausedQuota`）

当 Codex / Claude / Gemini CLI 遇到 5 小时 / 周配额限制，或 DeepSeek API 余额见底时，AIMP 内核提供两级内置防线：

1. **一级防线：CLI 撞墙原地交棒（Zero-Waste Worktree Handoff）**
   - 当 `CliAgent`（如 `codex` / `claude`）在隔离 Git Worktree 中输出配额耗尽信号（如 `usage limit`、`try again in 3 hours`、`HTTP 429`、`quota exceeded`）时，NodeAgent **保留 Worktree 中已经写好的全部半成品代码**，立即原地切换为 `AgenticCodingWorker`（背后由 `ModelRouter` 驱动 DeepSeek / Ollama），继续读取现有文件、补完剩余代码、通过 `verify_commands` 并合入主分支。
2. **二级防线：全线额度耗尽 → `PausedQuota` 休眠 → 自动原地复活**
   - 若所有云端主模型与备用模型全部耗尽（如 `HTTP 402 Insufficient Balance`），进程自动转入非终态 `ProcessState::PausedQuota` 并记录预计冷却时间 `resume_after`：
     - **立即回收**临时容器与分布式租约锁（不占资源、不死锁其他任务）；
     - 若配置了飞书/钉钉/企业微信/Discord Webhook，立即推送额度休眠通知；
     - 内核后台 15 秒调度循环持续监听：**冷却倒计时一到** 或 **每 60 秒轮询发现任意上游模型余额恢复为 `Available`** 时，全自动将休眠任务唤醒为 `Pending` 并原地续跑；
     - 也可随时在 Web 控制台点击 **「立即恢复休眠任务」**（或调用 `POST /api/v1/quota/resume-all`）手动一键唤醒。

---

## 7. 非 HTML 通用多文件产物获取与新版 Web 工作台使用指引

不管你让 AIMP 跑的是 **Rust 引擎重写、Python 数据分析、脚本工具、游戏资源还是文档企划**：

1. **快速定位任务**：点击 Web 顶栏的 **任务切换胶囊**，可在弹出浮层中实时搜索任务名/ID、按「进行中 / 已完成 / 含真实文件」筛选，并一键勾选 **「隐藏测试图」**，不再在杂乱的下拉表里翻找。
2. **一键拿整套产物**：
   - 在 **「团队指挥」** 阶段栏直接点击 **`下载整套产物 (.zip)`**，即可把该任务图全部小组生成的源码、配置、图片、二进制构建产物与总结报告打成一个标准 UTF-8 `.zip` 下载到本地（Windows/macOS/Linux 解压中文文件名均无乱码）。
   - 若绑定了本地 Git 仓库（`git_worktree`），真实代码改动同时已通过单测门禁自动合入主分支。
3. **文件树浏览与单文件下载**：
   - 切到顶部 **「产物中心」** → 默认进入 **「文件产物浏览器」**：左侧按任务包列出所有真实文件数与格式标签（`.rs` / `.toml` / `.py` / `.json` / `.png` / `.bin` 等），右侧展开完整文件树，支持在线阅读代码/文档/图片、下载单个文件，或切换到 **「版本对比 (v1 vs v2)」** 查看行级代码 Diff。
   - 任何任务在远程 NAS Docker / WSL2 节点运行时，Node 都会在临时容器销毁前自动把新生成与修改的真实文件打包回传至主控机和你的 **NAS Silo OSS**，确保零丢失。

---

## 8. 与 Swarm、工作流（Workflow）和子代理（Subagents）的结合方式

一句话定位：**Antigravity 的 Swarm / Workflow / Subagent 是上层的「大脑与编译器」，AIMP 是下层的「分布式算力操作系统」**——两者通过 AIMP 插件暴露的 **17 个标准 MCP 工具**（`crates/aimp-mcp/src/server.rs`）和 HTTP/WebSocket 协议打通。

```mermaid
flowchart LR
  subgraph Top["上层：Antigravity（思考 · 规划 · 编排）"]
    SW["/swarm 多智能体协作"]
    WF["/run-workflow 批处理工作流"]
    SA["Subagents 子代理\n(research · browser · 自定义)"]
  end

  Top -->|"MCP 17 工具\n(compile_and_submit · goal_plan_and_run · get_graph_status)"| K["AIMP Kernel 操作系统内核\nDAG 调度 · 分布式锁 · 监管审计 · 额度自愈"]

  subgraph Bottom["下层：多机/容器执行集群（真正干活）"]
    W1["CodingAgent / CliAgent\n(Codex CLI → 撞墙自动交棒 DeepSeek)"]
    W2["WSL2 / Docker 隔离容器\n(按 --label 亲和调度)"]
    SUP["独立 TaskSupervisor\n自动审批 · 单测门禁 · SHA-256 审计"]
  end

  K <--> W1 & W2
  SUP -.->|"全程监督 & 拦截高危"| W1 & W2
```

### 8.1 与 Swarm 结合（`aimp_compile_and_submit` / `POST /api/v1/swarm/compile-submit`）
- **外部 Swarm 编译下发**：在 Antigravity 开启 `/swarm` 时，Coordinator 或各 Lane 成员负责需求拆解与架构设计；需要真正并发写代码、编译或压测时，将带 `depends_on`、`model_tier`、`required_labels`、`lock_paths`/`read_paths` 与 `wsl/docker/host` 隔离声明的草稿编译为标准 `TaskGraph IR` 发给 `aimp-kernel`。AIMP 自动处理跨机负载均衡、Git Worktree 防冲突、TTL 分布式锁与断线迁移。
- **内置「00 总控」无人值守 Swarm**：直接调用 `aimp_goal_plan_and_run`（或在 Web 一句话下达目标），由内核内置规划器自动拆成 2～6 个专业小组 DAG 后台全自动推进，关闭 Antigravity 会话后依然 7×24 持续执行。

### 8.2 与工作流（Workflow）结合
AIMP 内置持久化状态机工作流引擎，并可与外部 `/run-workflow` 双向联动：
1. **DAG 拓扑流水线**：通过 `depends_on` 串联 `架构设计 → 多模块并行开发 → 联调单测 → 打包归档`，上游产出自动做 SPEC 浓缩传给下游。
2. **多里程碑滚动流（`aimp_milestone_start`）**：把超大型项目拆分为 `M1 → M2 → M3` 滚动推进，前一段验收通过自动触发下一段并回收旧监管者内存。
3. **版本演进流（`aimp_follow_up_graph`）**：基于 NAS Silo OSS 中的 v1 成品追加修改意见直接派生 v2 任务图，并在「产物中心」做行级 Diff。
4. **7×24 定时自治流（`aimp-schedules.json`）**：后台 15 秒巡检器按周期触发巡检/编译/日报工作流，完成后推飞书/钉钉/企微 Webhook。
5. **对接 `/run-workflow` 批量扇出**：Python 工作流脚本可将批量重活通过 MCP 扇出到局域网 NAS Docker / GPU / WSL2 集群并发执行，再由 `aimp_get_graph_status` 与 `/bundle.zip` 统一汇总交付。

### 8.3 与子代理（Subagents）结合（两层协同）

| 层级 | 代表角色 | 核心职责 |
| :--- | :--- | :--- |
| **上层对话子代理**<br>（Antigravity Subagents） | `research`（只读代码/文档调研）<br>`browser`（真机浏览器 UI 验收）<br>自定义规划/评审子代理 | 在主力机完成本地调研、GUI/页面可视化检查、拟定接口规格（SPEC），并通过 AIMP MCP 工具下发任务、查询状态、审批介入与审计核验。 |
| **底层执行子代理**<br>（AIMP Worker 进程） | `CodingAgent`（多轮自主写码与返工）<br>`CliAgent`（PTY 托管 Codex/Claude/Gemini CLI，撞配额自动交棒 DeepSeek）<br>`LlmApi`（文档/方案，弱→强自动升级）<br>`ShellCommand`（受控构建/测试） | 在多台机器的 WSL2 / Docker / Git Worktree 隔离环境中执行重活；**每个执行子代理均绑定独立监管者 `TaskSupervisor`**，全自动审批安全动作、拦截高危命令、把关 `verify_commands` 测试门禁并写入 SHA-256 防篡改审计链。 |

> **推荐实战分工**：在 Antigravity 主会话 / `/swarm` / 子代理里做**需求澄清、架构拍板与最终验收**；把**耗时、并行、需隔离容器或 7×24 无人值守的执行任务**通过 MCP 交给 AIMP 集群，结束后直接去 Git 仓库或 Web「产物中心」下载真实文件与 `.zip` 整包。
