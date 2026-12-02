param(
    [Parameter(Position = 0)]
    [ValidateSet('run', 'build', 'prepare', 'token', 'online', 'cli')]
    [string]$Mode = 'run',

    [string]$CliArgumentPacket
)

$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
$localDirectory = Join-Path $projectRoot '.vscode/.local'
$environmentFile = Join-Path $localDirectory 'server.env'

function ConvertTo-NativeCliArgument {
    param([AllowEmptyString()][string]$Argument)
    # A quoted Windows argv item doubles backslashes before a quote or the end.
    $escaped = $Argument -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1'
    return '"' + $escaped + '"'
}

function Invoke-CoreCommand {
    if ($CliArgumentPacket -cnotmatch '^(0|[1-9][0-9]*):([0-9a-f,]*)$') {
        throw 'Invalid CLI argument packet.'
    }
    $count = [int]$Matches[1]
    $payload = $Matches[2]
    $encoded = if ($count -eq 0 -and $payload.Length -eq 0) { @() } else { $payload.Split(',') }
    if (@($encoded).Count -ne $count) {
        throw 'CLI argument packet has an incorrect argument count.'
    }
    $arguments = foreach ($item in $encoded) {
        if ($item.Length % 4 -ne 0) {
            throw 'CLI argument packet has an incomplete UTF-16 code unit.'
        }
        $argument = New-Object System.Text.StringBuilder
        for ($offset = 0; $offset -lt $item.Length; $offset += 4) {
            [void]$argument.Append([char][Convert]::ToUInt16($item.Substring($offset, 4), 16))
        }
        ConvertTo-NativeCliArgument $argument.ToString()
    }

    Push-Location $projectRoot
    try {
        $binary = $null
        $cargoArguments = @('build', '--locked', '-p', 'codeagent-core', '--bin', 'codeagent-core', '--message-format=json')
        if (-not $env:CARGO_TARGET_DIR) {
            $cargoArguments += @('--target-dir', (Join-Path $projectRoot 'target/product-cli'))
        }
        & cargo @cargoArguments | ForEach-Object {
            $event = $_ | ConvertFrom-Json
            if ($event.reason -eq 'compiler-artifact' -and $event.target.name -eq 'codeagent-core' -and $event.executable) {
                $binary = $event.executable
            } elseif ($event.reason -eq 'compiler-message' -and $event.message.rendered) {
                [Console]::Error.Write($event.message.rendered)
            }
        }
        $buildExit = $LASTEXITCODE
        if ($buildExit -ne 0) {
            return $buildExit
        }
        if (-not $binary) {
            throw 'Cargo did not report the codeagent-core executable.'
        }
        $startInfo = New-Object System.Diagnostics.ProcessStartInfo
        $startInfo.FileName = $binary
        $startInfo.Arguments = $arguments -join ' '
        $startInfo.UseShellExecute = $false
        $process = [System.Diagnostics.Process]::Start($startInfo)
        try {
            $process.WaitForExit()
            return $process.ExitCode
        } finally {
            $process.Dispose()
        }
    } finally {
        Pop-Location
    }
}

try {
    if ($Mode -eq 'cli') {
        exit (Invoke-CoreCommand)
    }

    New-Item -ItemType Directory -Path $localDirectory -Force | Out-Null
    if (-not (Test-Path -LiteralPath $environmentFile)) {
        $randomBytes = New-Object byte[] 32
        $generator = [System.Security.Cryptography.RandomNumberGenerator]::Create()
        try {
            $generator.GetBytes($randomBytes)
        } finally {
            $generator.Dispose()
        }
        $generatedToken = [BitConverter]::ToString($randomBytes).Replace('-', '').ToLowerInvariant()
        [System.IO.File]::WriteAllText(
            $environmentFile,
            "CODEAGENT_BEARER_TOKEN=$generatedToken`n",
            (New-Object System.Text.UTF8Encoding($false))
        )
    }

    $savedEnvironment = [System.IO.File]::ReadAllText($environmentFile).Trim()
    if ($savedEnvironment -notmatch '\ACODEAGENT_BEARER_TOKEN=([0-9a-fA-F]{64})\z') {
        throw "Invalid local token file: $environmentFile. Expected CODEAGENT_BEARER_TOKEN followed by 64 hexadecimal characters."
    }
    $env:CODEAGENT_BEARER_TOKEN = $Matches[1]
    $env:RUST_BACKTRACE = '1'

    if ($Mode -eq 'token') {
        Write-Output $env:CODEAGENT_BEARER_TOKEN
        exit 0
    }
    if ($Mode -eq 'prepare') {
        Write-Output "Local debug environment ready: $environmentFile"
        exit 0
    }

    Push-Location $projectRoot
    try {
        $cargoArguments = @(
            '--config', "source.crates-io.replace-with='rsproxy'",
            '--config', "source.rsproxy.registry='sparse+https://rsproxy.cn/index/'",
            'build', '--locked', '-p', 'codeagent-core', '--bin', 'codeagent-core'
        )
        if ($Mode -ne 'online') {
            $cargoArguments += '--offline'
        }
        & cargo @cargoArguments
        if ($LASTEXITCODE -ne 0) {
            if ($Mode -ne 'online') {
                Write-Host 'If Cargo reports a missing cached dependency, use ./dev online to download it.'
            }
            exit $LASTEXITCODE
        }
        if ($Mode -eq 'build') {
            exit 0
        }

        Write-Host 'Starting local server. Stop with Ctrl+C.'
        Write-Host 'Web UI: http://127.0.0.1:8765/ui'
        Write-Host 'Use ./dev token in another terminal to display the saved access token.'
        & (Join-Path $projectRoot 'target/debug/codeagent-core.exe') `
            --data-dir (Join-Path $env:LOCALAPPDATA 'CodeAgentCore') `
            --bind '127.0.0.1:8765'
        exit $LASTEXITCODE
    } finally {
        Pop-Location
    }
} catch {
    Write-Error $_
    exit 1
}
