# AIMP Antigravity Plugin

Native Antigravity plugin bundle for **AIMP (All In My Power)**, shipping:

- **`aimp_kernel` MCP Server** (`aimp mcp serve`) with 17 model tools + App-Only connection settings
- **Live MCP App Sidebar** (`ui://aimp/monitor.html`, `aux_pane` + `global` entrypoints, 4 tabs: `集群总览` / `审批与休眠` / `快捷下发` / `连接设置`)
- **`aimp` Skill** for autonomous multi-squad planning, follow-up v2 iteration, and balance monitoring

## Local Installation & Connection Setup

Copy `plugins/aimp/` to `%USERPROFILE%\.gemini\config\plugins\aimp\` and open **AIMP 集群监视器 → 连接设置** directly in Antigravity's side pane to configure your remote/local **Kernel URL** (e.g. `http://192.168.13.10:7070`) and **access token**. Settings hot-reload immediately without restarting Antigravity and persist to `%USERPROFILE%\.aimp\mcp-connection.json` (or `~/.aimp/mcp-connection.json` on macOS/Linux).

CLI flags (`--kernel`, `--auth-token`, `--config --supervisor`) and environment variables (`AIMP_KERNEL_URL`, `AIMP_SUPERVISOR_TOKEN`) still override the saved UI settings when explicitly provided. See [deployment](../../docs/DEPLOYMENT.md).
