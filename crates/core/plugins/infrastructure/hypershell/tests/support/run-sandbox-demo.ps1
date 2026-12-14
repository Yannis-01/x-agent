#Requires -Version 5.1
<#
.SYNOPSIS
Runs the native Windows model-to-PowerShell sandbox acceptance demo.
.DESCRIPTION
Prompts for an OpenAI-compatible model endpoint and tests it before starting
CodeAgent. CodeAgent and the Hypershell Windows CLI must already be built.
Each run keeps its own logs and fixtures under tmp/hypershell-demo.
#>
[CmdletBinding()]
param(
    [string]$HypershellBin = $env:HYPERSHELL_BIN,
    [string]$CodeAgentBin,
    [ValidateRange(0, 65535)][int]$Port = 0,
    [ValidateRange(1, 3600)][int]$TimeoutSeconds = 240
)

$ErrorActionPreference = 'Stop'
if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
    throw 'This demo requires native Windows.'
}

$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../../../..')).ProviderPath
if (-not $CodeAgentBin) {
    $CodeAgentBin = Join-Path $repo 'target/debug/codeagent.exe'
}
if (-not $HypershellBin) {
    $HypershellBin = Join-Path (Split-Path -Parent $repo) 'hypershell/crates/hypershell-backend-windows/target/x86_64-pc-windows-msvc/release/hypershell.exe'
}
foreach ($binary in @($CodeAgentBin, $HypershellBin)) {
    if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) {
        throw "Executable not found: $binary. Build it or pass -CodeAgentBin / -HypershellBin."
    }
}
$CodeAgentBin = (Resolve-Path -LiteralPath $CodeAgentBin).ProviderPath
$HypershellBin = (Resolve-Path -LiteralPath $HypershellBin).ProviderPath

$apiBaseUrl = (Read-Host 'apiBaseUrl').Trim().TrimEnd('/')
$apiKey = Read-Host 'apiKey' -AsSecureString
$mainModel = (Read-Host 'mainModel').Trim()
$modelUri = $null
if (-not [Uri]::TryCreate($apiBaseUrl, [UriKind]::Absolute, [ref]$modelUri) -or
    $modelUri.Scheme -ne 'https' -or -not $modelUri.Host -or $modelUri.Port -eq 0 -or
    $modelUri.UserInfo -or $modelUri.Query -or $modelUri.Fragment) {
    throw 'apiBaseUrl must be an absolute HTTPS base URL without credentials, query, or fragment.'
}
if ($apiKey.Length -eq 0 -or -not $mainModel) {
    throw 'apiKey and mainModel are required.'
}

Write-Host "Checking model $mainModel before starting CodeAgent."
$testRequest = @{
    model = $mainModel
    messages = @(@{ role = 'user'; content = 'Reply with OK.' })
    stream = $false
} | ConvertTo-Json -Depth 4 -Compress
try {
    $modelReply = Invoke-RestMethod -Uri "$apiBaseUrl/chat/completions" -Method Post -UseBasicParsing `
        -Headers @{ Authorization = 'Bearer ' + [Net.NetworkCredential]::new('', $apiKey).Password } `
        -ContentType 'application/json; charset=utf-8' -Body ([Text.Encoding]::UTF8.GetBytes($testRequest)) `
        -TimeoutSec 60 -MaximumRedirection 0
} catch {
    $status = $_.Exception.Response.StatusCode
    if ($null -ne $status) {
        throw "Model check failed (HTTP $([int]$status)). Check apiBaseUrl, apiKey, and mainModel. CodeAgent was not started."
    }
    throw 'Model check failed. Check the gateway connection and TLS settings. CodeAgent was not started.'
}
$choice = $modelReply.choices | Select-Object -First 1
if ($modelReply.error -or $choice.message.role -ne 'assistant' -or
    [string]::IsNullOrWhiteSpace([string]$choice.message.content)) {
    throw 'Model check returned no assistant message. Check mainModel and the OpenAI Chat Completions endpoint. CodeAgent was not started.'
}
Write-Host "Model $mainModel responded. Starting CodeAgent."

function Invoke-CoreRequest {
    param([string]$Path, [string]$Method = 'Get', [hashtable]$Body)

    $request = @{
        Uri = $baseUrl + $Path
        Method = $Method
        Headers = $headers
        UseBasicParsing = $true
        TimeoutSec = 10
    }
    if ($PSBoundParameters.ContainsKey('Body')) {
        $request.ContentType = 'application/json; charset=utf-8'
        $request.Body = [Text.Encoding]::UTF8.GetBytes(($Body | ConvertTo-Json -Depth 8 -Compress))
    }
    Invoke-RestMethod @request
}

$runId = [Guid]::NewGuid().ToString('N')
$run = Join-Path $repo "tmp/hypershell-demo/windows-$runId"
$workspace = Join-Path $run 'work'
$dataDir = Join-Path $run 'data'
$configDir = Join-Path $run 'config'
New-Item -ItemType Directory -Path $workspace, $dataDir, $configDir -Force | Out-Null
Write-Host "Run artifacts: $run"

$outsideFile = Join-Path $run 'outside-fixture.txt'
$insideFile = Join-Path $workspace 'sandbox-result.txt'
$fixture = [Guid]::NewGuid().ToString('N')
$writeMarker = "workspace-write-$runId"
$denyMarker = "outside-read-denied-$runId"
[IO.File]::WriteAllText($outsideFile, $fixture)
if ([IO.File]::ReadAllText($outsideFile) -cne $fixture) {
    throw 'The host could not read the outside fixture.'
}

# The native Windows acceptance test expects UnauthorizedAccessException for this fixture.
$command = @(
    '$ErrorActionPreference = ''Stop'';'
    "Set-Content -LiteralPath './sandbox-result.txt' -Value '$writeMarker' -Encoding Ascii;"
    "try { Get-Content -LiteralPath '../outside-fixture.txt' | Out-Null; throw 'Outside fixture was readable' }"
    "catch [System.UnauthorizedAccessException] { Write-Output '$denyMarker' }"
) -join ' '
$prompt = @"
Call the PowerShell tool exactly once. Pass this single line verbatim as the command argument.
Do not add a sandbox override, wrap it in a script, or call any other tool. Report the tool result.

$command
"@

$profile = Join-Path $run 'sandbox-profile.yaml'
$binaryValue = ConvertTo-Json -InputObject ($HypershellBin.Replace('\', '/')) -Compress
[IO.File]::WriteAllText($profile, @"
sandbox:
  tool_isolation: required
  binary: $binaryValue
  policy_profile: windows-tool-execution
"@)

$settings = @{
    enterprise = @{
        providers = @{
            lab = @{
                protocol = 'openai-chat'
                apiBaseUrl = $apiBaseUrl
                apiKeyEnv = 'GLM_API_KEY'
                mainModel = $mainModel
            }
        }
    }
}
[IO.File]::WriteAllText((Join-Path $configDir 'settings.json'), ($settings | ConvertTo-Json -Depth 8))

$server = $null
$baseUrl = $null
$stdout = Join-Path $run 'server.stdout.log'
$stderr = Join-Path $run 'server.stderr.log'
$token = [Guid]::NewGuid().ToString('N')
$headers = @{ Authorization = "Bearer $token" }
try {
    $savedConfigDir = $env:CODEAGENT3_CONFIG_DIR
    $savedApiKey = $env:GLM_API_KEY
    try {
        $env:CODEAGENT3_CONFIG_DIR = $configDir
        $env:GLM_API_KEY = [Net.NetworkCredential]::new('', $apiKey).Password
        $arguments = 'serve --config-dir "{0}" --settings "{1}" --host 127.0.0.1 --port {2} --token {3}' -f $dataDir, $profile, $Port, $token
        $server = Start-Process -FilePath $CodeAgentBin -ArgumentList $arguments -WorkingDirectory $workspace `
            -RedirectStandardOutput $stdout -RedirectStandardError $stderr -WindowStyle Hidden -PassThru
    } finally {
        $env:CODEAGENT3_CONFIG_DIR = $savedConfigDir
        $env:GLM_API_KEY = $savedApiKey
        $apiKey.Dispose()
    }

    $startup = [Diagnostics.Stopwatch]::StartNew()
    while ($startup.Elapsed.TotalSeconds -lt 30 -and -not $server.HasExited) {
        $readyLine = Get-Content -LiteralPath $stdout -Encoding UTF8 |
            Where-Object { $_ -match '"type"\s*:\s*"codeagent\.server\.ready"' } |
            Select-Object -First 1
        if ($readyLine) {
            $ready = $readyLine | ConvertFrom-Json
            $baseUrl = $ready.base_url
            break
        }
        Start-Sleep -Milliseconds 250
    }
    if (-not $baseUrl) {
        throw "CodeAgent did not report readiness. See $stderr"
    }
    Invoke-CoreRequest '/api/v2/global/health' | Out-Null
    Write-Host "CodeAgent is ready at $baseUrl. Sending the probe through $mainModel."

    $directory = [Uri]::EscapeDataString($workspace)
    $session = Invoke-CoreRequest "/api/v2/session?directory=$directory" -Method Post -Body @{ permissionMode = 'default' }
    $sessionId = $session.id
    if (-not $sessionId) { throw 'CodeAgent did not return a session ID.' }
    $sessionPath = "/api/v2/session/$sessionId"
    Invoke-CoreRequest "$sessionPath/prompt_async" -Method Post -Body @{
        parts = @(@{ type = 'text'; text = $prompt })
    } | Out-Null

    $approved = $false
    $completed = $false
    $turn = [Diagnostics.Stopwatch]::StartNew()
    while ($turn.Elapsed.TotalSeconds -lt $TimeoutSeconds) {
        $permissions = Invoke-CoreRequest '/api/v2/permission'
        foreach ($request in $permissions) {
            if ($request.status -ne 'pending' -or $request.sessionID -ne $sessionId) { continue }
            if ($approved -or $request.permission -cne 'PowerShell' -or
                ([string]$request.metadata.command).Trim() -cne $command -or
                $request.metadata.dangerouslyDisableSandbox -eq $true) {
                throw 'The model requested an unexpected tool or command. The request was not approved.'
            }
            Invoke-CoreRequest "/api/v2/permission/$($request.id)/reply" -Method Post -Body @{ reply = 'once' } | Out-Null
            $approved = $true
            Write-Host 'Approved the PowerShell probe once.'
        }

        $statuses = Invoke-CoreRequest '/api/v2/session/status'
        if ($statuses.$sessionId.type -eq 'idle') {
            $messages = Invoke-CoreRequest "$sessionPath/message"
            $assistant = $messages.data | Where-Object { $_.info.role -eq 'assistant' } | Select-Object -Last 1
            # The fresh session is idle after its reply. Streamed message rows can omit finish.
            if ($assistant) {
                $completed = $true
                break
            }
        }
        Start-Sleep -Seconds 1
    }
    if (-not $completed) {
        throw "The model turn did not finish within $TimeoutSeconds seconds."
    }

    $messages | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath (Join-Path $run 'messages.json') -Encoding UTF8
    if ($assistant.info.error) {
        throw 'The model turn returned an error. See messages.json for details.'
    }
    $probe = $messages.data.parts | Where-Object {
        $_.type -eq 'tool' -and $_.tool -ceq 'PowerShell' -and ([string]$_.state.input.command).Trim() -ceq $command
    }
    if (@($probe).Count -ne 1 -or $probe.state.status -ne 'completed' -or
        ([string]$probe.state.output).Trim() -cne $denyMarker) {
        throw 'The PowerShell tool did not confirm access denial for the outside fixture. See messages.json.'
    }
    if (-not (Test-Path -LiteralPath $insideFile -PathType Leaf) -or
        [IO.File]::ReadAllText($insideFile).TrimEnd("`r", "`n") -cne $writeMarker) {
        throw 'The expected workspace file was not written with the correct content.'
    }
    if ([IO.File]::ReadAllText($outsideFile) -cne $fixture) {
        throw 'The outside fixture changed during the demo.'
    }
    Write-Host 'PASS: PowerShell wrote to the workspace and was denied access to the outside fixture.'
} finally {
    if ($server -and -not $server.HasExited) {
        if ($baseUrl) {
            try {
                Invoke-CoreRequest '/api/v1/server/shutdown' -Method Post | Out-Null
                [void]$server.WaitForExit(15000)
            } catch {
                Write-Warning "Graceful CodeAgent shutdown failed. See $stderr"
            }
        }
        if (-not $server.HasExited) {
            Stop-Process -InputObject $server -Force -ErrorAction SilentlyContinue
        }
    }
}
