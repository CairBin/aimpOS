---
name: aimp
description: >-
  Orchestrate multi-model AI task graphs through the local/distributed AIMP
  (All In My Power) OS kernel: open the interactive 3-tab AIMP Cluster Monitor
  side pane, dispatch autonomous multi-squad goals or multi-milestone projects,
  trigger v2 incremental follow-up iterations, wake PausedQuota hibernated jobs,
  and inspect live upstream provider balances, universal ZIP artifact bundles,
  and SHA-256 audit trails.
---

# AIMP OS Plugin Skill (v0.2.0)

Use the `aimp_kernel` MCP server tools whenever the user wants to delegate
parallel coding, container-isolated builds, or multi-model work from
Antigravity (`/swarm`, `/run-workflow`, or subagents) to their AIMP cluster.

## Core Tools (16+ MCP Tools)

- **`aimp_open_monitor`**: Opens the interactive 4-tab SEP-1865 MCP App
  (`ui://aimp/monitor.html`) in Antigravity's side pane or sidebar (`集群总览` /
  `审批与休眠` / `快捷下发` / `连接设置`), with inline approval decisions,
  one-click `PausedQuota` wake-up, runtime Kernel URL & Token configuration
  (persisted locally to `~/.aimp/mcp-connection.json` via an app-only tool that
  never exposes secrets to the LLM), and direct launch into the Web Workbench.
  Call with `{}` (or `{"refresh_balances": true}`).
- **`aimp_goal_plan_and_run`**: Submit a natural-language goal to AIMP's `00`
  Master Planner (`autonomy: "full_auto"` by default, optional `workspace_dir`
  for multi-file projects).
- **`aimp_compile_and_submit`**: Compile an explicit Swarm/Workflow task draft
  (with `depends_on`, `model_tier`, `required_labels`, `lock_paths`,
  `worktree_repo`, `verify_commands`) into a formal `TaskGraph IR`.
- **`aimp_milestone_start`**: Launch large multi-milestone projects (`M1 -> M2 -> M3`)
  with automatic rolling handoffs and context compaction.
- **`aimp_follow_up_graph`**: Iterate incrementally (`v2`, `v3`, ...) on any
  completed `graph_id` from Object Storage (NAS Silo OSS / Hybrid / Local).
- **`aimp_resume_paused_quota`**: Immediately wake and reschedule all processes
  currently hibernating in `PausedQuota` state.
- **`aimp_provider_balances`**: Check real upstream account balances (DeepSeek,
  OpenRouter) & low-balance alerts before launching large runs.
- **`aimp_cluster_status` / `aimp_get_graph_status` / `aimp_list_approvals` / `aimp_decide_approval` / `aimp_audit_trail`**:
  Inspect nodes, per-process states & captured real files, approve/reject
  escalated actions, and verify SHA-256 hash-chained audit logs.
  When `detached` is true, the original worker session is gone. Check for
  prior side effects and pass `expected_detached: true` when deciding.
  Approving requeues the task. It can repeat steps and ask
  for approval again. Reject marks the task failed, terminate marks it killed.

## Auth & Troubleshooting

Use a separate `AIMP_SUPERVISOR_TOKEN` per client. Call `aimp_whoami` to check
the user ID and `can_execute` before assigning local workspaces or commands.
Read `access` for permitted nodes, worker tiers, model names, runtimes, Docker
images and WSL distributions. Use a relative project name such as `demo/game`
for managed workspaces. Absolute paths, Git worktrees and custom mounts require
explicit external workspace permission. CLI workers require `host_process`.
When `access.sync_workspaces` is enabled, reuse the same relative `workdir`
(or planner `workspace_dir`) for tasks that share files. Set dependencies for
ordered edits. The first run starts empty. Successful tasks publish a snapshot
of up to 256 files and 4 MiB. Quota pauses save private progress. Interrupted
commands may run again. Keep credentials outside the project. For local-only
accounts, use a stable worker if the next task needs the same files.
Check `quota.limits.worker` before dispatch. When Docker CPU or memory limits
are set, specify `cpus` in cores and `memory_mb` in MiB. Omit `gpus` for CPU-only
work. A per-user model permit wait clears automatically across workers.
Inspect `quota.blocked_by` when work is queued. A full concurrency limit clears
when a slot opens. If submission returns HTTP 429, report the account limit and
avoid resubmitting the same work. Waking upstream quota pauses cannot override
account limits.
The server no longer discovers administrator passwords. Supervisor access is
limited to owned tasks. Global provider balances and configuration are restricted.

If MCP tool calls fail with connection refused or HTTP 401, open the
**AIMP 集群监视器 → 连接设置** tab in the side pane to configure your Kernel
URL (e.g. `http://192.168.13.10:7070`) and access token (hot-reloads immediately
and persists locally to `~/.aimp/mcp-connection.json`), or start a local Kernel:

```powershell
aimp doctor --config aimp.toml
aimp kernel serve --config aimp.toml --bind 127.0.0.1:7070 --with-local-node
```
