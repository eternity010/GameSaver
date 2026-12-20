$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {
    Write-Host "[1/3] 编译 Release 只读 ETW 守护服务 (gamesaver-daemon)..." -ForegroundColor Cyan
    cargo build --release -p gamesaver-daemon
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    $binDir = Join-Path $repoRoot "crates\app-tauri\bin"
    New-Item -ItemType Directory -Force -Path $binDir | Out-Null
    $stagedDaemon = Join-Path $binDir "gamesaver-daemon-x86_64-pc-windows-msvc.exe"
    Copy-Item -Force (Join-Path $repoRoot "target\release\gamesaver-daemon.exe") $stagedDaemon
    Write-Host "[2/3] 已准备 Daemon sidecar: $stagedDaemon" -ForegroundColor Cyan

    Write-Host "[3/3] 打包 perMachine NSIS 安装包（内置自动装卸 Daemon 钩子）..." -ForegroundColor Cyan
    Push-Location (Join-Path $repoRoot "crates\app-tauri")
    try {
        & (Join-Path $repoRoot "ui\node_modules\.bin\tauri.cmd") build `
            --bundles nsis `
            --config tauri.installer.conf.json `
            --ignore-version-mismatches
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    } finally {
        Pop-Location
    }
} finally {
    Pop-Location
}
