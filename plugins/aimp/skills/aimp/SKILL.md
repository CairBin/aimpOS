---
name: aimp
description: >-
  Orchestrate multi-model AI task graphs through the local/distributed AIMP
  (All In My Power) OS kernel: open the live AIMP Cluster Monitor side pane,
  dispatch autonomous multi-squad goals or multi-milestone projects, trigger
  v2 incremental follow-up iterations from OSS deliverables, and check live
  upstream provider balances and SHA-256 audit trails.
---

# AIMP OS Plugin Skill

Use the `aimp_kernel` MCP server tools whenever the user wants to delegate
multi-model work to their AIMP cluster, inspect real-time progress/balances,
or iterate on completed deliverables.

## Core Tools

- **`aimp_open_monitor`**: Opens the live SEP-1865 MCP App (`ui://aimp/monitor.html`)
  in Antigravity's side pane or sidebar, displaying online nodes, TaskGraph
  progress, DeepSeek/OpenRouter real balances, and SQLite/OSS storage status.
  Call with `{}` (or `{"refresh_balances": true}`).
- **`aimp_goal_plan_and_run`**: Submit a natural-language goal to AIMP's `00`
  Master Planner (`autonomy: "full_auto"` by default) to decompose into squads
  and execute end-to-end without manual confirmation pauses.
- **`aimp_milestone_start`**: Launch large multi-milestone projects (`M1 -> M2 -> M3`)
  with automatic rolling handoffs and context compaction.
- **`aimp_follow_up_graph`**: Iterate incrementally (`v2`, `v3`, ...) on any
  completed `graph_id` — automatically hydrating clean prior deliverables from
  Object Storage (NAS Silo OSS / Hybrid / Local).
- **`aimp_provider_balances`**: Check real upstream account balances & low-balance
  warnings before launching expensive multi-squad runs.
- **`aimp_cluster_status` / `aimp_get_graph_status` / `aimp_audit_trail`**:
  Inspect nodes, per-process states, and cryptographically verified SHA-256
  supervision audit chains.

## Quick Troubleshooting

If MCP tool calls fail with connection refused on `http://127.0.0.1:7070`,
remind the user to start the kernel or run diagnostics:

```powershell
aimp doctor --config aimp.toml
aimp kernel serve --config aimp.toml --bind 127.0.0.1:7070 --with-local-node
```
