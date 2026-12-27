#!/usr/bin/env bash
# AIMP (All In My Power) Linux / macOS / WSL2 One-Click Installer
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
INSTALL_DIR="${AIMP_INSTALL_DIR:-$HOME/.local/bin}"
PLUGIN_DIR="${AIMP_PLUGIN_DIR:-$HOME/.gemini/config/plugins/aimp}"
SKIP_BUILD="${AIMP_SKIP_BUILD:-0}"
SKIP_DOCTOR="${AIMP_SKIP_DOCTOR:-0}"

echo "============================================================"
echo "  AIMP (All In My Power) — Unix/WSL2 Installer (v0.1.0)"
echo "============================================================"

if ! command -v cargo >/dev/null 2>&1; then
  echo "Error: Rust/Cargo not found in PATH. Install from https://rustup.rs first." >&2
  exit 1
fi

RELEASE_BIN="$REPO_ROOT/target/release/aimp"
if [[ "$SKIP_BUILD" != "1" || ! -x "$RELEASE_BIN" ]]; then
  echo "[1/4] Building aimp-cli (release)..."
  (cd "$REPO_ROOT" && cargo build --release -p aimp-cli)
fi

echo "[2/4] Installing aimp -> $INSTALL_DIR/aimp"
mkdir -p "$INSTALL_DIR"
cp -f "$RELEASE_BIN" "$INSTALL_DIR/aimp"
chmod +x "$INSTALL_DIR/aimp"

CONFIG_PATH="$REPO_ROOT/aimp.toml"
if [[ ! -f "$CONFIG_PATH" ]]; then
  "$INSTALL_DIR/aimp" config init --output "$CONFIG_PATH"
  echo "  -> Created starter config at $CONFIG_PATH (edit API keys before serving)."
else
  echo "  -> Preserved existing config: $CONFIG_PATH"
fi

echo "[3/4] Syncing Antigravity Plugin -> $PLUGIN_DIR"
if [[ -d "$REPO_ROOT/plugins/aimp" ]]; then
  mkdir -p "$PLUGIN_DIR/bin" "$PLUGIN_DIR/assets" "$PLUGIN_DIR/skills/aimp"
  cp -f "$REPO_ROOT/plugins/aimp/plugin.json" "$PLUGIN_DIR/plugin.json"
  cp -f "$REPO_ROOT/plugins/aimp/README.md" "$PLUGIN_DIR/README.md"
  cp -f "$REPO_ROOT/plugins/aimp/assets/logo.svg" "$PLUGIN_DIR/assets/logo.svg"
  cp -f "$REPO_ROOT/plugins/aimp/skills/aimp/SKILL.md" "$PLUGIN_DIR/skills/aimp/SKILL.md"
  cp -f "$RELEASE_BIN" "$PLUGIN_DIR/bin/aimp"
  chmod +x "$PLUGIN_DIR/bin/aimp"
  cat > "$PLUGIN_DIR/mcp_config.json" <<EOF
{
  "mcpServers": {
    "aimp_kernel": {
      "command": "$PLUGIN_DIR/bin/aimp",
      "args": ["mcp", "serve", "--kernel", "http://127.0.0.1:7070"]
    }
  }
}
EOF
  echo "  -> Antigravity plugin installed cleanly."
fi

if [[ "$SKIP_DOCTOR" != "1" ]]; then
  echo "[4/4] Running aimp doctor..."
  "$INSTALL_DIR/aimp" doctor --config "$CONFIG_PATH" || true
fi

echo ""
echo "Done! Start AIMP Kernel with:"
echo "  $INSTALL_DIR/aimp kernel serve --config $CONFIG_PATH --bind 127.0.0.1:7070 --with-local-node"
