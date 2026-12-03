# 社区模型手工验证指南

适用于 Windows 和 PowerShell 7。在仓库根目录运行命令。准备可用的 HTTPS Chat Completions 或 Responses 接入。验证会发送少量推理请求。

## 1. 构建并使用隔离数据目录启动

先运行 `cargo build --locked --config net.git-fetch-with-cli=true -p codeagent-core --bin codeagent-core`。SSH 凭据须能读取 AtomGit 契约仓。验证已有 Settings 时沿用原来的配置目录，使用新的 `--data-dir` 隔离会话和实例状态。执行管理写入测试前，将 `CODEAGENT3_CONFIG_DIR` 指到专用配置目录，避免修改日常配置。

```powershell
$testRoot = Join-Path (Resolve-Path target).Path ('manual-model-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $testRoot | Out-Null
$port = 18765
$base = "http://127.0.0.1:$port"
$token = [guid]::NewGuid().ToString('N')
$env:CODEAGENT_BEARER_TOKEN = $token
$headers = @{ Authorization = "Bearer $token" }

function Invoke-CoreModelTest {
    param([string]$Method, [string]$Path, [object]$Body)
    $p = @{ Uri = "$base$Path"; Method = $Method; Headers = $headers; TimeoutSec = 40 }
    if ($null -ne $Body) {
        $p.ContentType = 'application/json'
        $p.Body = ConvertTo-Json -InputObject $Body -Depth 8 -Compress
    }
    Invoke-RestMethod @p
}
```

如果需要隔离配置，在启动前执行下列命令，然后新建 `$env:CODEAGENT3_CONFIG_DIR/settings.json`。

```powershell
$env:CODEAGENT3_CONFIG_DIR = Join-Path $testRoot 'config'
New-Item -ItemType Directory -Path $env:CODEAGENT3_CONFIG_DIR | Out-Null
$env:MODEL_SMOKE_KEY = Read-Host '输入验证网关的 API Key' -MaskInput
```

```json
{
  "enterprise": {
    "providers": {
      "lab": {
        "protocol": "openai-chat",
        "apiBaseUrl": "https://gateway.example/v1",
        "apiKeyEnv": "MODEL_SMOKE_KEY",
        "mainModel": "replace-with-model-id"
      }
    }
  }
}
```

替换示例地址和模型 ID，保留网关要求的 API 路径前缀。Responses 需要上游实现 `/responses`。要同时验证两个协议，用两个接入标识分别配置 `openai-chat` 与 `openai-responses`。项目级文件按可信工作区整条覆盖同名接入。服务进程环境里的凭据引用只支持用户级配置。

```powershell
$coreExe = (Resolve-Path 'target/debug/codeagent-core.exe').Path
$server = Start-Process -FilePath $coreExe -PassThru -WindowStyle Hidden -ArgumentList @(
    '--data-dir', ('"{0}"' -f (Join-Path $testRoot 'data')),
    '--bind', "127.0.0.1:$port", '--disable-update'
)
```

启动命令省略 `--model-config` 和 `--model-address`，以覆盖 Settings 自动装配入口。若端口已占用，更换 `$port` 并重新生成 `$base`。

## 2. 分别验证目录、Probe 和真实 Turn

```powershell
$catalog = Invoke-CoreModelTest GET '/api/v1/models'
$compat = Invoke-CoreModelTest GET '/api/v2/config/providers'
$catalog.default
$catalog.providers | Select-Object id, name
```

确认两套接口提供一致的可用模型和默认值。分别把 `$provider` 设置为要测试的接入，重复以下步骤。

```powershell
$provider = 'lab'
$model = $catalog.default.PSObject.Properties[$provider].Value
if (-not $model) { throw '目录中没有接入默认模型' }
$route = [uri]::EscapeDataString($provider)
$probe = Invoke-CoreModelTest POST "/api/v1/model-providers/$route/test" @{ model = $model }
$probe | Select-Object ok, text, elapsed_ms, reason, error
if (-not $probe.ok) { throw 'Probe 未收到可见回复' }

$session = 'model-' + [guid]::NewGuid().ToString('N')
$sessionUrl = "/api/v1/sessions/$session"
Invoke-CoreModelTest POST '/api/v1/sessions' @{ session_id = $session } | Out-Null
$requestId = [guid]::NewGuid().ToString('N')
$body = @{
    request_id = $requestId
    idempotency_key = $requestId
    input = 'Reply with only the word Hello.'
    model = @{ provider_id = $provider; model_id = $model }
}
$receipt = Invoke-CoreModelTest POST "$sessionUrl/turns" $body
$deadline = [DateTime]::UtcNow.AddSeconds(60)
$terminal = $null
while ([DateTime]::UtcNow -lt $deadline -and -not $terminal) {
    $page = Invoke-CoreModelTest GET "$sessionUrl/events"
    $terminal = $page.events | Where-Object {
        $_.turn_id -eq $receipt.turn_id -and
        $_.event_type -in 'TurnCompleted', 'TurnFailed', 'TurnSuspended'
    } | Select-Object -First 1
    if (-not $terminal) { Start-Sleep -Milliseconds 250 }
}
if ($terminal.event_type -ne 'TurnCompleted') { throw "Turn 未完成：$($terminal.event_type)" }
$messageId = ($terminal.payload_json | ConvertFrom-Json).output_message_id
$message = Invoke-CoreModelTest GET "$sessionUrl/messages/$([uri]::EscapeDataString($messageId))"
if ([string]::IsNullOrWhiteSpace($message.text)) { throw '没有持久化的模型正文' }
$message.text
```

通过标准为 Probe `ok: true`、Turn 到达 `TurnCompleted`、消息 API 返回非空正文。Probe 失败时记录 `reason`，收到上游错误时再记录脱敏的 `error.code` 和 `error.status`。连接故障可以没有上游状态。停止和失败依同一个会话检查，避免误把别的 Turn 结果当成当前回复。

要验证实时推送，在创建会话后、提交 Turn 前启动下列读取任务。看到 `server.connected` 后继续提交 Turn。完成后再次读取任务输出，按 `properties.sessionID` 匹配当前会话，检查 `message.part.delta` 拼接后的正文与持久化消息一致，并收到带持久游标的 `task.completed`。

```powershell
$stream = Start-Job -ArgumentList "$base/api/v1/event?session_id=$session", $token -ScriptBlock {
    param($url, $testToken)
    curl.exe --silent --no-buffer --max-time 90 -H "Authorization: Bearer $testToken" $url
}
Receive-Job $stream -Keep
# 完成 Turn 后，再次执行 Receive-Job $stream -Keep。
# 验证结束后，停止读取并移除临时任务。
# Stop-Job $stream; Remove-Job $stream
```

要验收失败投影，用测试网关在已建立的 HTTP 200 流中发送限流错误。确认终态是 `TurnFailed`，并从其 `payload_json` 读取 `model_error`。预期 `code` 为 `rate_limited`、`status` 为实际收到的 200、`message` 为脱敏提示。事件只结束该 Turn，同一事件可经 SSE 重放。

## 3. 验证选模和接入管理

- 将上一步完全相同的 `$body` 再次提交。比较两次 `turn_id`。用原幂等键改 `model` 后应返回 409。
- 使用 `PUT /api/v1/sessions/{id}/model` 发送 `{"selection":{"kind":"fixed","model":{"provider_id":"lab","model_id":"你的模型 ID"}}}`。再发送 `{"selection":{"kind":"default"}}` 恢复当前默认。单次覆盖和同值重复选择不得产生额外的 `ModelSwitched`。
- 在隔离配置目录中执行 `POST /api/v1/model-providers`，请求体示例为 `{"provider_id":"fixture","apiBaseUrl":"https://gateway.example/v1","protocol":"openai-chat"}`。用 `PUT /api/v1/model-providers/fixture/model` 和 `{"model":"测试模型 ID"}` 设置主模型。用 `PATCH /api/v1/model-providers/fixture` 和 `{"disabled":true}` 停用，用 `DELETE /api/v1/model-providers/fixture` 清理接入。GET 管理列表检查来源和配置状态。若测试换钥，在 Windows 上用 `PUT /api/v1/model-providers/fixture/credential`，将凭据值通过变量以 `credential_ref` 字段提交。磁盘应出现 DPAPI 密文，列表只返回配置状态。
- 使用两个**已经登记且有访问权**的工作区，在各自的 `.cac/settings.local.json` 配置同名接入。分别带 `?workspace=<可信工作区 ID>` 请求目录和 Probe。验证各自解析到自己的模型和协议。让其中一个项目条目缺少凭据，确认它不会借用用户级同名凭据。对被项目覆盖的接入发管理请求，确认返回 `provider_project_override` 且文件和生效配置不变。
- 使用能够统计物理请求的模拟网关验证重试。省略 `retry` 时发一次。设 `"retry":{"enabled":true,"maxRetries":2}`，让网关在首个可见增量前返回 429，再返回成功。Probe 仍只发一次。有可见正文或已核验用量后失败时不重放。

## 4. 自动化复测与停止服务

```powershell
# 在 CodeAgentContracts 的 v0.1.6-community-model-unified.2 检出中运行。
# cargo test --offline --locked -p model-access-contracts --test model_runtime

# 以下命令在 Core 仓库根目录执行。
cargo test --offline --locked -p codeagent-plugin-session-management --test storage_migrations
cargo test --offline --locked -p codeagent-plugin-model-custom -p codeagent-plugin-model-providers -p codeagent-plugin-cac-llm
cargo test --offline --locked -p core-bootstrap --lib --test model_catalog
cargo test --offline --locked -p codeagent-core --test model_stream_signals -- --include-ignored
cargo test --offline --locked -p core-sdk --test transport_contract --test loopback

# 可选真实 Rust 流测试。文件须含可直读的 fixture 凭据。
$env:CODEAGENT_TEST_MODEL_SETTINGS = "$env:USERPROFILE/.cac/settings.json"
cargo test --offline --locked -p codeagent-plugin-model-custom --test live_settings_stream -- --ignored
```

运行真实 Rust 测试前可设置 `CODEAGENT_TEST_MODEL_PROVIDER` 指定接入。它通过已绑定路由的分块分发验证正文、终态和用量。服务端 HTTP 测试仍需执行第 2 节，以验收自动装配与会话持久化。若 Windows 的 TEMP 指向 8.3 短路径，先在该测试终端把 TEMP 和 TMP 设为已解析的仓库 `target` 绝对路径。附件安全测试会比较经过验证的文件路径身份。

```powershell
Invoke-WebRequest -Uri "$base/api/v1/status/stop" -Method POST -Headers $headers -ContentType 'application/json' -Body '{"confirm":true}' | Out-Null
$server.WaitForExit(15000)
```

确认测试进程退出后，保留必要的脱敏验收记录，清理专用的 `$testRoot`。退出验证终端以释放临时环境凭据。

## 5. 本次验收边界

显式运行的 Rust 真网关流测试通过。实际服务端分别使用 Chat 和 Responses 接入完成 Probe、会话 Turn 与消息回读，两种协议均收到 `task.completed`，SSE 增量拼接正文与持久化消息一致。两套候选 API 返回一致的结果。

当前支持两个内置 HTTPS 协议档。适配器测试覆盖 SSE 与上游非流式 JSON，服务端验证以 Settings 流式 Turn 为主。命名协议档可登记独立编解码，已用本地 HTTP 夹具验证注册、撤销、原始 SSE 帧及错误归一。Windows 管理写钥使用 DPAPI。

当前内置协议和正式 Turn 仍使用文本与固定工具的兼容层。完整 StopReason、富内容、全部控制项、非 Windows AES 凭据兼容以及生成式 Provider 管理 SDK 绑定尚未验收。上下文窗口查询读取注册能力，准备调用时不会按模型名称推断容量。只有宿主掌握投影后请求的精确 token 数时，才用该计数在出站前拒绝超限。

Core 固定依赖 CodeAgentContracts 的社区预发布标签 `v0.1.6-community-model-unified.2`。本指南验证的是持久化会话 `/turns`。上游新增的 V2 `/promptAsync` 属于另一模型装配入口。

上游 SSE 迁移保留 `033–035`，选模修订迁移编号为 `036`。已经应用旧开发分支选模迁移 `033` 的测试库存在编号和校验和冲突。按第 1 节使用新的隔离数据目录，避免直接打开该旧测试库。
