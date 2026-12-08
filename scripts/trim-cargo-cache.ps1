# Enforce independent size limits on the Cargo build cache.
#
# Cargo has no built-in cache cap. This helper measures the target directory and
# the Cargo Home registry cache separately, then trims the least recently used
# entries in each location until that location is under its own limit. Trimming
# only removes artifacts Cargo can rebuild or re-download: fingerprints go last,
# and the registry index stays because offline builds depend on it.
param(
    [ValidateSet('all', 'target', 'registry')]
    [string]$Scope = 'all',

    # Independent limits in GB; 0 disables the limit for that location.
    [ValidateRange(0, 4096)]
    [double]$MaxTargetGB = 20,
    [ValidateRange(0, 4096)]
    [double]$MaxRegistryGB = 6,

    # Optional age limits in days; 0 keeps a location size-only.
    [ValidateRange(0, 3650)]
    [int]$TargetMaxAgeDays = 0,
    [ValidateRange(0, 3650)]
    [int]$RegistryMaxAgeDays = 0,

    [string]$TargetDir,
    [string]$CargoHome,
    [switch]$DryRun,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'

$repoRoot = [IO.Path]::GetFullPath((Split-Path -Parent $PSScriptRoot))
$separator = [IO.Path]::DirectorySeparatorChar
$gigabyte = [double](1GB)
$poolNames = @('incremental', 'examples', 'build', 'deps', '.fingerprint')
# Trim the cheapest to regenerate first: incremental state, examples, then unit
# outputs and artifacts, and finally the fingerprints that track them. Cargo's
# build directory layout decides what a pool holds: classic layouts keep build
# script output in build/ and artifacts in deps/, while the newer per-unit
# layout keeps both in build/<package>/<hash>/, so a removed unit rebuilds.
$poolPriority = @{ incremental = 0; examples = 1; build = 2; deps = 3; '.fingerprint' = 4 }
$lockNames = @('.cargo-lock', '.cargo-build-lock', '.cargo-artifact-lock')

function Stop-Trim([string]$Message, [int]$Code = 2) {
    [Console]::Error.WriteLine($Message)
    exit $Code
}

function Get-LongPath([string]$Path) {
    if ($Path.StartsWith('\\?\')) { return $Path }
    if ($Path.StartsWith('\\')) { return '\\?\UNC\' + $Path.TrimStart('\') }
    return '\\?\' + $Path
}

function Test-PathUnder {
    param([string]$Path, [string]$Parent)
    $child = $Path.TrimEnd($separator, [IO.Path]::AltDirectorySeparatorChar)
    $root = $Parent.TrimEnd($separator, [IO.Path]::AltDirectorySeparatorChar)
    if ([string]::Equals($child, $root, [StringComparison]::OrdinalIgnoreCase)) { return $true }
    return $child.StartsWith($root + $separator, [StringComparison]::OrdinalIgnoreCase)
}

function Format-Bytes([double]$Bytes) {
    if ($Bytes -ge 1GB) { return ('{0:N2} GB' -f ($Bytes / 1GB)) }
    if ($Bytes -ge 1MB) { return ('{0:N2} MB' -f ($Bytes / 1MB)) }
    if ($Bytes -ge 1KB) { return ('{0:N2} KB' -f ($Bytes / 1KB)) }
    return ('{0:N0} B' -f $Bytes)
}

# Size of a file or directory tree. Registry sources and target trees nest deep
# enough on Windows to need the \\?\ prefix, so every read goes through it.
function Measure-CachedBytes([string]$Path) {
    $longPath = Get-LongPath $Path
    try { $attributes = [IO.File]::GetAttributes($longPath) }
    catch { return 0L }
    if (($attributes -band [IO.FileAttributes]::Directory) -ne [IO.FileAttributes]::Directory) {
        try { return ([IO.FileInfo]::new($longPath)).Length } catch { return 0L }
    }
    $total = 0L
    $pending = [System.Collections.Generic.Stack[string]]::new()
    $pending.Push($longPath)
    while ($pending.Count -gt 0) {
        $current = $pending.Pop()
        $entries = $null
        try { $entries = [IO.Directory]::GetFileSystemEntries($current) }
        catch { continue }
        foreach ($entry in $entries) {
            try { $entryAttributes = [IO.File]::GetAttributes($entry) }
            catch { continue }
            if (($entryAttributes -band [IO.FileAttributes]::ReparsePoint) -eq [IO.FileAttributes]::ReparsePoint) { continue }
            if (($entryAttributes -band [IO.FileAttributes]::Directory) -eq [IO.FileAttributes]::Directory) {
                $pending.Push($entry)
            } else {
                try { $total += ([IO.FileInfo]::new($entry)).Length } catch { }
            }
        }
    }
    return $total
}

function Remove-CachedPath([string]$Path) {
    $longPath = Get-LongPath $Path
    $attributes = [IO.File]::GetAttributes($longPath)
    if (($attributes -band [IO.FileAttributes]::Directory) -eq [IO.FileAttributes]::Directory) {
        [IO.Directory]::Delete($longPath, $true)
    } else {
        [IO.File]::Delete($longPath)
    }
}

# True when another process holds the file, which is how Cargo signals a build
# writing the same profile directory or package cache.
function Test-FileLocked([string]$Path) {
    $longPath = Get-LongPath $Path
    try { [void][IO.File]::GetAttributes($longPath) }
    catch { return $false }
    $stream = $null
    try {
        $stream = [IO.File]::Open($longPath, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
        return $false
    } catch [System.IO.IOException] {
        return $true
    } catch [System.UnauthorizedAccessException] {
        return $true
    } finally {
        if ($stream) { $stream.Dispose() }
    }
}

function Get-ProfileDirectories([string]$Root) {
    $profiles = [System.Collections.Generic.List[string]]::new()
    foreach ($first in @(Get-ChildItem -LiteralPath $Root -Directory -Force -ErrorAction SilentlyContinue)) {
        $profiles.Add($first.FullName)
        foreach ($profileName in @('debug', 'release')) {
            $nested = Join-Path $first.FullName $profileName
            if (Test-Path -LiteralPath $nested -PathType Container) { $profiles.Add($nested) }
        }
    }
    return $profiles
}

# A real Cargo target directory holds at least one profile or output folder;
# anything else is probably a mistyped -TargetDir and must not be trimmed.
function Test-TargetLayout([string]$Root) {
    foreach ($name in @('debug', 'release', 'incremental', 'build', 'deps', 'product-cli')) {
        if (Test-Path -LiteralPath (Join-Path $Root $name)) { return $true }
    }
    foreach ($first in @(Get-ChildItem -LiteralPath $Root -Directory -Force -ErrorAction SilentlyContinue)) {
        foreach ($profileName in @('debug', 'release')) {
            if (Test-Path -LiteralPath (Join-Path $first.FullName $profileName)) { return $true }
        }
    }
    return $false
}

function Get-PoolDirectories([string]$Root) {
    $pools = [System.Collections.Generic.List[string]]::new()
    foreach ($profile in @(Get-ProfileDirectories -Root $Root)) {
        foreach ($poolName in $poolNames) {
            $pool = Join-Path $profile $poolName
            if (Test-Path -LiteralPath $pool -PathType Container) { $pools.Add($pool) }
        }
    }
    return $pools
}

function Get-PoolUnits([string]$Pool) {
    $name = [IO.Path]::GetFileName($Pool)
    $priority = 0
    if ($poolPriority.ContainsKey($name)) { $priority = $poolPriority[$name] }
    $units = [System.Collections.Generic.List[object]]::new()
    foreach ($child in @(Get-ChildItem -LiteralPath $Pool -Force -ErrorAction SilentlyContinue)) {
        if (($child.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq [IO.FileAttributes]::ReparsePoint) { continue }
        $candidates = @($child)
        # Newer layouts group one directory per compilation unit under the
        # package name, so trim those units instead of the whole package.
        if ($name -eq 'build' -and $child.PSIsContainer) {
            $hashed = @(Get-ChildItem -LiteralPath $child.FullName -Directory -Force -ErrorAction SilentlyContinue |
                Where-Object { $_.Name -match '^[0-9a-f]{16}$' })
            if ($hashed.Count -gt 0) { $candidates = $hashed }
        }
        foreach ($candidate in $candidates) {
            if ($candidate.PSIsContainer) {
                $size = Measure-CachedBytes -Path $candidate.FullName
            } else {
                $size = $candidate.Length
            }
            $units.Add([pscustomobject]@{
                Paths        = [string[]]@($candidate.FullName)
                Size         = [long]$size
                LastWriteUtc = $candidate.LastWriteTimeUtc
                Priority     = $priority
                Pool         = $name
            })
        }
    }
    return $units
}

# One entry per crate for the registry: the downloaded .crate archive and its
# extracted source share a name, so both leave together. registry/index is kept
# so dependency resolution still works offline.
function Get-RegistryUnits([string]$CargoHomePath) {
    $entries = @{}
    $units = [System.Collections.Generic.List[object]]::new()
    $addEntry = {
        param([string]$Key, [string]$Path, [long]$Size, [datetime]$LastWriteUtc)
        if (-not $entries.ContainsKey($Key)) {
            $entries[$Key] = [pscustomobject]@{
                Paths        = [System.Collections.Generic.List[string]]::new()
                Size         = [long]0
                LastWriteUtc = [datetime]::MinValue
            }
        }
        $entry = $entries[$Key]
        $entry.Paths.Add($Path)
        $entry.Size += $Size
        if ($LastWriteUtc -gt $entry.LastWriteUtc) { $entry.LastWriteUtc = $LastWriteUtc }
    }

    $cacheRoot = Join-Path $CargoHomePath 'registry\cache'
    foreach ($registry in @(Get-ChildItem -LiteralPath $cacheRoot -Directory -Force -ErrorAction SilentlyContinue)) {
        foreach ($file in @(Get-ChildItem -LiteralPath $registry.FullName -File -Force -ErrorAction SilentlyContinue)) {
            if ([IO.Path]::GetExtension($file.Name) -ne '.crate') { continue }
            & $addEntry ([IO.Path]::GetFileNameWithoutExtension($file.Name)) $file.FullName $file.Length $file.LastWriteTimeUtc
        }
    }
    $sourceRoot = Join-Path $CargoHomePath 'registry\src'
    foreach ($registry in @(Get-ChildItem -LiteralPath $sourceRoot -Directory -Force -ErrorAction SilentlyContinue)) {
        foreach ($crate in @(Get-ChildItem -LiteralPath $registry.FullName -Directory -Force -ErrorAction SilentlyContinue)) {
            & $addEntry $crate.Name $crate.FullName (Measure-CachedBytes -Path $crate.FullName) $crate.LastWriteTimeUtc
        }
    }
    $checkoutRoot = Join-Path $CargoHomePath 'git\checkouts'
    foreach ($repository in @(Get-ChildItem -LiteralPath $checkoutRoot -Directory -Force -ErrorAction SilentlyContinue)) {
        foreach ($revision in @(Get-ChildItem -LiteralPath $repository.FullName -Directory -Force -ErrorAction SilentlyContinue)) {
            & $addEntry ('git-checkout:' + $repository.Name + ':' + $revision.Name) $revision.FullName (Measure-CachedBytes -Path $revision.FullName) $revision.LastWriteTimeUtc
        }
    }
    $databaseRoot = Join-Path $CargoHomePath 'git\db'
    foreach ($repository in @(Get-ChildItem -LiteralPath $databaseRoot -Directory -Force -ErrorAction SilentlyContinue)) {
        & $addEntry ('git-db:' + $repository.Name) $repository.FullName (Measure-CachedBytes -Path $repository.FullName) $repository.LastWriteTimeUtc
    }

    foreach ($key in @($entries.Keys)) {
        $entry = $entries[$key]
        $units.Add([pscustomobject]@{
            Paths        = [string[]]$entry.Paths.ToArray()
            Size         = [long]$entry.Size
            LastWriteUtc = $entry.LastWriteUtc
            Priority     = 0
            Pool         = 'registry'
        })
    }
    return $units
}

# Age trimming first (only with a positive age limit), then least recently used
# entries until the size estimate reaches the limit. The estimate starts from the
# measured location size and is corrected by a real measurement after trimming.
function Select-TrimUnits {
    param(
        [object[]]$Units,
        [long]$CurrentBytes,
        [double]$LimitBytes,
        [int]$MaxAgeDays
    )
    $selected = [System.Collections.Generic.List[object]]::new()
    $remaining = $CurrentBytes
    if ($MaxAgeDays -gt 0) {
        $cutoff = (Get-Date).ToUniversalTime().AddDays(-$MaxAgeDays)
        foreach ($unit in @($Units | Where-Object { $_.LastWriteUtc -lt $cutoff } | Sort-Object Priority, LastWriteUtc)) {
            $selected.Add($unit)
            $remaining -= $unit.Size
        }
    }
    if ($LimitBytes -gt 0 -and $remaining -gt $LimitBytes) {
        $planned = @{}
        foreach ($unit in $selected) { $planned[$unit.Paths[0]] = $true }
        foreach ($unit in @($Units | Sort-Object Priority, LastWriteUtc)) {
            if ($remaining -le $LimitBytes) { break }
            if ($planned.ContainsKey($unit.Paths[0])) { continue }
            $selected.Add($unit)
            $remaining -= $unit.Size
        }
    }
    return $selected
}

function Get-LimitText([double]$LimitGB, [int]$MaxAgeDays) {
    if ($LimitGB -le 0) {
        if ($MaxAgeDays -gt 0) { return ('unlimited size, older than {0} days' -f $MaxAgeDays) }
        return 'unlimited'
    }
    $text = '{0:N2} GB' -f $LimitGB
    if ($MaxAgeDays -gt 0) { $text += (' or older than {0} days' -f $MaxAgeDays) }
    return $text
}

function Update-CacheLocation {
    param(
        [string]$Label,
        [string]$Root,
        [double]$LimitGB,
        [int]$MaxAgeDays,
        [object[]]$Units
    )
    Write-Output ('{0}: {1}' -f $Label, $Root)
    if (-not (Test-Path -LiteralPath $Root -PathType Container)) {
        Write-Output '  not present; nothing to do'
        return
    }
    $before = Measure-CachedBytes -Path $Root
    Write-Output ('  current {0}; limit {1}' -f (Format-Bytes $before), (Get-LimitText -LimitGB $LimitGB -MaxAgeDays $MaxAgeDays))
    if ($LimitGB -le 0 -and $MaxAgeDays -le 0) {
        Write-Output '  no limit configured; nothing to do'
        return
    }
    $planned = @(Select-TrimUnits -Units $Units -CurrentBytes $before -LimitBytes ($LimitGB * $gigabyte) -MaxAgeDays $MaxAgeDays)
    if ($planned.Count -eq 0) {
        Write-Output '  within limits; nothing to do'
        return
    }
    $plannedBytes = 0L
    foreach ($unit in $planned) { $plannedBytes += $unit.Size }
    if ($DryRun) {
        Write-Output ('  dry run: would remove {0} entries, {1}' -f $planned.Count, (Format-Bytes $plannedBytes))
        return
    }
    $removed = 0
    $freed = 0L
    foreach ($unit in $planned) {
        $failed = $false
        foreach ($path in $unit.Paths) {
            try { Remove-CachedPath -Path $path }
            catch {
                $failed = $true
                Write-Warning ('keep {0}: {1}' -f $path, $_.Exception.Message)
            }
        }
        if (-not $failed) {
            $removed++
            $freed += $unit.Size
        }
    }
    $after = Measure-CachedBytes -Path $Root
    Write-Output ('  removed {0} entries, {1}; now {2}' -f $removed, (Format-Bytes $freed), (Format-Bytes $after))
    $script:trimmedEntries += $removed
    if ($LimitGB -gt 0 -and $after -gt ($LimitGB * $gigabyte)) {
        Write-Warning ('{0} is still above its limit; clean it manually with "cargo clean".' -f $Label)
    }
}

$script:trimmedEntries = 0

$targetRoot = $null
if ($Scope -ne 'registry') {
    if ($TargetDir) {
        $targetRoot = [IO.Path]::GetFullPath($TargetDir)
    } elseif ($env:CARGO_TARGET_DIR) {
        $targetRoot = [IO.Path]::GetFullPath($env:CARGO_TARGET_DIR)
    } else {
        $targetRoot = [IO.Path]::GetFullPath((Join-Path $repoRoot 'target'))
    }
}

$registryRoot = $null
if ($Scope -ne 'target') {
    if ($CargoHome) {
        $registryRoot = [IO.Path]::GetFullPath($CargoHome)
    } elseif ($env:CARGO_HOME) {
        $registryRoot = [IO.Path]::GetFullPath($env:CARGO_HOME)
    } else {
        $registryRoot = [IO.Path]::GetFullPath((Join-Path $env:USERPROFILE '.cargo'))
    }
}

foreach ($candidate in @($targetRoot, $registryRoot)) {
    if (-not $candidate) { continue }
    if ([string]::Equals($candidate, [IO.Path]::GetPathRoot($candidate), [StringComparison]::OrdinalIgnoreCase)) {
        Stop-Trim ('Refusing to trim a drive root: {0}' -f $candidate) 3
    }
    if (Test-PathUnder -Path $repoRoot -Parent $candidate) {
        Stop-Trim ('Refusing to trim {0} because it contains this repository.' -f $candidate) 3
    }
    if ($env:USERPROFILE -and [string]::Equals($candidate, [IO.Path]::GetFullPath($env:USERPROFILE).TrimEnd($separator), [StringComparison]::OrdinalIgnoreCase)) {
        Stop-Trim ('Refusing to trim the user profile directory: {0}' -f $candidate) 3
    }
}

if ($targetRoot -and (Test-Path -LiteralPath $targetRoot -PathType Container) -and -not (Test-TargetLayout -Root $targetRoot)) {
    Stop-Trim ('Refusing to trim {0}: it does not look like a Cargo target directory. Pass -TargetDir with the directory Cargo builds into.' -f $targetRoot) 3
}

if ($targetRoot -and (Test-Path -LiteralPath $targetRoot -PathType Container)) {
    $busyLock = $null
    foreach ($profile in @(Get-ProfileDirectories -Root $targetRoot)) {
        foreach ($lockName in $lockNames) {
            $lock = Join-Path $profile $lockName
            if (Test-FileLocked -Path $lock) {
                $busyLock = $lock
                break
            }
        }
        if ($busyLock) { break }
    }
    # A dry run only reads, so it can still report a plan while Cargo builds.
    if ($busyLock -and -not $Force -and -not $DryRun -and ($MaxTargetGB -gt 0 -or $TargetMaxAgeDays -gt 0)) {
        Stop-Trim ('Cargo is building in {0} ({1} is locked). Stop the build or pass -Force.' -f $targetRoot, $busyLock)
    }
}

if ($registryRoot -and (Test-Path -LiteralPath $registryRoot -PathType Container)) {
    $packageCache = Join-Path $registryRoot '.package-cache'
    $registryLimited = $MaxRegistryGB -gt 0 -or $RegistryMaxAgeDays -gt 0
    if ((Test-FileLocked -Path $packageCache) -and -not $Force -and -not $DryRun -and $registryLimited) {
        Stop-Trim ('Cargo is updating {0} ({1} is locked). Wait for the download or pass -Force.' -f $registryRoot, $packageCache)
    }
}

if ($targetRoot) {
    $units = [System.Collections.Generic.List[object]]::new()
    foreach ($pool in @(Get-PoolDirectories -Root $targetRoot)) {
        foreach ($unit in @(Get-PoolUnits -Pool $pool)) { $units.Add($unit) }
    }
    Update-CacheLocation -Label 'Target cache' -Root $targetRoot -LimitGB $MaxTargetGB -MaxAgeDays $TargetMaxAgeDays -Units $units.ToArray()
}

if ($registryRoot) {
    $units = @(Get-RegistryUnits -CargoHomePath $registryRoot)
    Update-CacheLocation -Label 'Cargo Home' -Root $registryRoot -LimitGB $MaxRegistryGB -MaxAgeDays $RegistryMaxAgeDays -Units $units
    if (-not $DryRun -and $script:trimmedEntries -gt 0) {
        Write-Output 'Registry entries also need the index; after trimming run ./dev online (or "cargo fetch") before the next offline build.'
    }
}
