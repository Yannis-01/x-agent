<#
.SYNOPSIS
    在本机对指定 MR 跑一遍 BotGate，等价 CI 的 mr-quality（pr profile）。

.DESCRIPTION
    流程：读 MR 的 head/base 提交 -> 建临时 worktree -> 跑 CI prepare 的 OpenAPI/SDK 生成
    -> 用去掉 python 自定义任务的临时配置跑 bot-gate（changed-packages + dependents）
    -> 单独跑自定义 python 检查 -> 打印摘要 -> 清理 worktree。

    需要：git、python、cargo/rustfmt/clippy、bot-gate（以及可选的 bot-metric）、
    gitcode.com 的 git 凭据（脚本用 `git credential fill` 取，不打印）。

.PARAMETER Mr
    合并请求编号，例如 203。

.PARAMETER Base
    对比基线提交；默认用 MR 的 target sha。

.PARAMETER TargetDir
    CARGO_TARGET_DIR；默认 D:\cag-botgate\target，跨次共享，第一次最慢。

.PARAMETER WorkDir
    worktree 目录；默认 D:\cag-botgate\mr<Mr>，必须短路径（cargo 有路径长度限制）。

.PARAMETER DryRun
    只做到准备阶段并打印 bot-gate 命令，不真正执行。

.PARAMETER Keep
    跑完保留 worktree 和 tmp/ci/botgate 产物。

.EXAMPLE
    pwsh -File scripts/run-botgate-local.ps1 203

.EXAMPLE
    pwsh -File scripts/run-botgate-local.ps1 203 -Keep -TargetDir D:\ct
#>
param(
    [Parameter(Mandatory = $true, Position = 0)][int]$Mr,
    [string]$Base,
    [string]$TargetDir = 'D:\cag-botgate\target',
    [string]$WorkDir,
    [string]$Repo = 'rit-cac/CodeAgentCore',
    [string]$LocalRepo,
    [switch]$DryRun,
    [switch]$Keep
)

# 外部命令（git/python/bot-gate）把进度写到 stderr，Stop 会把它变成终止错误；
# 失败一律用显式 $LASTEXITCODE 判断 + throw。
$ErrorActionPreference = 'Continue'
$ProgressPreference = 'SilentlyContinue'

if (-not $LocalRepo) {
    $LocalRepo = if ($PSScriptRoot) { Split-Path -Parent $PSScriptRoot } else { (Get-Location).Path }
}
$LocalRepo = (Resolve-Path $LocalRepo).Path

function Write-Section([string]$Text) {
    Write-Host ''
    Write-Host "=== $Text ===" -ForegroundColor Cyan
}

function Get-GitcodeToken {
    $cred = "protocol=https`nhost=gitcode.com`n`n" | git credential fill 2>$null
    $token = ($cred | Where-Object { $_ -like 'password=*' }) -replace '^password=', ''
    if ([string]::IsNullOrWhiteSpace($token)) {
        throw '没有 gitcode.com 的 git 凭据，无法读取 MR'
    }
    return $token.Trim()
}

function Invoke-Python([string[]]$Arguments) {
    $script:lastOutput = & python @Arguments 2>&1
    return $LASTEXITCODE
}

# ── 1. MR 信息 ────────────────────────────────────────────────────────────────
Write-Section "读取 MR !$Mr"
$token = Get-GitcodeToken
$prUrl = "https://gitcode.com/api/v5/repos/$Repo/pulls/$Mr"
$prJson = & curl.exe -s --fail-with-body "$prUrl`?access_token=$token" 2>$null
if (-not $prJson) { throw "读取 MR !$Mr 失败（检查 gitcode 凭据）" }
$pr = $prJson | ConvertFrom-Json
$headSha = $pr.head.sha
if (-not $headSha) { throw "MR !$Mr 没有 head sha" }

# 基线取 head 与 upstream/master 的 merge-base：直接把 target sha 当基线，会把
# 目标分支上比 head 更新的提交也算成"改动"，影响包选择与新增判定。
git -C $LocalRepo fetch upstream --no-tags 2>$null | Out-Null
$baseSha = if ($Base) {
    $Base
}
else {
    $mergeBase = & git -C $LocalRepo merge-base upstream/master $headSha 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $mergeBase) { throw "无法计算 merge-base: upstream/master..$headSha" }
    $mergeBase.Trim()
}
Write-Host ("title : {0}" -f $pr.title)
Write-Host ("head  : {0}" -f $headSha)
Write-Host ("base  : {0}" -f $baseSha)
Write-Host ("state : {0}, mergeable: {1}" -f $pr.state, $pr.mergeable)

# ── 2. 拉取提交并建 worktree ──────────────────────────────────────────────────
if (-not $WorkDir) { $WorkDir = "D:\cag-botgate\mr$Mr" }
Write-Section "准备 worktree $WorkDir"
git -C $LocalRepo worktree remove $WorkDir --force 2>$null | Out-Null
if (Test-Path $WorkDir) { Remove-Item $WorkDir -Recurse -Force }
git -C $LocalRepo worktree add --detach $WorkDir $headSha 2>$null | Out-Null
if (-not (Test-Path (Join-Path $WorkDir 'Cargo.toml'))) { throw "worktree 创建失败: $WorkDir" }

Push-Location $WorkDir
try {
    # ── 3. CI prepare：OpenAPI 导出与 Rust SDK 生成 ──────────────────────────
    if (Test-Path 'crates/core/contracts/core-openapi/Cargo.toml') {
        Write-Section 'Export OpenAPI contracts'
        $rc = Invoke-Python @('-B', 'scripts/export_openapi.py')
        if ($rc -ne 0) {
            $script:lastOutput | Out-Host
            throw "export_openapi.py 失败 (exit $rc)"
        }

        Write-Section 'Generate Rust SDK'
        $rc = Invoke-Python @('-B', 'scripts/generate_rust_sdk.py', '--from-source')
        if ($rc -ne 0) {
            $script:lastOutput | Out-Host
            throw "generate_rust_sdk.py 失败 (exit $rc)"
        }
    }

    # ── 4. 本地 BotGate 配置：去掉 bot-gate 无法 spawn 的 python 自定义任务 ────
    New-Item -ItemType Directory -Force -Path 'tmp' | Out-Null
    $conf = Get-Content -Raw 'bot-gate.toml'
    $cut = $conf.IndexOf('[custom]')
    if ($cut -ge 0) { $conf = $conf.Substring(0, $cut) }
    $localConfig = 'tmp\bot-gate.local.toml'
    Set-Content -Path $localConfig -Value $conf -Encoding utf8
    & bot-gate config validate $localConfig | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'bot-gate 配置校验失败' }

    # ── 5. BotGate ────────────────────────────────────────────────────────────
    $gateArgs = @(
        'run', 'pr',
        '--config', $localConfig,
        '--out-dir', 'tmp/ci/botgate',
        '--locked', '--strict-artifacts',
        '--changed-since', $baseSha,
        '--changed-with-dependents',
        '--skip', 'metric'
    )
    $gateRc = 0
    if ($DryRun) {
        Write-Section 'DryRun：以下命令未执行'
        Write-Host ("`$env:CARGO_TARGET_DIR='{0}'" -f $TargetDir)
        Write-Host ("bot-gate " + ($gateArgs -join ' '))
    }
    else {
        Write-Section "运行 BotGate (target=$TargetDir)"
        $env:CARGO_TARGET_DIR = $TargetDir
        & bot-gate @gateArgs 2>&1 | Tee-Object -FilePath 'tmp\botgate-local.log' | Out-Null
        $gateRc = $LASTEXITCODE
        if (Test-Path 'tmp\ci\botgate\report.md') {
            Get-Content 'tmp\ci\botgate\report.md' -TotalCount 25 | Out-Host
        }
        Write-Host ''
        Write-Host ("bot-gate 退出码: {0}" -f $gateRc)
    }

    # ── 6. 自定义 python 检查（BotGate 里跑不了，单独跑） ─────────────────────
    Write-Section '自定义检查'
    $checks = @(
        @{ Name = 'ssot-layout'; Args = @('-B', 'scripts/check_ssot_layout.py') },
        @{ Name = 'plugin-catalog'; Args = @('-B', 'scripts/generate_core_plugin_catalog.py', '--check') },
        @{ Name = 'plugin-boundaries'; Args = @('-B', 'scripts/check_plugin_boundaries.py') },
        @{ Name = 'test-layout'; Args = @('-B', 'scripts/check_test_layout.py') },
        @{ Name = 'schema-contracts'; Args = @('-B', '-m', 'unittest', 'discover', '-s', 'contracts/schemas/tests') },
        @{ Name = 'proto-contracts'; Args = @('-B', '-m', 'unittest', 'discover', '-s', 'contracts/proto/tests') }
    )
    $failed = @()
    foreach ($check in $checks) {
        $rc = Invoke-Python $check.Args
        if ($rc -eq 0) {
            Write-Host ("  [ok]   {0}" -f $check.Name) -ForegroundColor Green
        }
        else {
            Write-Host ("  [FAIL] {0} (exit {1})" -f $check.Name, $rc) -ForegroundColor Red
            $script:lastOutput | Out-Host
            $failed += $check.Name
        }
    }

    if ($failed.Count -gt 0) {
        throw ("自定义检查失败: " + ($failed -join ', '))
    }
    Write-Host ''
    if ($gateRc -eq 0) {
        Write-Host ("完成：MR !{0} 全部通过（报告见 tmp/ci/botgate/report.md）" -f $Mr) -ForegroundColor Green
    }
    else {
        Write-Host ("BotGate 失败（退出码 {0}）：MR !{1} 看 tmp/ci/botgate/report.md 与 logs/*.log" -f $gateRc, $Mr) -ForegroundColor Red
        $script:botgateFailed = $true
    }
}
finally {
    Pop-Location
    if (-not $Keep) {
        Write-Section '清理 worktree'
        git -C $LocalRepo worktree remove $WorkDir --force 2>$null | Out-Null
        if (Test-Path $WorkDir) { Remove-Item $WorkDir -Recurse -Force -ErrorAction SilentlyContinue }
    }
    else {
        Write-Host ("保留 worktree: {0}" -f $WorkDir) -ForegroundColor Yellow
    }
}

if ($script:botgateFailed) { exit 1 }
