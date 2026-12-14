param(
    [string]$Version = "2.4.0",
    [string]$Profile = "external",
    [string]$ProfileDir = "",
    [string]$CoreBin = "",
    [string]$TuiBin = "",
    [string]$WrsbBin = "",
    [switch]$BuildProduct,
    [switch]$RequireRealProduct,
    [switch]$IncludeSamplePlugin,
    [switch]$SkipCargoBuild
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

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

if ($BuildProduct) {
    Write-Host "=== [0/5] Building real AgentCore + AgentTUI binaries ==="
    & powershell -ExecutionPolicy Bypass -File (Join-Path $root "scripts\build-product-bins.ps1") -Version $Version
    if ($LASTEXITCODE -ne 0) { throw "build-product-bins.ps1 failed" }
}

Write-Host "=== [1/5] Checking assets & icons ==="
$iconIco = Join-Path $root "crates\installer-app\icons\icon.ico"
$heroPng = Join-Path $root "ui\src\assets\hero.png"
if (-not (Test-Path $iconIco) -or -not (Test-Path $heroPng)) {
    & powershell -ExecutionPolicy Bypass -File (Join-Path $root "scripts\extract-assets.ps1")
    if ($LASTEXITCODE -ne 0) { throw "extract-assets.ps1 failed" }
}

Write-Host "=== [2/5] Building offline WebView frontend ==="
& powershell -ExecutionPolicy Bypass -File (Join-Path $root "ui\build-ui.ps1")
if ($LASTEXITCODE -ne 0) { throw "ui/build-ui.ps1 failed" }

if (-not $SkipCargoBuild) {
    Write-Host "=== [3/5] Building Rust installer binaries (release) ==="
    Push-Location $root
    try {
        cargo build --release -p codeagent-installer-app -p codeagent-stub -p codeagent-tui-bridge
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }
    } finally {
        Pop-Location
    }
}

Write-Host "=== [4/5] Staging payload (Profile: $Profile) ==="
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
if ($RequireRealProduct) { $prepArgs += "-RequireRealProduct" }
& powershell @prepArgs
if ($LASTEXITCODE -ne 0) { throw "prepare-payload.ps1 failed" }

Write-Host "=== [5/5] Compiling minimal NSIS installer ==="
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
$viVersion = "$Version.0"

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
