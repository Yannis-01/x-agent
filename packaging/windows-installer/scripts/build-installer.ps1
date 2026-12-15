param(
    [string]$Version = "2.4.0",
    [string]$Profile = "external",
    [string]$ProfileDir = "",
    [string]$CoreBin = "",
    [string]$TuiBin = "",
    [string]$WrsbBin = "",
    [string]$Toolchain = "",
    [string]$ProductToolchain = "1.100.1",
    [string]$CoreRef = "",
    [switch]$SkipSync,
    [switch]$SkipProductBuild,
    [switch]$UseStub,
    [switch]$UseLocalPatch,
    [switch]$BuildProduct,
    [switch]$RequireRealProduct,
    [switch]$RequireSandbox,
    [switch]$IncludeSamplePlugin,
    [switch]$SkipCargoBuild
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$inRepoCandidate = Split-Path -Parent (Split-Path -Parent $root)
if (Test-Path (Join-Path $inRepoCandidate "apps\server\Cargo.toml")) {
    $coreRoot = $inRepoCandidate
    $workspaceRoot = Split-Path -Parent $coreRoot
} else {
    $workspaceRoot = Split-Path -Parent $root
    $coreRoot = Join-Path $workspaceRoot "AgentCore"
}

function Get-ViProductVersion {
    param([string]$Ver)
    $cleaned = $Ver.Trim().TrimStart('v', 'V')
    $corePart = ($cleaned -split '[-+]', 2)[0]
    $nums = New-Object 'System.Collections.Generic.List[int]'
    foreach ($piece in ($corePart -split '\.')) {
        if ($piece -match '^\d+$') {
            $nums.Add([Math]::Min([int]$piece, 65535))
        } else {
            break
        }
    }
    while ($nums.Count -lt 4) { $nums.Add(0) }
    return ($nums[0..3] -join '.')
}

function Find-MakeNsis {
    $cmd = Get-Command makensis -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }

    $candidates = @(
        (Join-Path $root ".tools\nsis\makensis.exe"),
        "C:\Program Files (x86)\NSIS\makensis.exe",
        "C:\Program Files\NSIS\makensis.exe",
        (Join-Path $env:LOCALAPPDATA "Programs\NSIS\makensis.exe")
    )
    foreach ($c in $candidates) {
        if ($c -and (Test-Path $c)) { return $c }
    }
    return $null
}

function Sync-WorkspaceRepos {
    param([string]$WorkspaceDir)
    $repos = @("AgentContracts", "AgentCordis", "AgentTUI", "AgentCore")
    foreach ($repoName in $repos) {
        $repoPath = Join-Path $WorkspaceDir $repoName
        if (-not (Test-Path (Join-Path $repoPath ".git"))) {
            Write-Host "  [$repoName] skipped (git repository not found at $repoPath)"
            continue
        }

        $remotes = @(git -C $repoPath remote)
        $remote = if ($remotes -contains "upstream") { "upstream" } elseif ($remotes -contains "origin") { "origin" } else { "" }
        if (-not $remote) {
            Write-Host "  [$repoName] skipped (no upstream/origin remote configured)"
            continue
        }

        git -C $repoPath fetch $remote --prune
        if ($LASTEXITCODE -ne 0) {
            throw "git fetch $remote failed for $repoName (pass -SkipSync for offline builds)."
        }

        $prevEap = $ErrorActionPreference
        $ErrorActionPreference = "Continue"
        git -C $repoPath rev-parse --verify "$remote/master" 2>&1 | Out-Null
        $hasMaster = ($LASTEXITCODE -eq 0)
        $defaultBranch = "master"
        if (-not $hasMaster) {
            git -C $repoPath rev-parse --verify "$remote/main" 2>&1 | Out-Null
            if ($LASTEXITCODE -eq 0) { $defaultBranch = "main" }
        }
        $ErrorActionPreference = $prevEap

        $curBranch = (git -C $repoPath branch --show-current).Trim()
        $dirty = @(git -C $repoPath status --porcelain)

        if ($curBranch -eq $defaultBranch -and $dirty.Count -eq 0) {
            git -C $repoPath merge --ff-only "$remote/$defaultBranch"
            if ($LASTEXITCODE -ne 0) {
                Write-Warning "  [$repoName] $defaultBranch cannot fast-forward to $remote/$defaultBranch; keeping current HEAD."
            }
        } else {
            $prevEap = $ErrorActionPreference
            $ErrorActionPreference = "Continue"
            git -C $repoPath fetch $remote "${defaultBranch}:${defaultBranch}" 2>&1 | Out-Null
            $ffCode = $LASTEXITCODE
            $ErrorActionPreference = $prevEap
            if ($ffCode -ne 0) {
                Write-Warning "  [$repoName] local $defaultBranch has diverged from $remote/$defaultBranch; leaving $defaultBranch untouched."
            }
        }

        $headSha = (git -C $repoPath rev-parse --short HEAD).Trim()
        $branchLabel = if ($curBranch) { $curBranch } else { "detached" }
        $dirtyTag = if ($dirty.Count -gt 0) { " (dirty)" } else { "" }
        Write-Host "  [$repoName] branch=$branchLabel$dirtyTag head=$headSha (synced $remote/$defaultBranch)"
    }
}

if (-not $UseStub -and -not $SkipSync) {
    Write-Host "=== [0/6] Syncing upstream repositories ==="
    Sync-WorkspaceRepos -WorkspaceDir $workspaceRoot
} else {
    $reason = if ($UseStub) { "-UseStub" } else { "-SkipSync" }
    Write-Host "=== [0/6] Skipping git sync ($reason) ==="
}

$shouldBuildProduct = (-not $UseStub) -and ((-not $SkipProductBuild) -or $BuildProduct)
if ($shouldBuildProduct -and (-not $CoreBin -or -not $TuiBin)) {
    Write-Host "=== [1/6] Building real AgentCore + AgentTUI binaries ==="
    $binArgs = @(
        "-ExecutionPolicy", "Bypass",
        "-File", (Join-Path $root "scripts\build-product-bins.ps1"),
        "-Version", $Version,
        "-Toolchain", $ProductToolchain
    )
    if ($CoreRef) { $binArgs += @("-CoreRef", $CoreRef) }
    if ($UseLocalPatch) { $binArgs += "-UseLocalPatch" }
    if ($CoreBin) { $binArgs += "-SkipCore" }
    if ($TuiBin) { $binArgs += "-SkipTui" }
    & powershell @binArgs
    if ($LASTEXITCODE -ne 0) { throw "build-product-bins.ps1 failed" }
} elseif ($UseStub) {
    Write-Host "=== [1/6] Skipping product binary build (-UseStub) ==="
} else {
    Write-Host "=== [1/6] Reusing existing product binaries ==="
}

Write-Host "=== [2/6] Checking assets & icons ==="
$iconIco = Join-Path $root "crates\installer-app\icons\icon.ico"
$heroPng = Join-Path $root "ui\src\assets\hero.png"
if (-not (Test-Path $iconIco) -or -not (Test-Path $heroPng)) {
    & powershell -ExecutionPolicy Bypass -File (Join-Path $root "scripts\extract-assets.ps1")
    if ($LASTEXITCODE -ne 0) { throw "extract-assets.ps1 failed" }
}

Write-Host "=== [3/6] Building offline WebView frontend ==="
& powershell -ExecutionPolicy Bypass -File (Join-Path $root "ui\build-ui.ps1")
if ($LASTEXITCODE -ne 0) { throw "ui/build-ui.ps1 failed" }

if (-not $SkipCargoBuild) {
    Write-Host "=== [4/6] Building Rust installer binaries (release) ==="
    Push-Location $root
    try {
        $cargoArgs = @()
        if ($Toolchain) { $cargoArgs += "+$Toolchain" }
        $cargoArgs += @("build", "--release", "-p", "codeagent-installer-app", "-p", "codeagent-stub", "-p", "codeagent-tui-bridge")
        & cargo @cargoArgs
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }
    } finally {
        Pop-Location
    }
} else {
    Write-Host "=== [4/6] Reusing existing installer UI binary (-SkipCargoBuild) ==="
}

$useRealProduct = (-not $UseStub) -or [bool]$RequireRealProduct

Write-Host "=== [5/6] Staging payload (Profile: $Profile) ==="
$prepArgs = @(
    "-ExecutionPolicy", "Bypass",
    "-File", (Join-Path $root "scripts\prepare-payload.ps1"),
    "-Version", $Version,
    "-Profile", $Profile
)
if ($ProfileDir) { $prepArgs += @("-ProfileDir", $ProfileDir) }
if ($CoreBin) { $prepArgs += @("-CoreBin", $CoreBin) }
if ($TuiBin) { $prepArgs += @("-TuiBin", $TuiBin) }
if ($WrsbBin) { $prepArgs += @("-WrsbBin", $WrsbBin) }
if ($IncludeSamplePlugin) { $prepArgs += "-IncludeSamplePlugin" }
if ($useRealProduct) { $prepArgs += "-RequireRealProduct" }
if ($RequireSandbox) { $prepArgs += "-RequireSandbox" }
& powershell @prepArgs
if ($LASTEXITCODE -ne 0) { throw "prepare-payload.ps1 failed" }

Write-Host "=== [6/6] Compiling minimal NSIS installer ==="
$makensis = Find-MakeNsis
if (-not $makensis) {
    throw "makensis.exe not found! Install NSIS (winget install NSIS.NSIS) or place portable NSIS under .tools\nsis\."
}

$distDir = Join-Path $root "dist"
New-Item -ItemType Directory -Force -Path $distDir | Out-Null

$installerUiExe = Join-Path $root "target\release\codeagent-installer-ui.exe"
$payloadDir = Join-Path $root "payload"
$profileTag = if ($Profile -eq "external") { "" } else { "-$Profile" }
$outputExe = Join-Path $distDir "CodeAgent-Setup-$Version$profileTag-x64.exe"
$viVersion = Get-ViProductVersion -Ver $Version

if (Test-Path $outputExe) {
    Remove-Item -Force $outputExe -ErrorAction SilentlyContinue
    if (Test-Path $outputExe) {
        try {
            $prevExe = "$outputExe.prev.$(Get-Date -Format 'HHmmss')"
            Move-Item -Path $outputExe -Destination $prevExe -Force -ErrorAction Stop
        } catch {
            $stamp = Get-Date -Format "yyyyMMdd-HHmmss"
            $fallbackExe = Join-Path $distDir "CodeAgent-Setup-$Version$profileTag-x64-$stamp.exe"
            Write-Warning "Existing $outputExe is currently open/locked; writing new installer to $fallbackExe instead."
            $outputExe = $fallbackExe
        }
    }
}

$versionNsh = Join-Path $root "nsis\version.nsh"
$versionNshContent = @"
!define PRODUCT_NAME "CodeAgent"
!define PRODUCT_PUBLISHER "CodeAgent"
!define PRODUCT_VERSION "$Version"
!define VI_VERSION "$viVersion"
!define OUTPUT_EXE "$outputExe"
!define ICON_PATH "$iconIco"
!define INSTALLER_UI_EXE "$installerUiExe"
!define PAYLOAD_DIR "$payloadDir"
"@
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText($versionNsh, $versionNshContent, $utf8NoBom)

& $makensis (Join-Path $root "nsis\installer.nsi")
if ($LASTEXITCODE -ne 0) { throw "makensis failed with exit code $LASTEXITCODE" }

$hash = (Get-FileHash -Path $outputExe -Algorithm SHA256).Hash.ToLowerInvariant()
"$hash  $(Split-Path -Leaf $outputExe)" | Set-Content -Path "$outputExe.sha256" -Encoding ASCII
$sizeMB = [Math]::Round((Get-Item $outputExe).Length / 1MB, 2)
Write-Host ""
Write-Host "Installer packaged successfully:"
Write-Host "  Output : $outputExe ($sizeMB MB)"
Write-Host "  SHA256 : $hash"
