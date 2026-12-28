# AIMP Antigravity Plugin

Native Antigravity plugin bundle for **AIMP (All In My Power)**, shipping:

- **`aimp_kernel` MCP Server** (`aimp mcp serve`) with 17 tools
- **Live MCP App Sidebar** (`ui://aimp/monitor.html`, `aux_pane` + `global` entrypoints)
- **`aimp` Skill** for autonomous multi-squad planning, follow-up v2 iteration, and balance monitoring

## Local Installation

Copy `plugins/aimp/` to `%USERPROFILE%\.gemini\config\plugins\aimp\` (already synced automatically during Phase 11 setup) and update `mcp_config.json` if your `aimp.exe` binary path differs.

Set `AIMP_SUPERVISOR_TOKEN` in the client environment and call `aimp_whoami` to check the account, current usage, and any limit in `quota.blocked_by`. See [deployment](../../docs/DEPLOYMENT.md).
