param(
    [string]$Version = "2.4.0",
    [string]$ContractsRev = "",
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
$cordisRoot = $cordisDir.Replace("\", "/")
$contractsRoot = $contractsRepo.Replace("\", "/")

if (-not $SkipCore) {
    Write-Host "=== [1/2] Building real AgentCore (codeagent.exe v$Version) ==="
    $useLocalPatch = (Test-Path $cordisDir) -and (Test-Path $contractsRepo)
    $wtDir = $null
    $patchFile = $null
    if ($useLocalPatch) {
        if ($ContractsRev) {
            $wtDir = Join-Path ([IO.Path]::GetTempPath()) ("codeagent-contracts-wt-" + [Guid]::NewGuid().ToString("N"))
            git -C $contractsRepo worktree add --detach $wtDir $ContractsRev | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "Failed to create AgentContracts worktree at $ContractsRev" }
            $contractsRoot = $wtDir.Replace("\", "/")
        }

        $patchFile = Join-Path ([IO.Path]::GetTempPath()) ("codeagent-core-patch-" + [Guid]::NewGuid().ToString("N") + ".toml")
        $patchToml = @"
[patch."ssh://git@gitcode.com/rit-cac/CodeAgent-Cordis.git"]
cordis-rs = { path = "$cordisRoot/crates/cordis-rs" }
cordis-plugin-sdk = { path = "$cordisRoot/crates/cordis-plugin-sdk" }
cordis-loader = { path = "$cordisRoot/crates/cordis-loader" }

[patch."ssh://git@gitcode.com/rit-cac/CodeAgentContracts.git"]
core-contracts = { path = "$contractsRoot/crates/core-contracts" }
core-domain-events = { path = "$contractsRoot/crates/core-domain-events" }
core-wire = { path = "$contractsRoot/crates/core-wire" }
core-proto = { path = "$contractsRoot/crates/core-proto" }
context-management-contracts = { path = "$contractsRoot/crates/context-management-contracts" }
agent-runtime-contracts = { path = "$contractsRoot/crates/agent-runtime-contracts" }
tool-execution-contracts = { path = "$contractsRoot/crates/tool-execution-contracts" }
model-access-contracts = { path = "$contractsRoot/crates/model-access-contracts" }
configuration-and-feature-flags-contracts = { path = "$contractsRoot/crates/configuration-and-feature-flags-contracts" }
identity-and-credentials-contracts = { path = "$contractsRoot/crates/identity-and-credentials-contracts" }
authorization-and-approval-contracts = { path = "$contractsRoot/crates/authorization-and-approval-contracts" }
background-jobs-contracts = { path = "$contractsRoot/crates/background-jobs-contracts" }
task-jobs-contracts = { path = "$contractsRoot/crates/task-jobs-contracts" }
observability-service-contracts = { path = "$contractsRoot/crates/observability-service-contracts" }
storage-contracts = { path = "$contractsRoot/crates/storage-contracts" }
fs-contracts = { path = "$contractsRoot/crates/fs-contracts" }
plugin-framework-contracts = { path = "$contractsRoot/crates/plugin-framework-contracts" }
sdk-integration-contracts = { path = "$contractsRoot/crates/sdk-integration-contracts" }
"@
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        [System.IO.File]::WriteAllText($patchFile, $patchToml, $utf8NoBom)
    }

    $lockFile = Join-Path $coreRoot "Cargo.lock"
    $lockBackup = Join-Path ([IO.Path]::GetTempPath()) ("codeagent-core-lock-" + [Guid]::NewGuid().ToString("N") + ".lock")
    if ($useLocalPatch -and (Test-Path $lockFile)) {
        Copy-Item $lockFile $lockBackup -Force
    }

    Push-Location $coreRoot
    $prevVer = $env:CODEAGENT3_VERSION
    $prevFetch = $env:CARGO_NET_GIT_FETCH_WITH_CLI
    try {
        $env:CODEAGENT3_VERSION = $Version
        $env:CARGO_NET_GIT_FETCH_WITH_CLI = "true"
        if ($patchFile) {
            cargo +1.100.1 build --release -p codeagent-core --bin codeagent --config $patchFile
        } else {
            cargo +1.100.1 build --release --locked -p codeagent-core --bin codeagent
        }
        if ($LASTEXITCODE -ne 0) { throw "AgentCore release build failed with exit code $LASTEXITCODE" }
    } finally {
        $env:CODEAGENT3_VERSION = $prevVer
        $env:CARGO_NET_GIT_FETCH_WITH_CLI = $prevFetch
        Pop-Location
        if (Test-Path $lockBackup) {
            Copy-Item $lockBackup $lockFile -Force
            Remove-Item -Force $lockBackup -ErrorAction SilentlyContinue
        }
        if ($wtDir) {
            git -C $contractsRepo worktree remove --force $wtDir 2>&1 | Out-Null
        }
        if ($patchFile) {
            Remove-Item -Force $patchFile -ErrorAction SilentlyContinue
        }
    }

    $coreExe = Join-Path $coreRoot "target\release\codeagent.exe"
    if (-not (Test-Path $coreExe)) { throw "Expected AgentCore binary missing: $coreExe" }
    $coreVerOut = & $coreExe --version
    if ($LASTEXITCODE -ne 0) { throw "AgentCore --version check failed" }
    Write-Host "Built AgentCore: $coreExe ($([Math]::Round((Get-Item $coreExe).Length / 1MB, 2)) MB) -> $coreVerOut"
}

if (-not $SkipTui) {
    Write-Host "=== [2/2] Building real AgentTUI (codeagent-tui.exe) ==="
    Push-Location $tuiRoot
    $prevFetch = $env:CARGO_NET_GIT_FETCH_WITH_CLI
    try {
        $env:CARGO_NET_GIT_FETCH_WITH_CLI = "true"
        cargo +1.100.1 build --release --locked -p codeagent-tui
        if ($LASTEXITCODE -ne 0) { throw "AgentTUI release build failed with exit code $LASTEXITCODE" }
    } finally {
        $env:CARGO_NET_GIT_FETCH_WITH_CLI = $prevFetch
        Pop-Location
    }

    $tuiExe = Join-Path $tuiRoot "target\release\codeagent-tui.exe"
    if (-not (Test-Path $tuiExe)) { throw "Expected AgentTUI binary missing: $tuiExe" }
    Write-Host "Built AgentTUI: $tuiExe ($([Math]::Round((Get-Item $tuiExe).Length / 1MB, 2)) MB)"
}
