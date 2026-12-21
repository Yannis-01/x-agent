param(
    [string]$Version = "2.4.0",
    [string]$Profile = "external",
    [string]$ProfileDir = "",
    [string]$CoreBin = "",
    [string]$TuiBin = "",
    [string]$WrsbBin = "",
    [string]$PayloadDir = (Join-Path (Split-Path -Parent $PSScriptRoot) "payload"),
    [switch]$IncludeSamplePlugin,
    [switch]$RequireRealProduct,
    [switch]$RequireSandbox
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

Add-Type -AssemblyName System.IO.Compression.FileSystem

function New-ZipFromDirectory {
    param([string]$SourceDir, [string]$DestZip)
    if (Test-Path $DestZip) { Remove-Item -Force $DestZip }
    $parent = Split-Path -Parent $DestZip
    New-Item -ItemType Directory -Force -Path $parent | Out-Null
    [System.IO.Compression.ZipFile]::CreateFromDirectory($SourceDir, $DestZip, [System.IO.Compression.CompressionLevel]::Optimal, $false)
}

function Get-Sha256Hex {
    param([string]$FilePath)
    return (Get-FileHash -Path $FilePath -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-DirSizeBytes {
    param([string]$DirPath)
    $sum = (Get-ChildItem -Path $DirPath -Recurse -File | Measure-Object -Property Length -Sum).Sum
    if ($null -eq $sum) { return [uint64]0 }
    return [uint64]$sum
}

function Get-ZipUnpackedBytes {
    param([string]$ZipPath)
    $archive = [System.IO.Compression.ZipFile]::OpenRead($ZipPath)
    try {
        [uint64]$total = 0
        foreach ($entry in $archive.Entries) {
            $total += [uint64]$entry.Length
        }
        return $total
    } finally {
        $archive.Dispose()
    }
}

if (-not $ProfileDir) {
    $ProfileDir = Join-Path $root "profiles\$Profile"
}
if (-not (Test-Path $ProfileDir)) {
    throw "Profile directory not found: $ProfileDir"
}

$stubBin = Join-Path $root "target\release\codeagent-stub.exe"
$realCore = Join-Path $coreRoot "target\release\codeagent.exe"
$realTui = Join-Path $workspaceRoot "AgentTUI\target\release\codeagent-tui.exe"
$realWrsb = Join-Path $workspaceRoot "WinRestrictedSandbox\release\wrsb.exe"

if (-not $CoreBin) {
    if (Test-Path $realCore) { $CoreBin = $realCore }
    elseif (-not $RequireRealProduct) { $CoreBin = $stubBin }
}
if (-not $TuiBin) {
    if (Test-Path $realTui) { $TuiBin = $realTui }
    elseif (-not $RequireRealProduct) { $TuiBin = $stubBin }
}

if (-not $CoreBin -or -not (Test-Path $CoreBin)) { throw "Core binary not found: $CoreBin" }
if (-not $TuiBin -or -not (Test-Path $TuiBin)) { throw "TUI binary not found: $TuiBin" }

if (-not $WrsbBin) {
    if ($env:WRSB_BIN) { $WrsbBin = $env:WRSB_BIN }
    elseif (Test-Path $realWrsb) { $WrsbBin = $realWrsb }
}
if ($WrsbBin) {
    $WrsbBin = (Resolve-Path -LiteralPath $WrsbBin).ProviderPath
    if ((Split-Path -Leaf $WrsbBin) -ne "wrsb.exe") {
        throw "The sandbox program must be named wrsb.exe: $WrsbBin"
    }
    # The published archive ships a checksum next to the program; verify it when present.
    $sums = Join-Path (Split-Path -Parent $WrsbBin) "SHA256SUMS"
    if (Test-Path $sums) {
        $expected = ((Get-Content -LiteralPath $sums | Select-Object -First 1) -split '\s+')[0].ToLowerInvariant()
        if ((Get-Sha256Hex $WrsbBin) -ne $expected) {
            throw "SHA256 mismatch for the sandbox program: $WrsbBin"
        }
    }
} elseif ($RequireSandbox) {
    throw "Sandbox program not found: pass -WrsbBin <path to wrsb.exe>"
} elseif ($RequireRealProduct) {
    Write-Host "Optional WinRestrictedSandbox (wrsb.exe) not provided; packaging without optional sandbox component."
}

Write-Host "Staging payload (Profile: $ProfileDir, Core: $CoreBin, TUI: $TuiBin)..."

if (Test-Path $PayloadDir) { Remove-Item -Recurse -Force $PayloadDir }
New-Item -ItemType Directory -Force -Path $PayloadDir | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $PayloadDir "components") | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $PayloadDir "plugins") | Out-Null

$tempStage = Join-Path ([System.IO.Path]::GetTempPath()) ("codeagent-payload-stage-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tempStage | Out-Null

try {
    # 1. Copy profile configuration and plugin manifests/hooks
    $profileJson = Join-Path $ProfileDir "installer-profile.json"
    if (Test-Path $profileJson) {
        Copy-Item $profileJson (Join-Path $PayloadDir "installer-profile.json") -Force
    }

    $profilePluginsDir = Join-Path $ProfileDir "plugins"
    if (Test-Path $profilePluginsDir) {
        Copy-Item (Join-Path $profilePluginsDir "*") (Join-Path $PayloadDir "plugins") -Recurse -Force
    }

    if ($IncludeSamplePlugin) {
        $sampleSrc = Join-Path $root "examples\external-plugin"
        if (Test-Path $sampleSrc) {
            Copy-Item (Join-Path $sampleSrc "*") (Join-Path $PayloadDir "plugins") -Recurse -Force
        }
    }

    # 2. Core archive
    $coreStage = Join-Path $tempStage "core"
    New-Item -ItemType Directory -Force -Path (Join-Path $coreStage "bin\tui") | Out-Null
    New-Item -ItemType Directory -Force -Path (Join-Path $coreStage "config") | Out-Null
    Copy-Item $CoreBin (Join-Path $coreStage "bin\codeagent.exe") -Force
    Copy-Item $TuiBin (Join-Path $coreStage "bin\tui\codeagent-tui.exe") -Force
    # Glob and Grep run the ripgrep placed next to the product. The installer
    # only ships Windows x64 binaries, so that is the copy it carries.
    $bundledRg = Join-Path $coreRoot "vendor\ripgrep\x64-win32\rg.exe"
    if (-not (Test-Path -LiteralPath $bundledRg -PathType Leaf)) {
        throw "Bundled ripgrep not found: $bundledRg"
    }
    Copy-Item -LiteralPath $bundledRg -Destination (Join-Path $coreStage "bin\rg.exe") -Force
    Set-Content -Path (Join-Path $coreStage "config\default.yaml") -Value "mode: local`nversion: `"$Version`"`nprofile: `"$Profile`"`n" -Encoding UTF8

    $iconIco = Join-Path $root "crates\installer-app\icons\icon.ico"
    if (Test-Path $iconIco) {
        Copy-Item $iconIco (Join-Path $coreStage "codeagent.ico") -Force
    }

    $coreUnpacked = Get-DirSizeBytes $coreStage
    $coreZip = Join-Path $PayloadDir "core.zip"
    New-ZipFromDirectory -SourceDir $coreStage -DestZip $coreZip

    $entries = @(
        @{
            id = "core"
            rel_path = "core.zip"
            sha256 = (Get-Sha256Hex $coreZip)
            size_bytes = (Get-Item $coreZip).Length
            unpacked_bytes = $coreUnpacked
        }
    )

    # The real sandbox payload, when a sandbox program was supplied.
    $sandboxStage = $null
    if ($WrsbBin) {
        $sandboxStage = Join-Path $tempStage "comp_sandbox"
        New-Item -ItemType Directory -Force -Path $sandboxStage | Out-Null
        Copy-Item -LiteralPath $WrsbBin -Destination (Join-Path $sandboxStage "wrsb.exe") -Force
        $wrsbDir = Split-Path -Parent $WrsbBin
        foreach ($name in @("LICENSE", "NOTICE")) {
            $license = Join-Path $wrsbDir $name
            if (Test-Path -LiteralPath $license -PathType Leaf) {
                Copy-Item -LiteralPath $license -Destination (Join-Path $sandboxStage $name) -Force
            }
        }
    }

    # The sandbox component is built in: its payload is the sandbox program
    # itself, not a folder a plugin manifest points at.
    if ($sandboxStage) {
        $sandboxZip = Join-Path $PayloadDir "components\sandbox.zip"
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $sandboxZip) | Out-Null
        New-ZipFromDirectory -SourceDir $sandboxStage -DestZip $sandboxZip
        $entries += @{
            id = "sandbox"
            rel_path = "components/sandbox.zip"
            sha256 = (Get-Sha256Hex $sandboxZip)
            size_bytes = (Get-Item $sandboxZip).Length
            unpacked_bytes = (Get-DirSizeBytes $sandboxStage)
        }
    }

    # 3. Dynamically stage component payloads declared in plugins/*.plugin.json
    $pluginManifests = Get-ChildItem -Path (Join-Path $PayloadDir "plugins") -Filter "*.plugin.json" -File -ErrorAction SilentlyContinue
    $seenCompIds = New-Object 'System.Collections.Generic.HashSet[string]'
    foreach ($mf in $pluginManifests) {
        $parsed = (Get-Content -Raw -Encoding UTF8 $mf.FullName) | ConvertFrom-Json
        if (-not $parsed.components) { continue }
        foreach ($comp in $parsed.components) {
            $id = [string]$comp.id
            if (-not $id -or -not $seenCompIds.Add($id)) { continue }
            if ($id -eq "sandbox") {
                throw "Component id 'sandbox' is reserved for the built-in sandbox; remove it from $($mf.Name)."
            }

            $relZip = if ($comp.payload_zip) { [string]$comp.payload_zip } else { "components/$id.zip" }
            $normRel = $relZip.Replace("/", "\")
            $destZip = Join-Path $PayloadDir $normRel
            $destParent = Split-Path -Parent $destZip
            New-Item -ItemType Directory -Force -Path $destParent | Out-Null

            $profileZip = Join-Path $ProfileDir $normRel
            $profileDirComp = Join-Path $ProfileDir "components\$id"

            if (Test-Path $profileZip -PathType Leaf) {
                Copy-Item $profileZip $destZip -Force
                $compUnpacked = Get-ZipUnpackedBytes $destZip
            } elseif (Test-Path $profileDirComp -PathType Container) {
                $compUnpacked = Get-DirSizeBytes $profileDirComp
                New-ZipFromDirectory -SourceDir $profileDirComp -DestZip $destZip
            } else {
                $compStage = Join-Path $tempStage "comp_$id"
                New-Item -ItemType Directory -Force -Path $compStage | Out-Null
                $metaJson = @{
                    component = $id
                    profile = $Profile
                    version = $Version
                    packaged_at = (Get-Date).ToUniversalTime().ToString("o")
                } | ConvertTo-Json
                $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
                [System.IO.File]::WriteAllText((Join-Path $compStage "component-meta.json"), $metaJson, $utf8NoBom)
                $compUnpacked = Get-DirSizeBytes $compStage
                New-ZipFromDirectory -SourceDir $compStage -DestZip $destZip
            }

            $entries += @{
                id = $id
                rel_path = $relZip.Replace("\", "/")
                sha256 = (Get-Sha256Hex $destZip)
                size_bytes = (Get-Item $destZip).Length
                unpacked_bytes = $compUnpacked
            }
        }
    }

    $manifest = @{
        version = $Version
        entries = $entries
    }
    $manifestPath = Join-Path $PayloadDir "payload-manifest.json"
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($manifestPath, ($manifest | ConvertTo-Json -Depth 5), $utf8NoBom)
    Write-Host "Payload staged cleanly at $PayloadDir ($($entries.Count) verified entries)."
} finally {
    if (Test-Path $tempStage) {
        Remove-Item -Recurse -Force $tempStage
    }
}
