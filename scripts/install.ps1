<#
.SYNOPSIS
    AIMP (All In My Power) Windows One-Click Installer & Antigravity Plugin Sync
.DESCRIPTION
    Builds `aimp.exe` in release mode, installs it to %USERPROFILE%\.aimp\bin,
    initializes `aimp.toml` if missing (without overwriting secrets), installs/updates
    the decoupled Antigravity plugin under %USERPROFILE%\.gemini\config\plugins\aimp,
    and runs `aimp doctor`.
#>
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:USERPROFILE ".aimp\bin"),
    [string]$PluginDir = (Join-Path $env:USERPROFILE ".gemini\config\plugins\aimp"),
    [switch]$AddToPath,
    [switch]$SkipBuild,
    [switch]$SkipDoctor
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path

Write-Host "============================================================" -ForegroundColor Cyan
Write-Host "  AIMP (All In My Power) — Windows Installer (v0.1.0)" -ForegroundColor Cyan
Write-Host "============================================================" -ForegroundColor Cyan

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw "Rust/Cargo not found in PATH. Install from https://rustup.rs first."
}

$ReleaseExe = Join-Path $RepoRoot "target\release\aimp.exe"
if (-not $SkipBuild -or -not (Test-Path $ReleaseExe)) {
    Write-Host "[1/4] Building aimp-cli (release)..." -ForegroundColor Yellow
    Push-Location $RepoRoot
    try {
        cargo build --release -p aimp-cli
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }
    } finally {
        Pop-Location
    }
}

Write-Host "[2/4] Installing aimp.exe -> $InstallDir" -ForegroundColor Yellow
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
$DestExe = Join-Path $InstallDir "aimp.exe"
if (Test-Path $DestExe) {
    Move-Item -Force $DestExe "$DestExe.prev" -ErrorAction SilentlyContinue
}
Copy-Item -Force $ReleaseExe $DestExe

if ($AddToPath) {
    $CurrentUserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if ($CurrentUserPath -notlike "*$InstallDir*") {
        [Environment]::SetEnvironmentVariable("Path", "$CurrentUserPath;$InstallDir", "User")
        Write-Host "  -> Added $InstallDir to User PATH (restart terminal to take effect)." -ForegroundColor Green
    }
}

$ConfigPath = Join-Path $RepoRoot "aimp.toml"
if (-not (Test-Path $ConfigPath)) {
    & $DestExe config init --output $ConfigPath
    Write-Host "  -> Created starter config at $ConfigPath (edit API keys before serving)." -ForegroundColor Green
} else {
    Write-Host "  -> Preserved existing config: $ConfigPath" -ForegroundColor DarkGray
}

Write-Host "[3/4] Syncing Antigravity Plugin -> $PluginDir" -ForegroundColor Yellow
$SrcPlugin = Join-Path $RepoRoot "plugins\aimp"
if (Test-Path $SrcPlugin) {
    New-Item -ItemType Directory -Force -Path (Join-Path $PluginDir "bin") | Out-Null
    New-Item -ItemType Directory -Force -Path (Join-Path $PluginDir "assets") | Out-Null
    New-Item -ItemType Directory -Force -Path (Join-Path $PluginDir "skills\aimp") | Out-Null
    Copy-Item -Force (Join-Path $SrcPlugin "plugin.json") (Join-Path $PluginDir "plugin.json")
    Copy-Item -Force (Join-Path $SrcPlugin "README.md") (Join-Path $PluginDir "README.md")
    Copy-Item -Force (Join-Path $SrcPlugin "assets\logo.svg") (Join-Path $PluginDir "assets\logo.svg")
    Copy-Item -Force (Join-Path $SrcPlugin "skills\aimp\SKILL.md") (Join-Path $PluginDir "skills\aimp\SKILL.md")

    $PluginExe = Join-Path $PluginDir "bin\aimp.exe"
    if (Test-Path $PluginExe) {
        Move-Item -Force $PluginExe "$PluginExe.prev" -ErrorAction SilentlyContinue
    }
    Copy-Item -Force $ReleaseExe $PluginExe

    $PluginMcpJson = @{
        mcpServers = @{
            aimp_kernel = @{
                command = ($PluginExe -replace "\\", "/")
                args = @("mcp", "serve", "--kernel", "http://127.0.0.1:7070")
            }
        }
    } | ConvertTo-Json -Depth 4
    Set-Content -Path (Join-Path $PluginDir "mcp_config.json") -Value $PluginMcpJson -Encoding UTF8
    Write-Host "  -> Antigravity plugin installed cleanly." -ForegroundColor Green
}

if (-not $SkipDoctor) {
    Write-Host "[4/4] Running aimp doctor..." -ForegroundColor Yellow
    & $DestExe doctor --config $ConfigPath
}

Write-Host "`nDone! Start AIMP Kernel with:" -ForegroundColor Green
Write-Host "  `"$DestExe`" kernel serve --config `"$ConfigPath`" --bind 127.0.0.1:7070 --with-local-node" -ForegroundColor Cyan
