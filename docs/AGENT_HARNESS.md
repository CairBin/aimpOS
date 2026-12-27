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

## 3. 15 个 MCP 工具与实时侧边栏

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

### 交互式监管托管模式（让 AIMP 自动替你点确认）
若希望 Codex 停在每个敏感命令/补丁前由 AIMP 监管者审核并记入 SHA-256 审计链，将 `cli_args` 改为：
```json
"cli_args": ["--approval-mode", "suggest"]
```
`CliPtyWorker` 会自动检测确认提示并请求内核 `TaskSupervisor` 裁决（安全操作自动放行、危险命令自动拦截、不确定的操作推到网页审批队列）。

---

## 5. 成果对比与 `v2+` 增量演进

1. 每一轮任务完成后，完整交付物自动归档至 Silo OSS / Local ObjectStore；
2. 打开 Web 工作台 `http://127.0.0.1:7070/` → **`团队指挥页`** 点击 **「基于当前成果继续迭代」**（或让 Antigravity 调用 `aimp_follow_up_graph`），自动以 v1 干净产物为基线派生 `· v2`；
3. 切到顶部 **`成果资产库`** 页签，一键点击 **「自动配对最新两版」**，即可直接查看 `v1 vs v2` 的 **行级红绿代码 Diff** 与 **双沙箱并排实时预览**。
