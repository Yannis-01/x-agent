#!/usr/bin/env pwsh
<#
.SYNOPSIS
    Run the local pre-push gate for CodeAgentCore.

.DESCRIPTION
    This gate is also invoked by the shared pre-push wrapper. Workspace-level
    cargo fmt is split by package because Windows command length limits can
    otherwise make rustfmt fail with os error 206.
#>
[CmdletBinding()]
param(
    [string]$Base = "",
    [switch]$SkipTests,
    [switch]$Offline
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
$failed = $false

function Write-Section([string]$Name) {
    Write-Host ""
    Write-Host "=== $Name ===" -ForegroundColor Cyan
}

function Invoke-Step([string]$Name, [scriptblock]$Action) {
    Write-Section $Name
    & $Action
    if ($LASTEXITCODE -ne 0) {
        Write-Host "FAILED: $Name (exit $LASTEXITCODE)" -ForegroundColor Red
        $script:failed = $true
    }
}

Write-Section "Workspace metadata"
$metadata = cargo metadata --format-version 1 --no-deps --locked
if ($LASTEXITCODE -ne 0) {
    Write-Host "FAILED: cargo metadata (exit $LASTEXITCODE)" -ForegroundColor Red
    exit 1
}
$packages = ($metadata | ConvertFrom-Json).packages
$packageNames = @($packages | ForEach-Object { $_.name })
Write-Host "Discovered $($packageNames.Count) workspace packages."

Write-Section "Rust format (per package)"
foreach ($package in $packageNames) {
    Write-Host "cargo fmt --check -p $package"
    cargo fmt --check -p $package
    if ($LASTEXITCODE -ne 0) {
        Write-Host "FAILED: cargo fmt --check -p $package (exit $LASTEXITCODE)" -ForegroundColor Red
        $script:failed = $true
    }
}

Invoke-Step "Python: SSOT layout" { python -B scripts/check_ssot_layout.py }
Invoke-Step "Python: plugin catalog" { python -B scripts/generate_core_plugin_catalog.py --check }
Invoke-Step "Python: test layout" { python -B scripts/check_test_layout.py }
Invoke-Step "Python: schema contracts" { python -B -m unittest discover -s contracts/schemas/tests }
Invoke-Step "Python: proto contracts" { python -B -m unittest discover -s contracts/proto/tests }
Invoke-Step "Python: plugin boundaries" { python -B scripts/check_plugin_boundaries.py }
$principlesArgs = @("-B", "scripts/check_architecture_principles.py")
if ($Offline) { $principlesArgs += "--offline" }
Invoke-Step "Python: architecture principles" { python @principlesArgs }
Invoke-Step "Python: architecture constraints" { python -B scripts/check_architecture_constraints.py }
Invoke-Step "Python: domain purity" { python -B scripts/check_domain_purity.py }
Invoke-Step "Python: architecture ratchet" { python -B scripts/check_architecture_ratchet.py }
Invoke-Step "Python: service dependencies" { python -B scripts/check_service_dependencies.py }
Invoke-Step "Python: product definitions" { python -B scripts/check_product_definition.py --self-test }
Invoke-Step "Python: SBOM provenance" { python -B scripts/check_sbom_provenance.py }
Invoke-Step "Python: design authority" { python -B scripts/check_design_authority.py }
Invoke-Step "Python: spec-test traceability" { python -B scripts/check_spec_test_traceability.py }
Invoke-Step "Rust: clippy" { cargo clippy --workspace --all-targets --locked }

if (-not $SkipTests) {
    Invoke-Step "Rust: tests" { cargo test --workspace --locked }
}
else {
    Write-Host ""
    Write-Host "Tests skipped (-SkipTests)." -ForegroundColor Yellow
}

if ($failed) {
    exit 1
}

Write-Host ""
Write-Host "Local gate passed." -ForegroundColor Green
exit 0
