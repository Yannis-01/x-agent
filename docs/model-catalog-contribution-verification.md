# 模型目录贡献手工验证

本指南覆盖 V2 模型目录刷新、宿主贡献字段和现有模型推理回归。以下命令适用于 PowerShell 7，从 Core 仓根目录运行。

## 构建并启动隔离实例

先按[本地开发说明](local-development.md)准备 SDK 生成文件，并确保 Core 的锁文件包含目录贡献契约。使用同一份二进制验证 HTTP 和 AgentLoop。

```powershell
cargo build --locked -p codeagent-core --bin codeagent
$testRoot = Join-Path (Resolve-Path target).Path ('catalog-manual-' + [guid]::NewGuid().ToString('N'))
$binary = (Resolve-Path target/debug/codeagent.exe).Path
New-Item -ItemType Directory "$testRoot/state", "$testRoot/files" | Out-Null
$work = Join-Path $testRoot files
$base = 'http://127.0.0.1:18765'
$token = [guid]::NewGuid().ToString('N')
$headers = @{ Authorization = "Bearer $token" }
$server = Start-Process -FilePath $binary -WorkingDirectory $testRoot -WindowStyle Hidden -PassThru -ArgumentList @(
    'serve', '--config-dir', ('"' + (Join-Path $testRoot state) + '"'),
    '--port', '18765', '--token', $token
)
$query = 'directory=' + [uri]::EscapeDataString($work)
```

服务沿用当前用户配置目录中的 `settings.json`。在目录中选择一个已配置、支持原生工具调用的 Chat 模型。测试文件只写随机标记；本次推理会把这些标记返回给网关。

## 验证目录与强刷通知

先订阅全局事件，再发强刷请求。下面的订阅只打印刷新事件计数。

```powershell
$observe = Start-Job -ArgumentList $base,$token -ScriptBlock {
    param($base,$token)
    curl.exe -sN --max-time 15 -H "Authorization: Bearer $token" "$base/api/v2/global/event" |
        Where-Object { $_ -match '"type":"providers.refreshed"' } |
        Measure-Object | Select-Object -ExpandProperty Count
}
Start-Sleep -Seconds 2
$before = Invoke-RestMethod "$base/api/v2/config/providers?$query" -Headers $headers
$after = Invoke-RestMethod "$base/api/v2/config/providers?${query}&refresh=true" -Headers $headers
Receive-Job $observe -Wait
Remove-Job $observe
$after.providers | ForEach-Object { [pscustomobject]@{ Provider = $_.id; Models = $_.models.PSObject.Properties.Name -join ', ' } }
```

刷新通知计数应为 1，目录包含真实模型及原有默认项。若宿主已发布 `CatalogContributorService`，在 JSON 根层检查 `catalog_status` 之类的贡献键，在已有模型条目内检查 `load` 和窗口字段。没有贡献者时保持原响应形状。只在隔离工作区验证贡献者设置，不在日常配置里加测试字段。

如需可重复的假贡献者验收，运行 `cargo test --locked -p core-bootstrap --test integration model_catalog::v2_catalog_merges_visible_contributions_after_refresh`。它通过真正的 HTTP 路由检查强刷、字段过滤、窗口字段和事件日志。未出现在当前目录中的 provider 和模型不会被贡献数据创建。

## 验证 AgentLoop 流式调用

把下面两个值填成目录显示的 provider ID 和模型 ID。另开一个终端订阅 `/api/v2/event?directory=<编码后的目录>`，用同一 Bearer token。也可以查看本次实例的会话转录。

```powershell
$provider = '<provider ID>'
$model = '<model ID>'
$files = 1..5 | ForEach-Object {
    $path = Join-Path $work "read-$_.txt"
    Set-Content -LiteralPath $path -Value ([guid]::NewGuid().ToString('N'))
    $path
}
$session = Invoke-RestMethod "$base/api/v2/session?$query" -Method Post -Headers $headers -ContentType 'application/json' -Body (
    @{ title = 'Catalog manual verification'; model = @{ providerID = $provider; id = $model } } | ConvertTo-Json -Depth 6
)
$prompt = "在同一个助手回复中发出五个并行 Read 调用。读取以下文件，只返回五个标记：`n" + ($files -join "`n")
Invoke-RestMethod "$base/api/v2/session/$($session.id)/prompt_async?$query" -Method Post -Headers $headers -ContentType 'application/json' -Body (
    @{ parts = @(@{ type = 'text'; text = $prompt }); model = @{ providerID = $provider; modelID = $model } } | ConvertTo-Json -Depth 6
)
```

检查同一助手消息发出五个 `Read`，工具均完成，最终回复里的标记与五个文件逐一一致。SSE 应出现 `message.part.delta` 和成功终态。记录 provider、模型、调用数和终态。测试结束后停止本次实例并按需保留隔离目录作为证据。

```powershell
Stop-Process -Id $server.Id
```
