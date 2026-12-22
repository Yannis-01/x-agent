# Agent OTel 遥测

`otel_telemetry` 默认关闭。开启后，Core 通过 OTLP/HTTP 将 Agent 执行链路、可选的指标和结构化日志以 Protobuf 格式发送到指定接收端。插件的端点和请求头独立于宿主日志、指标及其他 OTLP 配置。

## 用户配置

在用户级 `settings.json` 中加入 `otelTelemetry`（默认目录为 `~/.cac`）。已有文件只需合并此键。项目、工作区和启动 Flag 不能指定遥测接收端。插件通过 [Settings 服务](../../infrastructure/configuration-and-feature-flags/README.md) 登记字段，公开视图仅显示 `enabled`，完整目标配置由插件读取。关闭时保留注册，不订阅事件，不创建队列、客户端或后台任务。

下面的网关使用同一份 Bearer 凭据接收三种信号。请替换示例地址和凭据。**启用 Trace 会发送用户输入、模型可见文本和工具正文**，只应发给获准接收这些内容的服务。仅配置指标或日志时，插件跳过消息正文和工具正文的采集。

```json
{
  "otelTelemetry": {
    "enabled": true,
    "targets": [
      {
        "name": "team",
        "endpoints": {
          "traces": "https://gateway.example.org/api/public/otel/v1/traces",
          "metrics": "https://gateway.example.org/otel/v1/metrics",
          "logs": "https://gateway.example.org/otel/v1/logs"
        },
        "auth": { "type": "bearer", "token": "<access-token>" }
      }
    ]
  }
}
```

每个目标至少指定一个完整 URL，插件不会追加路径。同一目标的端点必须同源且路径不同，共享一套 HTTP 请求头、证书与连接池。三个信号各自只能配置一次，重复分配会停用整个配置。不同平台或者不同凭据使用各自的目标，例如下列 `targets` 数组。

```json
[
  {
    "name": "langfuse",
    "endpoints": { "traces": "https://langfuse.example.org/api/public/otel/v1/traces" },
    "auth": { "type": "basic", "username": "<public-key>", "passwordEnv": "CODEAGENT_OTEL_PASSWORD" },
    "tls": { "caFile": "D:/secrets/langfuse-ca.crt" }
  },
  {
    "name": "collector",
    "endpoints": {
      "metrics": "https://collector.example.org/v1/metrics",
      "logs": "https://collector.example.org/v1/logs"
    },
    "auth": { "type": "apiKey", "header": "X-API-Key", "keyFile": "D:/secrets/api-key" }
  }
]
```

### 认证方式

每个目标都必须提供 `auth`。缺失或无效的凭据会停用该目标，其他有效目标继续工作。认证失败时不会尝试匿名上报。Basic、Bearer 与 API Key 的凭据来源三选一。

| `auth.type` | 必填项 | 凭据来源 |
|---|---|---|
| `none` | 显式选择无需 HTTP 认证 | 无 |
| `basic` | `username`，由插件组装 Basic 请求头 | `password`、`passwordEnv`、`passwordFile` |
| `bearer` | 插件自动添加 Bearer 前缀 | `token`、`tokenEnv`、`tokenFile` |
| `apiKey` | `header` 指定请求头名称 | `key`、`keyEnv`、`keyFile` |
| `headersFile` | `file` 指向包含完整请求头的 JSON 文件 | 可直接复用原有 `codeagent-headers.json` |

- 直接填写的值会以明文保存在用户文件中。限制文件和目录权限，勿提交真实密钥。单个凭据文件是 UTF-8 文本，最多 16 KiB，可含一个结尾换行。所有文件路径必须是本机绝对路径。
- 环境变量引用仅接受插件已声明的 `CODEAGENT_OTEL_TOKEN`、`CODEAGENT_OTEL_PASSWORD`、`CODEAGENT_OTEL_API_KEY` 或 `CODEAGENT_OTEL_TRACES_SECRET`、`CODEAGENT_OTEL_METRICS_SECRET`、`CODEAGENT_OTEL_LOGS_SECRET`。例如 `{"type":"bearer","tokenEnv":"CODEAGENT_OTEL_TOKEN"}`。
- 远程地址要求 HTTPS，回环测试可用 HTTP。禁止 URL 用户信息、查询参数和片段。客户端不使用系统代理、不跟随重定向。`tls.caFile` 指定额外信任的 PEM CA。如需 mTLS，同时设置 `tls.clientCertFile` 和 `tls.clientKeyFile`，证书和私钥均为 PEM，每个文件最大 1 MiB。mTLS 可与任一 HTTP 认证方式组合。
- 只有用户文件完全没有 `otelTelemetry` 时才读取下方旧环境变量配置。显式 `false` 的 `enabled`、省略 `enabled`、空对象或 `otelTelemetry: null` 都会关闭上报。无效配置不会回退到旧凭据。修改配置或轮换凭据后重启实际运行 Agent 的 Core 进程。

## 兼容原有环境变量

在启动 Core 的环境中配置以下变量。PowerShell 示例使用受限文件提供请求头。接收端不需要认证或其他自定义请求头时，省略最后一行。

```powershell
$env:CODEAGENT_OTEL_ENABLED = 'true'
$env:CODEAGENT_OTEL_TRACES_ENDPOINT = 'https://collector.example.org/v1/traces'
$env:CODEAGENT_OTEL_METRICS_ENDPOINT = 'https://collector.example.org/v1/metrics'
$env:CODEAGENT_OTEL_LOGS_ENDPOINT = 'https://collector.example.org/v1/logs'
$env:CODEAGENT_OTEL_HEADERS_FILE = 'D:\secrets\otel-headers.json'
```

- `CODEAGENT_OTEL_TRACES_ENDPOINT` 必须是接收 Trace 的完整 URL，包含反向代理前缀和目标路径。插件直接向该地址发送 POST 请求，不追加路径。URL 中不得含用户信息、查询参数或片段。请求不走系统代理，不跟随重定向。
- `CODEAGENT_OTEL_METRICS_ENDPOINT` 和 `CODEAGENT_OTEL_LOGS_ENDPOINT` 分别可选。未设置时保持原有行为。三个完整地址必须同源且路径不同，因为共用认证请求头和 CA。若有跨域接收需求，在受控网关按路径转发。只支持 Trace 的后端不能直接用作指标或日志接收端。
- 使用私有 CA 时，将 `CODEAGENT_OTEL_CA_FILE` 设为本机 PEM 文件的绝对路径，最大 1 MiB，仅用于 HTTPS。
- 默认仅允许回环地址使用明文 HTTP，例如 `http://127.0.0.1:4318/v1/traces`。远程 HTTP 会暴露凭据和遥测数据，仅在受控环境中显式设置 `CODEAGENT_OTEL_ALLOW_INSECURE_HTTP=true` 才可使用。
- 将 `CODEAGENT_OTEL_ENABLED` 设为 `false` 可关闭插件。更改配置后重启实际运行 Agent 的 Core 进程。

### 指标与日志

插件从 Cordis 的运行、上下文、模型阶段、回复、工具及审批通知生成操作指标和诊断摘要。业务插件通过独立的 `agent_telemetry::event!` 接口发送结构化日志。两个入口都不读取宿主日志或已有会话。三个出口分别保存待发批次和确认进度。详见[遥测持久化与恢复](RECOVERY.md)。

- `codeagent.operation.duration` 使用秒为单位的 Delta Histogram，按固定操作类型和终态分组。count 为本批实际观测到的操作次数，每组最长耗时样本的 exemplar 带 Trace ID 和 Span ID。不要叠加嵌套阶段。模型回复耗时不代表服务商网络延时。
- 运行汇总按批次提供轮次、模型请求、工具调用、已确认的输入输出 Token、错误、未匹配、未闭合及丢弃的子操作等 Delta Counter。只对已有字段求和，不填补缺失用量。Token 仅在运行总量状态为 reported 时计入，维度不包含会话和操作标识。
- 运行诊断摘要以及失败、超时、放弃、拒绝、取消和未确认终态使用原操作的 Trace ID 和 Span ID。出口自身的告警只写本机。三个出口独立成功或失败，关联标识不保证三个后端同时存在记录。

### 业务诊断日志

Core 内置挂载使用原有的 Logs 目标。只有配置了有效的 Logs 出口才接收业务事件。嵌入式调用者通过显式配置创建插件时默认关闭进程级接收，独占进程的宿主可调用 `Config::with_business_logs()`。同进程有多个接收者时暂停分发，卸载时先移除接收者再排空。业务插件直接调用[独立接口](../../../../common/agent-telemetry/README.md)，无需安装 `tracing` 订阅器。原日志级别、目标和输出方式各自生效。

在日志数据集中用 `attributes.codeagent.log.source = business` 识别新事件。事件名以 `codeagent.business.` 开头，保留 DEBUG、INFO、WARN、ERROR 级别、固定描述和产生事件的 Rust 模块及行号。上下文消息数、模型调用耗时和用量、重试延迟等按实际来源填入。模型流按请求累计分片数（含重试），在回复、失败、断流或取消时写入 `codeagent.model.stream_chunks`。该计数不读取本地分片日志开关。相同用量可能同时出现在调用和回复诊断中，汇总使用原来的运行指标，不能把诊断日志相加。

- 插件按会话和运行标识查找活动运行，再按轮次、消息、工具调用或审批请求匹配节点。任务作用域在运行、轮次、模型、上下文和工具准备路径传递这些标识。并行调用各自持有作用域。
- 已匹配的日志在 OTLP 记录的标准 `trace_id` 和 `span_id` 字段复用节点 ID，`gen_ai.conversation.id` 沿用匹配 Span 的根会话标识。OpenSearch 中使用 `traceId` 和 `spanId` 联查。只确定了运行时，日志引用运行根节点。只有会话标识、存在多个候选、操作已结束且没有可确认的运行、或服务级日志没有活动上下文时，两个字段留空。已知且通过校验的会话、运行与轮次标识仍然保留。
- 调用、审批及消息的私有匹配键不出进程。业务日志不接收任意格式化文本、提示词、模型正文、HTTP 请求、工具参数、文件路径或原始错误对象。进程边界外的 TUI 与第三方进程不自动接入。
- 同一发送批次内连续出现、没有会话或链路归属、没有测量值的同一处 DEBUG 日志合并为一条，保留首次时间。合并数量见 `codeagent.log.occurrences`，缺省按 1 计。关联到 Span 的日志及告警逐条保留。
- 业务日志和 Cordis 事件共用有界 FIFO，保证同一调用链上的先后顺序。入口只在剩余容量至少为四分之三时接纳业务日志，优先保留生命周期通知。日志单独进入 Logs 发送队列，既不创建 Span 也不更新次数或用量。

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

以下独立探针仅读取环境变量，会**向环境变量指定的接收端发送一条合成 Trace**，仅在联调时运行。探针不读取实际会话。收到成功回执后，按打印的 `session.id` 在接收端查询，确认数据已入库。

```powershell
$env:CODEAGENT_OTEL_PROBE = 'send'
try {
    cargo test --locked -p codeagent-plugin-otel-telemetry --lib export::tests::otlp_probe -- --exact --ignored --nocapture
} finally {
    Remove-Item Env:CODEAGENT_OTEL_PROBE
}
```

启动 Core 后，在同一会话连续发起两次独立输入。两个顶层 Run 应产生两条 Trace，共用 `gen_ai.conversation.id`。该字段与 `session.id` 都指向根会话，诊断日志沿用相同标识。正常回复时检查 `agent.run → model.phase → model.reply`，触发工具审批时检查 `agent.run → tool.call → permission.request`。所有 Span 均带 `codeagent.run.id` 和 `codeagent.outcome`，轮内操作另带 `codeagent.turn.id`。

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

### GenAI 输入输出

插件采用 [OpenTelemetry GenAI v1.41 的 Span 属性约定](https://github.com/open-telemetry/semantic-conventions/blob/v1.41.0/docs/gen-ai/gen-ai-spans.md)。为兼容将属性映射为字符串的索引，消息数组以 JSON 字符串写入 OTLP Span。新数据不再写入 `langfuse.observation.input` 和 `langfuse.observation.output`。依赖旧键的看板需更新查询，历史记录保留原字段。

| Span | 属性 | 取值 |
|---|---|---|
| `agent.run` | `gen_ai.input.messages` | 本次提交的用户文本，角色为 `user` |
| `agent.run`、`model.reply` | `gen_ai.output.messages` | 可见回复文本，角色为 `assistant`。运行节点只记录末轮可确认的完整回答 |
| `tool.call` | `gen_ai.tool.call.arguments`、`gen_ai.tool.call.result` | 分别记录参数 JSON 和可用的返回文本或结构化结果 JSON |
| `agent.run` | `gen_ai.usage.input_tokens`、`gen_ai.usage.output_tokens` | 仅在 `codeagent.run.usage_status=reported` 时记录，与现有运行汇总相同。统计时选一套字段 |

例如，解码后的输出消息如下。回复通知没有提供模型停止原因，因此 `finish_reason` 取 `unknown`。运行时没有提供逐次请求的完整消息列表和用量，插件不会把根节点的用户输入和 Token 总量复制到每次模型回复上。

```json
[{"role":"assistant","parts":[{"type":"text","content":"你好"}],"finish_reason":"unknown"}]
```

## 采集边界与投递诊断

- **启用 Trace 后，新 Trace 会携带用户输入、模型可见文本、工具入参和返回正文**，可能包括业务数据、路径和文件内容。仅连接有权接收这些数据的端点。插件对常见凭证做尽力遮盖，无法识别任意文本中的所有秘密。Metrics、Logs 和本机诊断不复制正文。插件从 Cordis 通知采集 Trace 正文，不读历史、SSE 或业务服务，不导出整条事件、隐藏推理、审批规则和私有匹配键。
- 运行输入优先匹配提交标识和用户消息标识。仅有提前确认的用户消息时，在同会话无并发、10 秒内仅有一个候选的情况下匹配，并标记 `confirmed_prompt_inferred`。合成消息和静默消息不参与。
- 模型节点按运行、轮次、消息和已结束的 `prt_N` 文本块重组可见回复。只将成功运行末轮唯一成功且未发现截断的回复作为运行输出，标记 `last_turn_reconstructed`。通知丢失可能导致缺字。没有回复事件时不从工具结果推测答案。部分 AgentKernel 版本仅发布阶段事件，因而只有 `model.phase`。
- 工具优先按运行、轮次和调用标识配对。缺少上层通知时，执行层开始事件只能关联到同会话唯一有轮次的运行，并标记 `execution_session_inferred`。返回事件还须匹配同一调用引用。结果采用已发布的文本，文本为空时使用结构化结果。缺少执行起点时不伪造工具耗时。
- 单字段上限 128 KiB，包含消息结构和 JSON 转义。超长文本按 UTF-8 边界截取并保留完整 JSON 结构，超大结构体省略，分别标记 `codeagent.input.truncated` 或 `codeagent.output.truncated`。待关联正文共享 16 MiB 预算。正文仅供在线上报。内存队列限流或从磁盘副本恢复时，可通过 `codeagent.body.omitted` 的 `backpressure` 或 `persistence` 判断省略原因。
- 当前运行时未在 `LoopStart` 提供父子代理身份，子代理独立建链。跨代理关联目前仅用模拟通知验证。运行时、模型、工具和权限维护方可查阅[事件适配指南](ADAPTATION.md)，了解可选标签、已有事件及验证方法。
- 通知回调不等待磁盘或网络。入口容量 4096 条，其中为运行开始和结算预留 256 条。后台按 200 毫秒或批量阈值提交，未提交的事件仍可能丢失。正常卸载最多等待 3 秒。
- 插件每分钟扫描一次，普通 Run 闲置 30 分钟、含待决审批的 Run 闲置 25 小时后回收。回收或卸载时将未结束的运行和操作尽力按 `unknown` 收尾，不补造用量。
- 下次启用时恢复未完成操作，按原端点和凭据续传未确认批次。接收端已接收而本地确认丢失时可能重复发送。详细的[存储位置、恢复条件、配额和重试策略](RECOVERY.md)也说明了磁盘故障和异常退出时的限制。

查看 `codeagent.run.unmatched_events`、`codeagent.run.dropped_children` 和 `codeagent.run.unfinished_children`，识别关联异常、已知丢弃和未结束的子操作。根 Span 本身也可能缺失。本机 `codeagent_otel_telemetry` 每分钟及后台任务结束时记录非零增量。排空超时取消任务时仍会尝试记录已累计的计数，无法核算尚未发送的剩余数据。

| 本机计数 | 检查方向 |
|---|---|
| `business_overflow` | 业务诊断因入口拥塞或内存信号队列容量保护被丢弃 |
| `filtered_fields`、`input_overflow` | 非法字段被过滤或事件队列拒收。过滤可选名称时仍可能收到 Span |
| `unmatched_run_ends`、`failed_run_ends_without_start` | 无起点的运行结算及其中的循环失败或实例故障。每次异常结算只计一次，不补造 Trace |
| `unpaired_tools`、`unmatched_events` | 仅有终态的工具与其他未匹配事件分别统计 |
| `state_limits`、`expired_runs`、`dropped_roots`、`dropped_children` | 活动状态超限、闲置回收、运行摘要或子操作在输出时丢弃 |
| `failed_batches`、`partial_batches` | 发送失败或回执中存在拒收项。两者按批次计，无法据此确定丢失的 Span 数 |
| `storage_failures`、`evicted_batches`、`recovered_spans` | 存储操作失败次数、过期或超额移除的批次数、恢复的未完成操作数 |
