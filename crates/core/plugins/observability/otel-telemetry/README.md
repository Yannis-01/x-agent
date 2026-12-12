# Agent OTel 遥测

`otel_telemetry` 默认关闭。开启后，Core 通过 OTLP/HTTP 将 Agent 执行链路以 Protobuf 格式发送到指定接收端。插件的端点和请求头独立于宿主日志、指标及其他 OTLP 配置。

## 连接接收端

在启动 Core 的环境中配置以下变量。PowerShell 示例使用受限文件提供请求头。接收端不需要认证或其他自定义请求头时，省略最后一行。

```powershell
$env:CODEAGENT_OTEL_ENABLED = 'true'
$env:CODEAGENT_OTEL_TRACES_ENDPOINT = 'https://collector.example.org/v1/traces'
$env:CODEAGENT_OTEL_HEADERS_FILE = 'D:\secrets\otel-headers.json'
```

- `CODEAGENT_OTEL_TRACES_ENDPOINT` 必须是接收 Trace 的完整 URL，包含反向代理前缀和目标路径。插件直接向该地址发送 POST 请求，不追加路径。URL 中不得含用户信息、查询参数或片段。请求不走系统代理，不跟随重定向。
- 使用私有 CA 时，将 `CODEAGENT_OTEL_CA_FILE` 设为本机 PEM 文件的绝对路径，最大 1 MiB，仅用于 HTTPS。
- 默认仅允许回环地址使用明文 HTTP，例如 `http://127.0.0.1:4318/v1/traces`。远程 HTTP 会暴露凭据和遥测数据，仅在受控环境中显式设置 `CODEAGENT_OTEL_ALLOW_INSECURE_HTTP=true` 才可使用。
- 更改配置后重启实际运行 Agent 的 Core 进程。配置无效时，Core 保持可用并记录本地诊断。将 `CODEAGENT_OTEL_ENABLED` 设为 `false` 可关闭插件。

### 认证和自定义请求头

`CODEAGENT_OTEL_HEADERS_FILE` 指向本机文件的绝对路径，也可用 `CODEAGENT_OTEL_HEADERS` 直接提供 JSON。两项可同时省略，不能同时设置。内容须为 UTF-8 JSON 对象，最大 16 KiB，最多 32 个请求头。键和值均须为字符串。插件拒绝重复的头名（忽略大小写）、无效字段和传输控制头。插件负责设置 `Content-Type: application/x-protobuf`。

请让密钥管理服务生成并挂载仅运行账户可读的文件，限制其他账户对文件及其目录的写入权限。下列模板二选一，尖括号中的占位符由部署流程替换。插件直接使用完整头值。不要将真实凭据写入仓库、终端历史或日志。使用环境变量时要考虑 Core 的子进程可能继承它们。

Basic 认证使用接收端规定的用户名和密码，将 `用户名:密码` 编码为单行 Base64 后填入。Base64 无法保护传输中的凭据，应配合 HTTPS 使用。

```json
{"Authorization":"Basic <base64-credentials>"}
```

Bearer 认证可与接收端要求的租户头一起使用。无需指定租户时，删除 `x-tenant-id`。

```json
{"Authorization":"Bearer <access-token>","x-tenant-id":"<tenant-id>"}
```

## 验证

在 Core 仓库根目录运行 `cargo test --locked -p codeagent-plugin-otel-telemetry`。常规测试使用本机回环接收器，验证协议、请求头、并发父子关系、丢弃和重试行为。

以下命令会**向配置的接收端发送一条合成 Trace**，仅在联调时运行。探针不读取实际会话。收到成功回执后，按打印的 `session.id` 在接收端查询，确认数据已入库。

```powershell
$env:CODEAGENT_OTEL_PROBE = 'send'
try {
    cargo test --locked -p codeagent-plugin-otel-telemetry --lib export::tests::otlp_probe -- --exact --ignored --nocapture
} finally {
    Remove-Item Env:CODEAGENT_OTEL_PROBE
}
```

启动 Core 后，在同一会话连续发起两次独立输入。两个顶层 Run 应产生两条 Trace，共用 `session.id`。触发工具审批时，检查 `agent.run → tool.call → permission.request` 的父子关系。可用以下属性核对操作类型。

| Span 名 | `gen_ai.operation.name` |
|---|---|
| `agent.run` | `invoke_agent` |
| `model.reply` | `chat` |
| `tool.call` | `execute_tool` |

若未收到数据，先查本机 `codeagent_otel_telemetry` 诊断，再核对完整端点、反向代理路径、请求头和证书。接收端可返回 OTLP Protobuf 回执，也支持 JSON 批次结果和队列回执。入队不保证最终入库。HTTP 401、403 和部分拒收不会触发整批重传。

## 采集边界

- 插件只订阅运行时和权限的通知契约，自行决定 Trace 边界、标识和层次。每次运行可有多轮上下文组装、模型回复、工具调用。模型回复从回复开始通知计时，不包含首包前的完整网络耗时。缺少开始通知的操作不生成 Span。
- 上报会话、运行及轮次标识、模型和工具名、结果类别及 Run 级用量合计。不发送提示词、模型回复内容、工具入参和结果正文、审批规则、错误详情或整条业务事件。发布方应保证标识和名称不含敏感内容。
- 当前运行时未在 `LoopStart` 提供父子代理身份，子代理独立建链。跨代理关联目前仅用模拟通知验证。运行时、模型、工具和权限维护方可查阅[事件适配指南](ADAPTATION.md)，了解可选标签、已有事件及验证方法。
- 事件入队不等待网络。插件每分钟扫描一次，普通 Run 闲置 30 分钟、含待决审批的 Run 闲置 25 小时后回收。回收或卸载时尽力将未结束的 Run 和操作标为 `unknown`，时长截至回收时刻，不补造用量。队列满、接收端持续不可用、退出排空超过 3 秒或进程崩溃都可能丢失数据。没有磁盘补发，不应用于审计或计费。
- 可重试故障最多额外尝试两次。若接收端的 `Retry-After` 超过 3 秒，或最后一次尝试仍收到等待指示，插件放弃当前批次，等到指定时间再发送下一批。
