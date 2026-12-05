#!/usr/bin/env pwsh
<#
.SYNOPSIS
  Local pre-push gate for CodeAgentCore. Mirrors the BotGate "pr" profile
  declared in bot-gate.toml plus the SSOT checks from .ci/check-core.sh.

.DESCRIPTION
  Run this before every commit that will be pushed. It performs, in order:
    1. SSOT layout, plugin catalog, test layout, plugin boundaries
    2. Schema and proto contract unit tests
    3. rustfmt --check on every changed .rs file
    4. cargo clippy --all-targets on the workspace
    5. cargo test on the packages that own the changed files, plus their
       workspace dependents (same selection .ci/mr_gate.py applies), or the
       whole workspace with -All.

  Exit code 0 means the change is safe to push. Any failing step stops the
  run and reports the failing command.

.PARAMETER All
  Test the whole workspace instead of only the affected packages.

.PARAMETER SkipTests
  Stop after clippy. Useful for a quick style pass.

.PARAMETER Base
  Commit to diff against when selecting files and packages. Defaults to
  upstream/master, then origin/master, then HEAD~1.

.EXAMPLE
  pwsh scripts/local-gate.ps1
  pwsh scripts/local-gate.ps1 -All
  pwsh scripts/local-gate.ps1 -SkipTests -Base HEAD~1
#>
[CmdletBinding()]
param(
    [switch]$All,
    [switch]$SkipTests,
    [string]$Base = ""
)

$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo

function Step($name) {
    Write-Host ""
    Write-Host "=== $name ===" -ForegroundColor Cyan
}

function Fail($message) {
    Write-Host ""
    Write-Host "FAILED: $message" -ForegroundColor Red
    exit 1
}

# The Windows Store ships a python3.exe stub that opens the Store page.
$python = (Get-Command python -ErrorAction SilentlyContinue).Source
if (-not $python) { $python = (Get-Command python3 -ErrorAction SilentlyContinue).Source }
if (-not $python) { Fail "Python is required for the layout and contract checks." }

Step "1/5 SSOT layout, plugin catalog, test layout, boundaries"
& $python -B scripts/check_ssot_layout.py
if ($LASTEXITCODE) { Fail "check_ssot_layout.py" }
& $python -B scripts/generate_core_plugin_catalog.py --check
if ($LASTEXITCODE) { Fail "generate_core_plugin_catalog.py --check" }
& $python -B scripts/check_test_layout.py
if ($LASTEXITCODE) { Fail "check_test_layout.py" }
& $python -B scripts/check_plugin_boundaries.py
if ($LASTEXITCODE) { Fail "check_plugin_boundaries.py" }

Step "2/5 Schema and proto contract tests"
& $python -B -m unittest discover -s contracts/schemas/tests
if ($LASTEXITCODE) { Fail "contracts/schemas/tests" }
& $python -B -m unittest discover -s contracts/proto/tests
if ($LASTEXITCODE) { Fail "contracts/proto/tests" }

if (-not $Base) {
    if (git rev-parse --verify --quiet upstream/master) { $Base = "upstream/master" }
    elseif (git rev-parse --verify --quiet origin/master) { $Base = "origin/master" }
    else { $Base = "HEAD~1" }
}

Step "3/5 rustfmt on changed Rust files"
$changed = @(git diff --name-only --diff-filter=ACMR $Base HEAD -- "*.rs")
if ($changed.Count -eq 0) {
    Write-Host "No Rust files changed since $Base."
} else {
    foreach ($file in $changed) {
        if (Test-Path -LiteralPath $file) {
            rustfmt --check --edition 2024 $file
            if ($LASTEXITCODE) { Fail "rustfmt --check $file" }
        }
    }
    Write-Host "$($changed.Count) Rust file(s) are formatted."
}

Step "4/5 cargo clippy"
cargo clippy --workspace --all-targets --locked
if ($LASTEXITCODE) { Fail "cargo clippy" }

if ($SkipTests) {
    Write-Host ""
    Write-Host "Skipped tests (-SkipTests)." -ForegroundColor Yellow
    exit 0
}

Step "5/5 cargo test"
if ($All) {
    cargo test --workspace --locked
    if ($LASTEXITCODE) { Fail "cargo test --workspace" }
} else {
    # Same selection as .ci/mr_gate.py: the packages that own a changed file,
    # then every workspace member that depends on them.
    $metadata = cargo metadata --format-version 1 --locked --offline --no-deps | ConvertFrom-Json
    if ($LASTEXITCODE) { Fail "cargo metadata" }
    $root = (Get-Location).Path
    $owners = @{}
    foreach ($package in $metadata.packages) {
        $dir = Split-Path -Parent $package.manifest_path
        $owners[$dir] = $package.name
    }
    $selected = New-Object System.Collections.Generic.HashSet[string]
    foreach ($file in $changed) {
        $full = [IO.Path]::GetFullPath((Join-Path $root $file))
        $dir = Split-Path -Parent $full
        while ($dir -and $dir.Length -ge $root.Length) {
            if ($owners.ContainsKey($dir)) { [void]$selected.Add($owners[$dir]); break }
            $dir = Split-Path -Parent $dir
        }
    }
    # Walk the path-dependency graph to include dependents.
    $dependents = @{}
    foreach ($package in $metadata.packages) {
        $dir = Split-Path -Parent $package.manifest_path
        foreach ($dependency in $package.dependencies) {
            if ($dependency.path) {
                $target = [IO.Path]::GetFullPath((Join-Path $dir $dependency.path))
                if (-not $dependents.ContainsKey($target)) { $dependents[$target] = New-Object System.Collections.Generic.List[string] }
                $dependents[$target].Add($package.name)
            }
        }
    }
    $pending = New-Object System.Collections.Generic.Queue[string]
    foreach ($name in $selected) { $pending.Enqueue($name) }
    while ($pending.Count) {
        $name = $pending.Dequeue()
        $dir = ($metadata.packages | Where-Object { $_.name -eq $name } | Select-Object -First 1).manifest_path
        $dir = Split-Path -Parent $dir
        foreach ($dependent in $dependents[$dir]) {
            if ($selected.Add($dependent)) { $pending.Enqueue($dependent) }
        }
    }
    if ($selected.Count -eq 0) {
        Write-Host "No workspace package owns the changed files; nothing to test."
    } else {
        $arguments = @("test", "--locked")
        foreach ($name in $selected) { $arguments += @("-p", $name) }
        Write-Host "Testing: $($selected -join ', ')"
        cargo @arguments
        if ($LASTEXITCODE) { Fail "cargo test (affected packages)" }
    }
}

Write-Host ""
Write-Host "All gate checks passed." -ForegroundColor Green
exit 0
