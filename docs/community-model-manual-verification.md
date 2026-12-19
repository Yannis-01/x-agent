# 社区模型手工验证指南

适用于 Windows 和 PowerShell 7。在仓库根目录运行命令。准备可用的 HTTPS Chat Completions 或 Responses 接入。验证会发送少量推理请求。

## 1. 构建并使用隔离数据目录启动

先运行 `cargo build --locked --config net.git-fetch-with-cli=true -p codeagent-core --bin codeagent`。SSH 凭据须能读取 GitCode 上的契约仓和 Cordis 仓。验证已有 Settings 时沿用原来的配置目录，使用新的 `--data-dir` 隔离会话和实例状态。执行管理写入测试前，将 `CODEAGENT3_CONFIG_DIR` 指到专用配置目录，避免修改日常配置。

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
$env:CODEAGENT3_SETTINGS_DIR = $env:CODEAGENT3_CONFIG_DIR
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
$coreExe = (Resolve-Path 'target/debug/codeagent.exe').Path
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

$created = Invoke-CoreModelTest POST '/api/v2/session' @{}
$session = $created.id
$sessionUrl = "/api/v2/session/$session"
$choice = @{ providerID = $provider; id = $model }
$selected = Invoke-CoreModelTest PATCH $sessionUrl @{ model = $choice }
$detail = Invoke-CoreModelTest GET $sessionUrl
foreach ($view in @($selected, $detail)) {
    if ($view.model.providerID -ne $provider -or $view.model.id -ne $model) {
        throw '会话模型与选择不一致'
    }
}

# 不传本轮模型，验证服务端使用会话选择。通过测试网关请求记录核对实际模型。
$body = @{ parts = @(@{ type = 'text'; text = 'Reply with only the word Hello.' }) }
Invoke-CoreModelTest POST "$sessionUrl/prompt_async" $body | Out-Null
$deadline = [DateTime]::UtcNow.AddSeconds(60)
do {
    Start-Sleep -Milliseconds 250
    $page = Invoke-CoreModelTest GET "$sessionUrl/message"
    $text = $page.data | Where-Object { $_.info.role -eq 'assistant' } |
        ForEach-Object { $_.parts } | Where-Object { $_.type -eq 'text' } |
        ForEach-Object { $_.text }
} until ($text -or [DateTime]::UtcNow -ge $deadline)
if (-not $text) { throw '没有收到持久化的助手正文' }
$text
```

以 Probe 成功、网关收到所选模型的请求、会话消息中有非空正文为通过条件。Probe 失败时记录脱敏的错误码和状态。若需查看实时事件，在提交消息前订阅 `GET /api/v2/event`，按当前会话 ID 核对消息增量。

## 3. 验证选模和接入管理

- 用同一数据目录重启 Core，重新读取 `GET /api/v2/session/{id}`，核对 `model.providerID` 和 `model.id`。单次覆盖用 `prompt_async` 的 `model.providerID` 与 `model.modelID`，执行后会话选择应保持不变。
- 用 `Invoke-CoreModelTest PATCH $sessionUrl @{ model = $null }` 恢复当前默认模型，再用 GET 复核。持久切模只允许启动器或受信任的本机常驻客户端。切模请求单独提交，和标题、标签等字段混传应返回 400，原选择不变。
- 在隔离配置目录中执行 `POST /api/v1/model-providers`，请求体示例为 `{"provider_id":"fixture","apiBaseUrl":"https://gateway.example/v1","protocol":"openai-chat"}`。用 `PUT /api/v1/model-providers/fixture/model` 和 `{"model":"测试模型 ID"}` 设置主模型。用 `PATCH /api/v1/model-providers/fixture` 和 `{"disabled":true}` 停用，用 `DELETE /api/v1/model-providers/fixture` 清理接入。GET 管理列表检查来源和配置状态。若测试换钥，用 `PUT /api/v1/model-providers/fixture/credential`，将凭据值通过变量以 `credential_ref` 字段提交。在 `settings.json` 的 `enterprise.providers.fixture` 下检查明文 `apiKey`，列表只返回配置状态。
- 使用两个**已经登记且有访问权**的工作区，在各自的 `.cac/settings.local.json` 配置同名接入。分别带 `?workspace=<可信工作区 ID>` 请求目录和 Probe。验证各自解析到自己的模型和协议。让其中一个项目条目缺少凭据，确认它不会借用用户级同名凭据。对被项目覆盖的接入发管理请求，确认返回 `provider_project_override` 且文件和生效配置不变。
- 使用能够统计物理请求的模拟网关验证重试。省略 `retry` 时发一次。设 `"retry":{"enabled":true,"maxRetries":2}`，让网关在首个可见增量前返回 429，再返回成功。Probe 仍只发一次。有可见正文或已核验用量后失败时不重放。

## 4. 自动化复测与停止服务

```powershell
# 以下命令在 Core 仓库根目录执行。
cargo test --offline --locked -p codeagent-plugin-session-management --test integration storage_migrations::
cargo test --offline --locked -p codeagent-plugin-model-custom -p codeagent-plugin-model-providers -p codeagent-plugin-cac-llm
cargo test --offline --locked -p core-bootstrap --lib
cargo test --offline --locked -p core-bootstrap --test integration model_catalog::
cargo test --offline --locked -p codeagent-core --test integration model_stream_signals:: -- --include-ignored
cargo test --offline --locked -p codeagent-core --test integration rust_sdk::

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

当前支持两个内置 HTTPS 协议档。适配器测试覆盖 SSE 与上游非流式 JSON，服务端验证以 Settings 流式 Turn 为主。命名协议档可登记独立编解码，已用本地 HTTP 夹具验证注册、撤销、原始 SSE 帧及错误归一。新保存的凭据使用明文 `apiKey`，已有的 `encryptedApiKey` 仍可读取。

当前内置协议和正式 Turn 仍使用文本与固定工具的兼容层。完整 StopReason、富内容、全部控制项、非 Windows AES 凭据兼容以及生成式 Provider 管理 SDK 绑定尚未验收。上下文窗口查询读取注册能力，准备调用时不会按模型名称推断容量。只有宿主掌握投影后请求的精确 token 数时，才用该计数在出站前拒绝超限。

Core 跟随 CodeAgentContracts 的默认分支，`Cargo.lock` 记录解析到的提交。本指南验证的是持久化会话 `/turns`。上游新增的 V2 `/promptAsync` 属于另一模型装配入口。

上游 SSE 迁移保留 `033–035`，选模修订迁移编号为 `036`。已经应用旧开发分支选模迁移 `033` 的测试库存在编号和校验和冲突。按第 1 节使用新的隔离数据目录，避免直接打开该旧测试库。
