# Run a Windows host integration test without changing the workspace's security labels.
# Build with Cargo first, then pass the exact resulting executable and libtest arguments.
param(
    [Parameter(Mandatory = $true)][string]$Executable,
    [string[]]$TestArguments = @('--test-threads=1'),
    [Parameter(Mandatory = $true)][string]$Log,
    [switch]$KeepFailedData,
    [ValidateRange(1, 200)][int]$Tail = 30
)
$ErrorActionPreference = 'Stop'
if (-not $IsWindows) { throw 'This helper is for Windows host tests.' }
$repoRoot = [IO.Path]::GetFullPath((Split-Path -Parent $PSScriptRoot))
$original = (Resolve-Path -LiteralPath $Executable).Path
if (-not $original.StartsWith($repoRoot.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) {
    throw 'The test executable must be built in this workspace.'
}
if ([IO.Path]::GetExtension($original) -ne '.exe') { throw 'Expected a Cargo test executable.' }
$logPath = [IO.Path]::GetFullPath($Log)
if (-not $logPath.StartsWith($repoRoot.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Keep test evidence inside this workspace.'
}
. (Join-Path $PSScriptRoot 'enter-dev-env.ps1')
$normalTemp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
$hostRoot = Join-Path $normalTemp ('CodeAgent-Host-Test-' + [Guid]::NewGuid().ToString('N'))
$savedTmp, $savedTemp = $env:TMP, $env:TEMP
$savedNativeBin = $env:CODEAGENT_TEST_NATIVE_BIN_DIR
$hostExit = 1
New-Item -ItemType Directory -Path $hostRoot | Out-Null
try {
    $testCopy = Join-Path $hostRoot ([IO.Path]::GetFileName($original))
    Copy-Item -LiteralPath $original -Destination $testCopy
    $originalHash = (Get-FileHash -LiteralPath $original -Algorithm SHA256).Hash
    if ((Get-FileHash -LiteralPath $testCopy -Algorithm SHA256).Hash -ne $originalHash) {
        throw 'Copied test executable does not match the Cargo output.'
    }
    $dataTemp = Join-Path $hostRoot 'data'
    New-Item -ItemType Directory -Path $dataTemp | Out-Null
    $env:TMP = $dataTemp
    $env:TEMP = $dataTemp
    $nativeBin = Join-Path $hostRoot 'native-bin'
    New-Item -ItemType Directory -Path $nativeBin | Out-Null
    $env:CODEAGENT_TEST_NATIVE_BIN_DIR = $nativeBin
    # Record file labels rather than silently changing them. A protected workspace
    # may label newly built binaries Low; AppContainer profile creation requires
    # an ordinary host process. Run this helper through normal host approval.
    $evidence = [ordered]@{
        executable = $original
        sha256 = $originalHash.ToLowerInvariant()
        arguments = $TestArguments
        original_file_security = @(& icacls $original)
        copied_file_security = @(& icacls $testCopy)
        started_utc = [DateTime]::UtcNow.ToString('o')
    }
    & $testCopy @TestArguments > $logPath 2>&1
    $hostExit = $LASTEXITCODE
    $evidence['exit_code'] = $hostExit
    $evidence['finished_utc'] = [DateTime]::UtcNow.ToString('o')
    $nativeEvidence = Join-Path $nativeBin 'native-cli-evidence.json'
    if (Test-Path -LiteralPath $nativeEvidence) {
        $nativeChild = Get-Content -Raw -LiteralPath $nativeEvidence | ConvertFrom-Json
        $evidence['native_cli'] = $nativeChild
        $evidence['native_cli_original_security'] = @(& icacls $nativeChild.original)
        $evidence['native_cli_staged_security'] = @(& icacls $nativeChild.staged)
    }
    if ($hostExit -ne 0 -and $KeepFailedData) { $evidence['retained_directory'] = $hostRoot }
    $evidence | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath ($logPath + '.json') -Encoding utf8
    Get-Content -LiteralPath $logPath -Tail $Tail
} finally {
    $env:TMP, $env:TEMP = $savedTmp, $savedTemp
    $env:CODEAGENT_TEST_NATIVE_BIN_DIR = $savedNativeBin
    $resolvedRoot = [IO.Path]::GetFullPath($hostRoot)
    if ([IO.Path]::GetDirectoryName($resolvedRoot).TrimEnd('\') -ne $normalTemp.TrimEnd('\') -or
        -not [IO.Path]::GetFileName($resolvedRoot).StartsWith('CodeAgent-Host-Test-')) {
        throw 'Unexpected temporary cleanup target.'
    }
    if ($hostExit -ne 0 -and $KeepFailedData) {
        Write-Output "Retained failed fixture data: $resolvedRoot"
    } else {
        Remove-Item -LiteralPath $resolvedRoot -Recurse -Force
    }
}
exit $hostExit
