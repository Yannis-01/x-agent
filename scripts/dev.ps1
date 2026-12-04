param(
    [Parameter(Position = 0)]
    [ValidateSet('run', 'build', 'prepare', 'token', 'online', 'cli-build')]
    [string]$Mode = 'run'
)

$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
$localDirectory = Join-Path $projectRoot '.vscode/.local'
$environmentFile = Join-Path $localDirectory 'server.env'

function Build-Core {
    param([string[]]$CargoArguments, [string]$BinaryName = 'codeagent-core')

    $binary = $null
    $previousEncoding = [Console]::OutputEncoding
    try {
        [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
        & cargo @CargoArguments | ForEach-Object {
            $event = $_ | ConvertFrom-Json
            if ($event.reason -eq 'compiler-artifact' -and $event.target.name -eq $BinaryName -and $event.executable) {
                $binary = $event.executable
            } elseif ($event.reason -eq 'compiler-message' -and $event.message.rendered) {
                [Console]::Error.Write($event.message.rendered)
            }
        }
        $buildExit = $LASTEXITCODE
    } finally {
        [Console]::OutputEncoding = $previousEncoding
    }
    if ($buildExit -eq 0 -and -not $binary) {
        throw "Cargo did not report the $BinaryName executable."
    }
    return @{ ExitCode = $buildExit; Executable = $binary }
}

try {
    if ($Mode -eq 'cli-build') {
        Push-Location $projectRoot
        try {
            $cargoArguments = @(
                'build', '--locked', '-p', 'codeagent-core', '-p', 'agent-client-tui',
                '--bin', 'codeagent', '--bin', 'codeagent-tui', '--message-format=json'
            )
            if (-not $env:CARGO_TARGET_DIR) {
                $cargoArguments += @('--target-dir', (Join-Path $projectRoot 'target/product-cli'))
            }
            $build = Build-Core -CargoArguments $cargoArguments -BinaryName 'codeagent'
            if ($build.ExitCode -eq 0) {
                $pathBytes = [System.Text.Encoding]::UTF8.GetBytes($build.Executable + "`n")
                $stdout = [Console]::OpenStandardOutput()
                $stdout.Write($pathBytes, 0, $pathBytes.Length)
                $stdout.Flush()
            }
            exit $build.ExitCode
        } finally {
            Pop-Location
        }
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
        # Write a complete candidate before publishing it under the shared name.
        $candidate = Join-Path $localDirectory ("server.env." + [Guid]::NewGuid().ToString('N') + '.tmp')
        try {
            [System.IO.File]::WriteAllText(
                $candidate,
                "CODEAGENT_BEARER_TOKEN=$generatedToken`n",
                (New-Object System.Text.UTF8Encoding($false))
            )
            try {
                [System.IO.File]::Move($candidate, $environmentFile)
            } catch [System.IO.IOException] {
                if (-not [System.IO.File]::Exists($environmentFile)) {
                    throw
                }
            }
        } finally {
            [System.IO.File]::Delete($candidate)
        }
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
            'build', '--locked', '-p', 'codeagent-core', '--bin', 'codeagent-core', '--message-format=json'
        )
        if ($Mode -ne 'online') {
            $cargoArguments += '--offline'
        }
        $build = Build-Core -CargoArguments $cargoArguments
        if ($build.ExitCode -ne 0) {
            if ($Mode -ne 'online') {
                Write-Host 'If Cargo reports a missing cached dependency, use ./dev online to download it.'
            }
            exit $build.ExitCode
        }
        if ($Mode -eq 'build') {
            exit 0
        }

        Write-Host 'Starting local server. Stop with Ctrl+C.'
        Write-Host 'Web UI: http://127.0.0.1:8765/ui'
        Write-Host 'Use ./dev token in another terminal to display the saved access token.'
        & $build.Executable `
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
