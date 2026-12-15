param(
    [string]$Version = "2.4.0",
    [string]$ContractsRev = "",
    [string]$Toolchain = "1.100.1",
    [string]$CoreRef = "",
    [switch]$UseLocalPatch,
    [switch]$SkipCore,
    [switch]$SkipTui
)

$ErrorActionPreference = "Stop"
$installerRoot = Split-Path -Parent $PSScriptRoot
$inRepoCandidate = Split-Path -Parent (Split-Path -Parent $installerRoot)
if (Test-Path (Join-Path $inRepoCandidate "apps\server\Cargo.toml")) {
    $coreRoot = $inRepoCandidate
    $workspaceRoot = Split-Path -Parent $coreRoot
} else {
    $workspaceRoot = Split-Path -Parent $installerRoot
    $coreRoot = Join-Path $workspaceRoot "AgentCore"
}
$tuiRoot = Join-Path $workspaceRoot "AgentTUI"
$cordisDir = Join-Path $workspaceRoot "AgentCordis"
$contractsRepo = Join-Path $workspaceRoot "AgentContracts"

function Get-LocalCratePatchLines {
    param([string]$CratesDir)
    $lines = @()
    if (-not (Test-Path $CratesDir)) { return $lines }
    foreach ($dir in (Get-ChildItem -Path $CratesDir -Directory | Sort-Object Name)) {
        $manifest = Join-Path $dir.FullName "Cargo.toml"
        if (-not (Test-Path $manifest)) { continue }
        $raw = Get-Content -LiteralPath $manifest -Raw -Encoding UTF8
        if ($raw -match '(?m)^\s*"?name"?\s*=\s*"([^"]+)"') {
            $pkgName = $Matches[1]
            $cratePath = $dir.FullName.Replace("\", "/")
            $lines += "$pkgName = { path = `"$cratePath`" }"
        }
    }
    return $lines
}

if (-not $SkipCore) {
    Write-Host "=== [1/2] Building real AgentCore (codeagent.exe v$Version) ==="
    $enablePatch = [bool]($UseLocalPatch -or $ContractsRev)
    $wtDir = $null
    $coreWorktree = $null
    $patchFile = $null
    $effectiveCoreRoot = $coreRoot

    if ($CoreRef) {
        $coreWorktree = Join-Path ([IO.Path]::GetTempPath()) ("codeagent-core-wt-" + [Guid]::NewGuid().ToString("N"))
        Write-Host "Checking out AgentCore worktree at $CoreRef -> $coreWorktree"
        git -C $coreRoot worktree add --detach $coreWorktree $CoreRef | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Failed to create AgentCore worktree at $CoreRef" }
        $effectiveCoreRoot = $coreWorktree
    }

    if ($enablePatch) {
        if (-not (Test-Path $cordisDir) -or -not (Test-Path $contractsRepo)) {
            if ($coreWorktree) { git -C $coreRoot worktree remove --force $coreWorktree 2>&1 | Out-Null }
            throw "Local patch requested, but AgentCordis or AgentContracts directory was not found under $workspaceRoot"
        }
        $effectiveContractsRoot = $contractsRepo
        if ($ContractsRev) {
            $wtDir = Join-Path ([IO.Path]::GetTempPath()) ("codeagent-contracts-wt-" + [Guid]::NewGuid().ToString("N"))
            git -C $contractsRepo worktree add --detach $wtDir $ContractsRev | Out-Null
            if ($LASTEXITCODE -ne 0) {
                if ($coreWorktree) { git -C $coreRoot worktree remove --force $coreWorktree 2>&1 | Out-Null }
                throw "Failed to create AgentContracts worktree at $ContractsRev"
            }
            $effectiveContractsRoot = $wtDir
        }

        $cordisPatches = Get-LocalCratePatchLines (Join-Path $cordisDir "crates")
        $contractsPatches = Get-LocalCratePatchLines (Join-Path $effectiveContractsRoot "crates")
        $patchSections = @()
        if ($cordisPatches.Count -gt 0) {
            $patchSections += '[patch."ssh://git@gitcode.com/rit-cac/CodeAgent-Cordis.git"]'
            $patchSections += $cordisPatches
            $patchSections += ""
        }
        if ($contractsPatches.Count -gt 0) {
            $patchSections += '[patch."ssh://git@gitcode.com/rit-cac/CodeAgentContracts.git"]'
            $patchSections += $contractsPatches
            $patchSections += ""
        }

        $patchFile = Join-Path ([IO.Path]::GetTempPath()) ("codeagent-core-patch-" + [Guid]::NewGuid().ToString("N") + ".toml")
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        [System.IO.File]::WriteAllText($patchFile, ($patchSections -join "`n"), $utf8NoBom)
    }

    $lockFile = Join-Path $effectiveCoreRoot "Cargo.lock"
    $lockBackup = $null
    if ($patchFile -and (Test-Path $lockFile)) {
        $lockBackup = Join-Path ([IO.Path]::GetTempPath()) ("codeagent-core-lock-" + [Guid]::NewGuid().ToString("N") + ".lock")
        Copy-Item $lockFile $lockBackup -Force
    }

    $coreTargetDir = Join-Path $coreRoot "target"
    Push-Location $effectiveCoreRoot
    $prevVer = $env:CODEAGENT3_VERSION
    $prevFetch = $env:CARGO_NET_GIT_FETCH_WITH_CLI
    $prevTargetDir = $env:CARGO_TARGET_DIR
    try {
        $env:CODEAGENT3_VERSION = $Version
        $env:CARGO_NET_GIT_FETCH_WITH_CLI = "true"
        $env:CARGO_TARGET_DIR = $coreTargetDir
        $cargoArgs = @()
        if ($Toolchain) { $cargoArgs += "+$Toolchain" }
        if ($patchFile) {
            $cargoArgs += @("build", "--release", "-p", "codeagent-core", "--bin", "codeagent", "--config", $patchFile)
        } else {
            $cargoArgs += @("build", "--release", "--locked", "-p", "codeagent-core", "--bin", "codeagent")
        }
        Write-Host "Running: cargo $($cargoArgs -join ' ')"
        & cargo @cargoArgs
        if ($LASTEXITCODE -ne 0) { throw "AgentCore release build failed with exit code $LASTEXITCODE" }
    } finally {
        $env:CODEAGENT3_VERSION = $prevVer
        $env:CARGO_NET_GIT_FETCH_WITH_CLI = $prevFetch
        $env:CARGO_TARGET_DIR = $prevTargetDir
        Pop-Location
        if ($lockBackup -and (Test-Path $lockBackup)) {
            Copy-Item $lockBackup $lockFile -Force
            Remove-Item -Force $lockBackup -ErrorAction SilentlyContinue
        }
        if ($wtDir) {
            $prevEap = $ErrorActionPreference
            $ErrorActionPreference = "Continue"
            git -C $contractsRepo worktree remove --force $wtDir 2>&1 | Out-Null
            $ErrorActionPreference = $prevEap
        }
        if ($coreWorktree) {
            $prevEap = $ErrorActionPreference
            $ErrorActionPreference = "Continue"
            git -C $coreRoot worktree remove --force $coreWorktree 2>&1 | Out-Null
            $ErrorActionPreference = $prevEap
        }
        if ($patchFile) {
            Remove-Item -Force $patchFile -ErrorAction SilentlyContinue
        }
    }

    $coreExe = Join-Path $coreRoot "target\release\codeagent.exe"
    if (-not (Test-Path $coreExe)) { throw "Expected AgentCore binary missing: $coreExe" }
    $coreVerOut = & $coreExe --version
    if ($LASTEXITCODE -ne 0) { throw "AgentCore --version check failed" }
    $coreItem = Get-Item $coreExe
    Write-Host "Built AgentCore: $coreExe ($([Math]::Round($coreItem.Length / 1MB, 2)) MB) -> $coreVerOut [Modified: $($coreItem.LastWriteTime.ToString('yyyy-MM-dd HH:mm:ss'))]"
}

if (-not $SkipTui) {
    Write-Host "=== [2/2] Building real AgentTUI (codeagent-tui.exe) ==="
    Push-Location $tuiRoot
    $prevFetch = $env:CARGO_NET_GIT_FETCH_WITH_CLI
    try {
        $env:CARGO_NET_GIT_FETCH_WITH_CLI = "true"
        $tuiArgs = @()
        if ($Toolchain) { $tuiArgs += "+$Toolchain" }
        $tuiArgs += @("build", "--release", "--locked", "-p", "codeagent-tui", "--bin", "codeagent-tui")
        Write-Host "Running: cargo $($tuiArgs -join ' ')"
        & cargo @tuiArgs
        if ($LASTEXITCODE -ne 0) { throw "AgentTUI release build failed with exit code $LASTEXITCODE" }
    } finally {
        $env:CARGO_NET_GIT_FETCH_WITH_CLI = $prevFetch
        Pop-Location
    }

    $tuiExe = Join-Path $tuiRoot "target\release\codeagent-tui.exe"
    if (-not (Test-Path $tuiExe)) { throw "Expected AgentTUI binary missing: $tuiExe" }
    $tuiItem = Get-Item $tuiExe
    Write-Host "Built AgentTUI: $tuiExe ($([Math]::Round($tuiItem.Length / 1MB, 2)) MB) [Modified: $($tuiItem.LastWriteTime.ToString('yyyy-MM-dd HH:mm:ss'))]"
}
