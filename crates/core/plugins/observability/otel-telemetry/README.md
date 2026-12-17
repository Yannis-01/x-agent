# Agent OTel 遥测

`otel_telemetry` 默认关闭。开启后，Core 通过 OTLP/HTTP 将 Agent 执行链路以 Protobuf 格式发送到指定接收端。插件的端点和请求头独立于宿主日志、指标及其他 OTLP 配置。

正常装配时，宿主在环境服务就绪后、Agent 运行时启动前调用 `mount_optional(runtime, codeagent_plugin_otel_telemetry::Factory.registration()).await`。插件工厂通过[环境服务](../../infrastructure/environment-management/README.md)读取本插件声明的六项配置并校验。关闭、读取失败或配置无效时返回 `None`，不创建遥测 Fiber、监听器、队列、客户端或后台任务。启用且配置有效时，宿主通过 `BuiltinRuntime.mount` 和 Cordis Loader 挂载插件。只读维护模式不挂载此插件。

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
- 将 `CODEAGENT_OTEL_ENABLED` 设为 `false` 可关闭插件。更改配置后重启实际运行 Agent 的 Core 进程。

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

启动 Core 后，在同一会话连续发起两次独立输入。两个顶层 Run 应产生两条 Trace，共用 `session.id`。正常回复时检查 `agent.run → model.phase → model.reply`，触发工具审批时检查 `agent.run → tool.call → permission.request`。所有 Span 均带 `codeagent.run.id` 和 `codeagent.outcome`，轮内操作另带 `codeagent.turn.id`。

| Span 名 | `gen_ai.operation.name` | 可核对的内容 |
|---|---|---|
| `agent.run` | `invoke_agent` | 从 `LoopStart` 到运行结算，包含零至多轮 Turn，不含此前排队时间 |
| `context.assemble` | 无 | 组装成功后的 `codeagent.context.message_count` 或失败时的 `codeagent.context.error` |
| `model.phase` | 无 | 本轮模型阶段耗时、`codeagent.model.replies`、`codeagent.model.abandoned`、可用的 `codeagent.model.first_reply_wait_ms` 与 `codeagent.model.error` |
| `model.reply` | `chat` | 一次回复尝试，名称可用时带 `gen_ai.request.model`、`gen_ai.provider.name` |
| `tool.call` | `execute_tool` | 可用时带 `gen_ai.tool.name`、故障类别 `codeagent.tool.failure` 或结果截断标志 `codeagent.tool.truncated` |
| `permission.request` | 无 | 逐次记录批准、拒绝、过期或取消。审批等待与工具执行重叠的时间只算一次 |

若未收到数据，先查本机 `codeagent_otel_telemetry` 的配置或导出诊断。挂载或初始化失败时，在 `codeagent_builtin_plugins` 中查找 `plugin_id=otel_telemetry`。配置或挂载异常不阻断 Core 启动，诊断不包含配置值或底层错误详情。

再核对完整端点、反向代理路径、请求头和证书。接收端可返回 OTLP Protobuf 回执，也支持 JSON 批次结果和队列回执。入队不保证最终入库。HTTP 401、403 和部分拒收不会触发整批重传。

## 如何排查回归

先按 `traceId` 和 `spanId` 去重，检查下节的投递诊断。比较版本时，使用同一任务集，分开统计模型、输入来源和运行结果。资源中可用的 `service.version`、`codeagent.build.commit` 来自编译时的 `CODEAGENT3_VERSION`、`CODEAGENT_BUILD_COMMIT`，缺失或格式不合要求时省略。追踪作用域中的包版本只标记插件。

模型名取自回复事件，运行时优先使用配置的模型标识，未指定时才使用解析结果。这个名称无法证明请求最终路由到哪个后端。统计时单列没有回复的失败阶段，避免仅按回复里的模型名筛选而遗漏这些故障。

### 运行结果和可靠性

下列简写字段均位于 `agent.run`，使用 `codeagent.run.` 前缀。

- `input_origin` 区分用户与系统输入。旧通知缺少此字段时契约默认 `user`，无法与真实用户输入区分。`loop_outcome` 保留循环的实际结果，`abort_requested=true` 时对外的 `codeagent.outcome` 优先显示 `cancelled`。若循环在中止请求到达前已失败，`loop_outcome` 仍为 `failed`，OTel 状态仍为 ERROR。
- 先看 `instance_faulted`、`stop_reason` 和 `error_count`，再按 `first_error.phase`、`first_error.reason`、`first_error.retryable` 聚类。首条错误只是线索。实例故障、失败和过期标为 ERROR。工具或审批的 `rejected`、被替换回复的 `abandoned` 均保留业务分类，状态为 UNSET。评估运行失败率应查看运行结算，避免重复计算多个子操作的故障。
- `turns`、`model_requests`、`tool_calls` 来自运行时。缺少开始通知时不补造耗时，`skipped_phases` 统计跳过的模型阶段，`unpaired_tools.*` 按终态列出只有结束通知的工具，例如 `unpaired_tools.rejected`。准备期拒绝和丢失起点都可能产生此计数。

### 时延和用量

比较各组的运行时长分位数，单列 `unknown`，不要累加嵌套或并发 Span。模型阶段包括请求准备、可能的重试及后处理。首次等待从阶段开始计到观察到响应开始标记或首个内容块，不能据此推断网络首包时间或用户看到首字的时间。阶段失败且没有回复信号时，仍可观察阶段时长，首次等待字段缺省。没有活动阶段的回复直接挂到 Run 下。

例如，运行时长 P95 上升时，先看慢运行里的轮数和工具调用数是否增加，再对比相同轮数下的模型阶段、首次回复等待和审批等待。如果阶段变慢但单次回复时长稳定，可检查等待是否变长、是否有更多回复被重试取代。

按 `codeagent.run.usage_status` 区分用量，表内字段也使用 `codeagent.run.` 前缀。

| 状态 | 判定顺序与统计方式 |
|---|---|
| `unknown` | 运行时以 `unknown_usage` 停止，优先于其他分类 |
| `unverified` | 运行失败或取消、有实例故障或运行错误，或两项 Token 计数均为零 |
| `reported` | 其余已结算运行，使用 `prompt_tokens` 和 `completion_tokens` 比较运行级用量 |

前两类只保留非零的 `known_prompt_tokens`、`known_completion_tokens`。若两项 Token、模型请求数和工具调用数全为零，插件还会省略 `model_requests` 和 `tool_calls`，因为旧通知缺少用量时也会得到这组默认值。

比较用量时同时报告 `reported` 的覆盖率。运行合计无法拆到每次模型请求，也没有缓存计价和实际账单，无法核算真实费用。上下文消息数不代表 Token 数。运行成功不代表答案正确，准确度需要用独立评测结果验证。

## 采集边界与投递诊断

- 插件只订阅运行时和权限的通知契约。消息、调用和审批请求标识仅用于内存匹配，不导出。不发送提示词、回复内容、工具入参和结果正文、审批规则、错误详情或整条业务事件。发布方应保证会话、运行、轮次标识和名称不含敏感内容。
- 当前运行时未在 `LoopStart` 提供父子代理身份，子代理独立建链。跨代理关联目前仅用模拟通知验证。运行时、模型、工具和权限维护方可查阅[事件适配指南](ADAPTATION.md)，了解可选标签、已有事件及验证方法。
- 事件入队不等待网络。入口容量 4096 条，其中为运行开始和结算预留 256 条。出口独立缓冲 1024 条运行摘要和 2048 条子操作。两类均有积压时优先取摘要，连续最多取 32 条后处理等待中的子操作。
- 插件每分钟扫描一次，普通 Run 闲置 30 分钟、含待决审批的 Run 闲置 25 小时后回收。回收或卸载时先为运行摘要申请队列位置，将未结束的 Run 和操作尽力按 `unknown` 收尾，时长截至回收时刻，不补造用量。摘要队列已满时会同时丢弃该 Run 的未结操作。接收端持续不可用、退出排空超过 3 秒或进程崩溃都可能丢失数据。没有磁盘补发，不应用于审计或计费。
- 可重试故障最多额外尝试两次。若接收端的 `Retry-After` 超过 3 秒，或最后一次尝试仍收到等待指示，插件放弃当前批次，等到指定时间再发送下一批。

查看 `codeagent.run.unmatched_events`、`codeagent.run.dropped_children` 和 `codeagent.run.unfinished_children`，识别关联异常、已知丢弃和未结束的子操作。根 Span 本身也可能缺失。本机 `codeagent_otel_telemetry` 每分钟及后台任务结束时记录非零增量。排空超时取消任务时仍会尝试记录已累计的计数，无法核算尚未发送的剩余数据。

| 本机计数 | 检查方向 |
|---|---|
| `filtered_fields`、`input_overflow` | 非法字段被过滤或事件队列拒收。过滤可选名称时仍可能收到 Span |
| `unmatched_run_ends`、`failed_run_ends_without_start` | 无起点的运行结算及其中的循环失败或实例故障。每次异常结算只计一次，不补造 Trace |
| `unpaired_tools`、`unmatched_events` | 仅有终态的工具与其他未匹配事件分别统计 |
| `state_limits`、`expired_runs`、`dropped_roots`、`dropped_children` | 活动状态超限、闲置回收、运行摘要或子操作在输出时丢弃 |
| `failed_batches`、`partial_batches` | 发送失败或回执中存在拒收项。两者按批次计，无法据此确定丢失的 Span 数 |
