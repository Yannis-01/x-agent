# 模型调用接入指南

本文面向权限模式、AgentLoop 和上下文模块的开发者。以 Core 当前实现为准，契约版本见根 [Cargo.toml](../Cargo.toml)。

## 从 settings.json 接入模型

Core 按 `CODEAGENT3_SETTINGS_DIR`、`CODEAGENT3_CONFIG_DIR`、`~/.cac` 的顺序选择第一个非空目录，读取该目录中的用户 `settings.json`。通过默认启动入口装配模型目录时，Core 会登记 `enterprise.providers` 中启用、协议可用且地址、主模型和凭据齐全的接入。

```json
{
  "enterprise": {
    "providers": {
      "lab": {
        "protocol": "openai-chat",
        "apiBaseUrl": "https://gateway.example/v1",
        "apiKeyEnv": "MODEL_GATEWAY_API_KEY",
        "mainModel": "org/model"
      }
    }
  }
}
```

`lab` 是接入 ID，`org/model` 是上游模型 ID。将地址和模型 ID 替换为真实值，在 Core 进程的环境中设置 `MODEL_GATEWAY_API_KEY`。内置协议包括 `openai-chat` 和 `openai-responses`，按网关实现选择。完整验证步骤见[社区模型手工验证指南](community-model-manual-verification.md)。

## 导出模型 HTTP 请求结构摘要

在启动 Core 的终端中设置 `CODEAGENT3_BODY_DEBUG`。未设置或为空时关闭，**任何非空值都会开启，包括 `false` 和 `0`**。也兼容小写变量名 `codeagent3_body_debug`。已运行的 Core 需要重启才能继承新环境。

```powershell
$env:CODEAGENT3_BODY_DEBUG = 'true'
```

Core 为发往 `/chat/completions`、`/responses` 或 `/v1/messages` 的模型对话 POST 请求导出带缩进的 JSON。路径可带网关前缀。模型列表、预校验和消息计数不导出。默认目录是 `~/.cac/debug/`，设置了绝对路径 `CODEAGENT3_CONFIG_DIR` 时使用该目录下的 `debug/`。

| 文件 | 内容 |
| --- | --- |
| `raw-codeagent-<时间戳>.json` | 编码前的 `tools_count` 和 `tools`，每项只包含经过标识过滤的 `name` 与 `defer_loading`。没有工具时省略此文件。 |
| `request-<时间戳>.json` | `timestamp`、经过标识过滤的 `model`、`streaming`、`tool_choice` 类别、`tools_count` 和 `messages_count`。Responses 按 `input` 计数。为兼容原有读取脚本，`full_body` 字段保留，值固定为 `null`。 |

例如 `request-2026-12-13T12-52-35-123+08-00.json`。同一请求的两个文件共享本地时间戳，同毫秒冲突时追加相同序号。工具清单在编码前提交后台写入，请求摘要在发送前提交。编码失败时可能只有工具清单。流式、非流式请求和每次重试分别导出，后台写入失败不影响模型调用。

调试快照不再写入请求正文、HTTP 请求头或响应。模型和工具标识不符合格式时显示为 `[redacted]`。旧快照可能包含完整提示词、代码、工具参数、工具结果和图片；升级不会自动清理这些文件。此开关不控制下文的会话请求记录。调试结束后在 PowerShell 运行 `Remove-Item Env:CODEAGENT3_BODY_DEBUG` 并重启 Core，按需清理已导出的文件。

## 模型调用方式

模型目录装配完成后，Core 在 Cordis 发布 `model_access_contracts::services::LlmRuntimeService`，服务名是 `codeagent.model.inference`。`core_runtime_services::llm::LlmRuntimeService` 是同一类型的重导出。需要该入口的插件在 `Plugin::inject` 返回 `InjectSpec::none().require::<LlmRuntimeService>()`，再从插件上下文获取服务。

```rust
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::{CallContext, ModelRouteScope};
use model_access_contracts::{
    inference::{AdapterCall, ChunkStream, CoreError},
    services::LlmRuntimeService,
};

async fn stream_model(
    context: &PluginRunContext,
    call_context: CallContext,
    routes: Option<ModelRouteScope>,
    input: AdapterCall,
) -> Result<ChunkStream, Box<dyn std::error::Error + Send + Sync>> {
    let service = context.get::<LlmRuntimeService>()?;
    let chunks = service.call_async(|service, _| async move {
        let runtime = service.bind(call_context, routes.as_ref())?;
        let prepared = runtime.prepare_call(None, Some(input.signal.clone())).await?;
        Ok::<_, CoreError>(prepared.stream(input))
    }).await??;
    Ok(chunks)
}
```

`CallContext` 由可信宿主认证并授权，`turn_id` 须留空。工作区调用须传入与调用主体和工作区一致的 `ModelRouteScope`。已接纳的正式 Turn 由调度器提供绑定本轮模型的 `LlmRuntimeApi`。

拿到 `LlmRuntimeApi` 后，调用方先通过 `prepare_call` 绑定模型并传入 `CallControls`，再将 `AdapterCall` 交给 `PreparedCall`。

| 调用方式 | 返回内容 | 使用场景 |
| --- | --- | --- |
| `PreparedCall::complete(AdapterCall).await` | 聚合的终态或失败 | 权限模式的辅助判断等一次性推理 |
| `PreparedCall::stream(AdapterCall)` | 逐块读取增量与 `Finish` 终态 | AgentLoop 等流式用例 |

每个 `PreparedCall` 只有一次分发资格。`complete` 内部消费同一条流直到收到 `Finish`。两个入口共用同一次分发资格。上下文模块通过 `model_context_window` 读取实际模型、总窗口和已声明的输入、输出上限。

流式调用从 `Start` 的 `BlockHeader.message_id` 读取当前模型回复的 ID，并按 `block_index` 关联带 `type` 的 `BlockStart`、增量和 `BlockCompleted`。每个内容块开始一次。工具块即使只有完整块，也会在完成之前收到开始分片。`BlockCompleted` 只携带块索引和完成的内容。成功的 `Finish` 返回同一个 `ModelReply.message_id`，非流式 `complete` 直接返回本次调用的这个 `ModelReply`。新试次若对调用方可见，会用新流头切换回复 ID。调用结算读取 `Finish` 中的最终用量，失败终态也可能携带已知用量。

### 参数与返回值

| 方法 | 参数 | 返回值 |
| --- | --- | --- |
| `prepare_call(options, signal).await` | `options` 可指定 `target` 和控制项覆盖。省略时使用当前作用域的默认值。`signal` 是可选的附加取消令牌 | `Ok(PreparedCall)` 携带已绑定的模型信息和重试提示。`Err(CoreError)` 表示准备失败。此步完成选模和绑定 |
| `prepared.stream(input)` | `input` 是本次的 `AdapterCall` | `ChunkStream` 按需返回增量及唯一的 `Finish(Result<ModelReply, CallFailure>)`。开始轮询时才尝试分发，流在终态后结束 |
| `prepared.complete(input).await` | 与 `stream` 相同的 `AdapterCall` | `Ok(ModelReply)` 携带回复 ID、完整内容、停止原因及用量。`Err(CallFailure)` 携带失败类别和已知用量。仅返回终态 |

`ModelTargetOptions.route` 是接入 ID，对应 `ModelRef.provider_id`。例如两个接入都注册了 `org/model`，传 `route: Some("gateway-a".into())` 搭配 `model_id: Some("org/model".into())` 即选中 `gateway-a` 下的模型。目录调用仅传 `model_id` 时，该 ID 须在可见接入中唯一。仅传 `route` 时，它须匹配当前模型的接入。已绑定的正式 Turn 使用本轮模型，`target` 留 `None`。

`PrepareCallOptions.controls` 可整体省略。目录调用的 `prepare_call` 选定模型后，按当前作用域及 `provider_id + model_id` 从 SQLite 的 `custom_provider_models_cache.payload_json` 读取对应模型的 `modelParam`。同一份目录 JSON 保存模型能力上限和已配置的调用默认值，包括 `temperature`、`top_p`、`stop`、推理设置和 `callControls`。自定义模型可在 `modelDefaults[model_id]` 中设置默认值。`None` 使用数据库默认值，`Some` 覆盖对应字段。例如 `controls.enable_prompt_caching = Some(false)` 显式关闭缓存，`controls.transport = Some(TransportPreference::Auto)` 显式选择自动传输。输出上限优先取显式 `max_output_tokens_override`，其次取 SQLite 默认值，并受模型能力和预算限制。控制项的执行由所选适配器和协议决定。

- `stop` 接收非空的文本序列列表，如 `Some(vec!["<END>".into()])`。内置 `openai-chat` 将它发送给上游，所选模型也须支持停止序列。当前 Core 的其他路由在准备阶段返回 `STOP_SEQUENCES_UNSUPPORTED`。
- 显式指定 `tool_choice` 或 `output_format` 时，当前 Core 在准备阶段分别返回 `TOOL_CHOICE_UNSUPPORTED` 或 `OUTPUT_FORMAT_UNSUPPORTED`。
- 两个提示缓存开关、`transport` 和 `speed` 保留为兼容字段。Core 公开推理入口收到非默认值时会发出 `control.degraded`。Provider 专用参数由该接入的配置和 codec 明确接收及编码。

### 自定义 Chat 模型的思考参数

Core 依次使用 `enterprise.providers[接入 ID].modelDefaults[模型 ID].thinkingFormat`、接入级 `thinkingFormat`、模型目录明确声明的字段和官方端点规则。普通 `/models` 只返回模型 ID 时，Core 根据实际主机、请求路径和必要的模型 ID 匹配规则。例如 `apiBaseUrl: "https://api.deepseek.com"` 选择 DeepSeek Chat 格式，同名模型在其他网关由该网关的配置和目录决定。

| `thinkingFormat` | 上游请求字段 |
| --- | --- |
| `openai` | `reasoning_effort`。启用时提供具体强度。关闭时仅在模型已知支持 `none` 或显式声明 `reasoningEffortNone: true` 时发送 `"none"` |
| `deepseek` | `thinking: {"type":"enabled"}` 或 `{"type":"disabled"}`。启用时可以同时提供 `reasoning_effort` |
| `qwen` | `enable_thinking: true` 或 `false` |

省略思考开关和强度时，Core 让上游使用默认行为。未知格式或无法表达的显式控制会在发送前返回验证失败。已经依赖 `thinking` 对象的第三方网关可以给对应模型配置 `"thinkingFormat": "deepseek"`。接入级配置适用于采用同一格式的模型，协议 `openai-responses` 使用自己的 `reasoning.effort`。

目录的 `supported_parameters` 可以声明 `reasoning_effort` 或 `enable_thinking`。仅声明 `thinking` 时缺少对象结构，列出字段名时也无法得知是否接受 `"none"`。这些场景可以用模型级配置表达上游能力。

`AdapterCall` 携带本次请求的内容、元数据和分发约束。

| 字段 | 用途 |
| --- | --- |
| `messages` / `system` | 有序会话消息与独立系统提示 |
| `tools` | 本次调用提供的工具定义。当前 Core 文本兼容层要求空列表 |
| `metadata` | 宿主元数据。`metadata.input_token_count` 仅填投影后的可信精确计数 |
| `purpose` | 调用用途，例如 `Primary`、`Auxiliary` 或 `Probe`，运行时据此应用调用策略 |
| `budget` / `task_budget` | `budget` 是本次调用的绝对截止时间和含首发的最大尝试次数。`task_budget` 表达上游任务预算，当前 Core 文本兼容层使用 `None` |
| `signal` | 本次请求的必填取消令牌。它与宿主令牌及准备时提供的附加令牌共同生效 |

## 权限模式旁路

用例是权限模式需要模型协助分类或解释，最终权限判定仍由权限策略完成。当前 Core 提供通用进程内入口。权限模式的调用方需要由宿主接入，现有 [Probe](../crates/core/plugins/model-management/model-custom/src/probe.rs) 可作为生产调用示例。

1. 由可信宿主先认证主体并授权这次辅助推理。调用插件注入 `LlmRuntimeService`，再用 `bind` 传入 `CallContext` 和已验证的 `ModelRouteScope`。上下文中的工作区、主体须与作用域相符，且 `turn_id` 须留空。需要关联到某轮的旁路任务，由宿主另建具有独立授权、截止时间和取消信号的辅助上下文。
2. 优先用 `route` 指定获准的接入 ID，并用 `model_id` 指定完整模型 ID。`target` 为 `None` 时沿用当前会话模型，无会话时使用个人及部署默认链。
3. 用 `CallPurpose::Auxiliary` 表示通用辅助调用，同时设单次预算和宿主截止时间。当前实现将非主流程限制为单次发送。`AutoClassifier` 额外收紧到 8 秒，权限模块仍需自行完成授权。
4. 将回复当作辅助判断的输入。模型失败或超时按权限模块既有策略处理，模型回复本身不能产生授权或替代审批。

下面的调用从宿主已经给出的 `LlmRuntimeApi` 句柄开始。传入的取消令牌来自该辅助任务，`deadline` 是它的绝对截止时间。

```rust
use core_contracts::CancellationToken;
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallBudget, CallControls, CallFailure, CallPurpose,
    CoreError, LlmRuntimeApi, MessageContent, ModelReply, ModelTargetOptions,
    PrepareCallOptions, Role,
};
use std::{num::NonZeroU32, time::Instant};

#[derive(Debug)]
enum AuxiliaryError {
    Prepare(CoreError),
    Call(CallFailure),
}

async fn ask_for_assistance(
    runtime: &dyn LlmRuntimeApi,
    target: ModelTargetOptions,
    input: String,
    signal: CancellationToken,
    deadline: Instant,
) -> Result<ModelReply, AuxiliaryError> {
    let mut controls = CallControls::default();
    controls.max_output_tokens_override = Some(64);
    let prepared = runtime
        .prepare_call(
            Some(PrepareCallOptions { target: Some(target), controls: Some(controls) }),
            Some(signal.clone()),
        )
        .await
        .map_err(AuxiliaryError::Prepare)?;

    let request = AdapterCall {
        messages: vec![AdapterMessage { role: Role::User, content: MessageContent::Text(input) }],
        system: vec![],
        tools: vec![],
        metadata: Default::default(),
        purpose: CallPurpose::Auxiliary,
        budget: Some(CallBudget { max_attempts: NonZeroU32::MIN, deadline }),
        task_budget: None,
        signal,
    };
    prepared.complete(request).await.map_err(AuxiliaryError::Call)
}
```

当前兼容入口接受文本消息。非空 `tools` 和 `Some(task_budget)` 会在发网前返回校验失败。只有宿主掌握投影后请求的精确 token 数时，才填 `metadata.input_token_count`。窗口压力估算留给上下文模块。

## AgentLoop 主流程

V2 AgentLoop 通过 `LlmRuntimeService` 绑定推理运行时，将实例配置的 `max_tokens` 放到 `prepare_call()` 的 `CallControls`，再调用 `prepared.stream(input)` 发出 `AdapterCall`。省略选模时，目录运行时解析当前作用域的默认模型。

目录模式下，调度器读取该 Turn 已接纳的模型和 Provider 配置身份，在派发前复核绑定，并向 AgentLoop 提供绑定本轮 Provider 的模型运行时。路由退休、配置身份变化或绑定缺失时，派发链返回对应错误。

1. AgentLoop 用本轮消息、剩余 token、剩余费用和宿主提供的 `CallContext` 做本地预检。预检通过后，记录这一步的预算，再创建受本次调用的截止时间和取消信号约束的上下文。
2. AgentLoop 将请求转换成 `CallPurpose::Primary` 的 `AdapterCall`，直接调用 `runtime.prepare_call(None, Some(input.signal.clone())).await`，然后调用 `prepared.stream(input)`。此处的 `None` 表示使用运行时已经绑定的本轮模型。
3. AgentLoop 逐块读取流，将 `TextDelta` 转给宿主，收到 `Finish` 后取得内核动作或失败。成功和失败中已有的可信用量均按终态记账。成功终态里的工具动作交给工具权限检查。

按[目录路由绑定](../crates/core/bootstrap-runtime/src/scheduler/dispatch/catalog.rs)、[V2 Loop 的模型请求阶段](../crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/phases/model_request.rs)、[运行时的 `prepare_call`](../crates/core/plugins/model-management/cac-llm/src/inference.rs)和[失败用量回归](../crates/core/plugins/model-management/cac-llm/tests/unit/inference.rs)阅读源码。

## 模型请求的 waterfall hook

`cac-llm` 在每次 HTTPS 模型请求上发布下列 Cordis 事件。所有事件参数都带请求级 `cancellation: CancellationToken`，订阅方调用 `cancellation.cancel()` 即打断当前模型请求；所有决策输出都带 `abort: bool` 与 `error: Option<ModelHookError>`，`error` 可以给出自定义 `code`、`reason`、类别、状态码和建议重试间隔。`abort` 与 `error` 同时给出时 `error` 优先。单个订阅方故障按原载荷放行，不阻断模型调用。

| 事件 | 分发方式 | 参数 / 决策 | 能力 |
| --- | --- | --- | --- |
| `pre/model-request` | waterfall | `ModelRequestBeforeArgs` / `ModelRequestBeforeOutput` | 改写请求头与编码后的正文、改写结构化 `AdapterCall`、阻止请求并以自定义错误返回 |
| `model-request/started` | emit | `ModelRequestStartedArgs` | 仅通知请求已经发出 |
| `model-request/retried` | emit | `ModelRequestRetriedArgs` | 仅通知订阅方要求的下一次尝试即将开始 |
| `model-chunk/received` | waterfall | `ModelChunkArgs` / `ModelChunkOutput` | 改写文本、思考、工具参数、块开始、扩展分片；中止或以自定义错误结束 |
| `model-block/completed` | waterfall | `ModelBlockArgs` / `ModelBlockOutput` | 改写已完成的正文、思考、工具调用内容块 |
| `model-usage/updated` | waterfall | `ModelUsageArgs` / `ModelUsageOutput` | 改写用量 |
| `post/model-request` | waterfall | `ModelRequestFinishedArgs` / `ModelRequestFinishedOutput` | 改写成功响应体、以自定义错误结束、改写请求体并重试 |
| `model-request/failed` | waterfall | `ModelRequestFailedArgs` / `ModelRequestFailedOutput` | 改写失败类别、状态、用量与诊断字段，改写请求体并重试 |

事件契约在 `cac-llm-contracts`。`pre/model-request` 的 `request` 是编解码器写出的线格式快照（方法、路径、查询串、头、正文、是否流式）：头里的 `Authorization` 等传输层受保护字段不会被暴露，订阅方追加这些字段会在构造 HTTP 请求时被拒绝。`call` 只在结构化路径提供；内核兼容路径为 `None`，此时只能改写线格式请求。

成功终态和失败终态都允许订阅方返回 `retry`（改写后的线格式请求）或 `retry_call`（结构化载荷）。每次逻辑调用最多由 hook 触发两次重试；重试沿用同一个取消令牌和截止时间，并以新的 `attempt` 重新发布 `pre/model-request`、`model-request/started` 与分片事件。已交付给调用方的分片不会撤回。`CallFailure.error_code` 与 `raw_error` 保存订阅方给出的 `code` 与 `reason`；对外公开错误仍按失败类别和内核细节投影。

```rust
use cac_llm_contracts::{ModelRequestBeforeEvent, ModelHookError};
use cordis_plugin_sdk::Listener;

context.on(Listener::<ModelRequestBeforeEvent>::around(
    |_, mut args, next| Box::pin(async move {
        if args.model.model_id == "blocked-model" {
            return Ok(cac_llm_contracts::ModelRequestBeforeOutput {
                error: Some(ModelHookError::new("MODEL_BLOCKED", "model is not approved")),
                ..Default::default()
            });
        }
        args.request.headers.push(("x-routed-by".into(), "policy".into()));
        next.run(args).await
    }),
))?;
```

`LlmRuntimePlugin` 在装配时把本代次的 Cordis 上下文登记为 hook 入口，退役时清除。只用 `CacLlmPlugin` 直接构造目录、不挂载 `LlmRuntimePlugin` 的嵌入式场景不会自动登记。这些事件只覆盖 `cac-llm` 的 HTTPS 适配器；其他自定义 `ModelAdapter` 未经该适配器时不发布。

订阅方给出的 `code` 与 `reason` 保存在结构化 `CallFailure.error_code` 与 `raw_error`，供 hook 之后的消费方诊断。内核兼容路径和最终公开错误仍按既有 `ModelFailure` 类别、细节和上游状态投影，不新增任意错误码。

流式文本一旦通过 `model-chunk/received` 或 `model-block/completed` 交付给调用方就已经生效；`post/model-request` 的回复体改写作用于终态 `ModelReply`（工具动作、用量和一次性 `complete` 调用），不会撤回已经交付的文本增量。需要改写持久化正文时应在分片或块完成 hook 处理。

## 上下文查询模型窗口

上下文只需要容量时，调用 `model_context_window`。它读取实际绑定目标的能力快照，单位为 token。查询不会准备或分发一次推理，也不会触发分类。

| 字段 | 含义 |
| --- | --- |
| `model` | 实际解析的接入和模型 |
| `context_window` | 总上下文窗口，尚未扣减输出预留、工具或压缩余量 |
| `max_input_tokens` | 能力快照声明的单次输入上限，未声明时为 `None` |
| `max_output_tokens` | 能力快照声明的单次输出上限，未声明时为 `None` |

输入和输出上限独立于总窗口。单独的上限缺失时，调用方可按总窗口和本次输出预留进行预算估算。当前调用的实际可用量还受请求预算与控制项影响。

```rust
use model_access_contracts::inference::{
    CoreError, LlmRuntimeApi, ModelContextWindow, ModelTargetOptions,
};

async fn read_window(
    runtime: &dyn LlmRuntimeApi,
    target: Option<ModelTargetOptions>,
) -> Result<ModelContextWindow, CoreError> {
    runtime.model_context_window(target).await
}
```

- **接纳前或独立辅助任务**。调用方通过 `LlmRuntimeService::bind` 获取已授权的推理句柄，再查询窗口。传 `None` 查询当前模型。指定目标时同时提供接入与完整模型 ID。返回的 `window.model` 可作为随后准备调用的显式目标。
- **已接纳的 Turn**。宿主用调度器装配的本轮运行时调用 `model_context_window(None)`，再把返回的窗口传给需要容量的上下文模块。查询沿用这轮已复核的 Provider 绑定。
- **目录没有有效窗口**。查询返回 `CoreError::Unavailable`。调用方应区分明确容量与估算，不把缺值当成某个模型家族的已声明容量。

实现见[窗口查询](../crates/core/plugins/model-management/cac-llm/src/inference.rs)和[配置窗口回归](../crates/core/plugins/model-management/model-custom/tests/settings_window.rs)。

## 会话请求记录

`cac-llm` 内的 `LlmRequestPlugin` 默认启用。启动服务前将 `CODEAGENT3_LLM_REQUEST_LOG` 设为 `0`、`false`、`no` 或 `off` 可关闭，忽略大小写和首尾空白。没有可用会话目录或会话禁用持久化时跳过记录。

记录写到会话服务返回的完整目录下的 `llm/requests.jsonl.gz`。当前 Core 宿主使用 `<data-dir>/.cac/projects/<项目目录>/<会话 ID>/`。文件包含模型可见的提示词、消息、工具参数、图片以及可能含有敏感信息的错误正文，分享前请检查内容。插件不采集 HTTP 请求头，也不向公共事件或普通运行日志转发正文。

每行 JSON 单独压成一个 gzip member。读取时使用支持多 member 的解压器。每次调用有一个 `requestId`，每次尝试的 `attemptNumber` 从 1 开始。记录还包含 UTC 时间 `timestamp`、`sessionId`、`querySource` 和可选的 `agentId`。

| 类型 | 读取方式 |
| --- | --- |
| `full` | 把 `params` 作为当前基线。参数取自协议编码前的模型输入和合并后的控制项。 |
| `diff` | 对同一会话、代理和来源的上一份参数应用 RFC 6902 JSON Patch 数组 `delta`，以结果更新基线。空数组表示参数不变。 |
| `error` | 查看 `httpStatus`、`message` 和 `errorBody`。正文沿用传输层读取上限，无法取得时为 null。 |
| `abort` | 查看 `reason`、`usage` 和按块排列的 `partialContent`。取消、超时和提前丢弃流分别记录为 `user`、`timeout`、`stream_dropped`。 |

错误和中断不改变基线。差异不比全文短、基线失效或轮转后重新写全文。每个会话每秒最多写 10 条，活动文件达到 5 MiB 后在下次追加前轮转，最近三份历史按从新到旧命名为 `requests.1.jsonl.gz` 到 `requests.3.jsonl.gz`。已有文件达到 50 MiB 时只接受不超过 64 KiB 的 JSON 行，压缩后追加会超过 100 MiB 时跳过该条。已有文件达到或超过 100 MiB 时在下一次写入前轮转，避免持续停写。

后台线程串行处理序列化、压缩和文件写入。队列满、限流、写入失败或进程强制退出时可能丢失记录，服务正常卸载或进入只读恢复时会排空队列。会话已关闭、删除或迁移时跳过旧路径的待写记录。每个写入线程独立累计写入失败次数，在第 1、2、4、8 次等 2 的幂次失败时输出警告，只附带错误类别和累计次数。写入失败不影响模型请求或后续记录。

## 模型事件

插件按职责从下面三个模块引入事件类型。事件名中的前缀标明发布插件。

| 契约模块 | 包含的事件 |
| --- | --- |
| [`model_selection_contracts::events`](../crates/core/contracts/model-selection-contracts/src/events.rs) | 会话选模变化 |
| [`model_providers_contracts::events`](../crates/core/contracts/model-providers-contracts/src/events.rs) | 目录更新、单模型更新、目录为空、权限丢失与恢复、账号新增、移除与切换 |
| `model_access_contracts::events`（CodeAgentContracts 仓库的 `crates/model-access-contracts/src/events.rs`） | 重试、请求失败、流式降级、调用结果、排队状态和思考设置变化 |

例如，订阅会话选模变化时引入 `model_selection_contracts::events::SessionModelChangedEvent`。用 Cordis 的 `Listener::<事件类型>::sync` 订阅。会话 ID 和工作区分别读取 `event.session_id` 和 `event.workspace`，模型 ID 等业务字段读取 `event.properties`。同一次模型调用的重试、流式降级、请求失败和调用结果共享 `model_request_id`。工作区订阅读取 `type` 和 `properties`，全局订阅读取 `payload.type` 和 `payload.properties`。同一会话 ID 重新绑定后，旧调用的延迟事件不会投递给新绑定。

| 进程内事件 | 发布时机 | 客户端事件 |
| --- | --- | --- |
| `model-selection/session.model_changed` | 会话选模保存成功且发生变化 | 仅进程内 |
| `cac-llm/catalog.updated` | 部署目录整体变化、默认路由变化或显式强制刷新成功 | `providers.refreshed` |
| `cac-llm/catalog.model_updated` | 部署目录中只有一个可见模型增删或能力变化，与全量刷新共用版本号 | `catalog.model.updated` |
| `cac-llm/session.model_permission_lost` | 会话选中模型不在目录，或请求最终收到 401、403 | `model.permission.lost` |
| `cac-llm/session.model_permission_restored` | 同一模型重新可选，或此前被拒的模型调用成功 | `model.permission.restored` |
| `cac-llm/catalog.empty` | 准备会话请求时发现目录获取失败且无可用路由 | `model.catalog.empty` |
| `cac-llm/session.retry_scheduled` | 确认重试后、等待前 | `session.error`，`retry=true`、`final=false` |
| `cac-llm/retry.streaming_fallback` | 内置协议请求流式输出，网关返回整包 JSON，改用非流式解码同一响应 | `streaming.fallback` |
| `cac-llm/session.request_failed` | 运行失败且最后一个错误属于当前轮次的模型请求，取消时不发 | 由 `agent.completed` 统一推送一次 `session.error`，`final=true` |
| `cac-llm/session.model_result_ready` | 主调用得到一次最终回复或公开错误 | 无头模式或启用 `emitSdkMessage` 时推送 `sdk.message` |

### 公开事件与 SDK 字段

[cac-llm 的公开事件注册](../crates/core/plugins/model-management/cac-llm/src/plugin/public_events.rs)随推理运行时激活。两条部署目录通知通过全局订阅发送，六条会话通知共用会话、工作区和代次检查。个人或工作区的私有目录变化只在进程内通知。

- 收到 `providers.refreshed` 时，客户端用 `GET /api/v2/config/providers` 读取自己可见的目录。事件属性为 `{}`。不要在回读时加 `refresh=true`，否则会再次触发刷新通知。
- 收到 `catalog.model.updated` 时，按 `revision` 判断版本，用 `model.providerID` 和 `model.id` 定位模型。`model.enabled=false` 表示该条目已移除。`model.limit` 只包含已知的上下文、输入和输出上限。需要完整目录时重新查询。

`cac-llm` 根据启动方式和 `emitSdkMessage` 决定是否将本次调用结果写入公开事件日志。写入前筛除思考块和上游错误原文。未绑定的会话不回退到全局广播。

[SDK 模型事件转换](../crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/sdk_event_adapter/conversions/model.rs)在输出时构造 `core_wire::events` 的各个 Properties 类型，再交给通用 SSE 编码器。只有 `kind = model_retry_scheduled` 的 `session.error` 进入重试转换，其他领域的错误和历史记录保持原有输出。

SDK 从事件外层读取会话 ID。`model.permission.lost`、`model.permission.restored` 和 `model.catalog.empty` 按约定输出 `session_id`。`session.error`、`streaming.fallback` 和 `sdk.message` 的顶层属性沿用 `sessionID`。工作区订阅和全局订阅使用相同的属性结构。

### 接入账号、思考开关与排队通知

以下五个事件仅在进程内发布。调用方通过服务契约或模型流报告业务事实。

- 账号写入方在持久化和激活都成功后调用 `ProviderAccountNotifications` 服务，传入 Provider ID 和变更前后的 `ProviderAccounts`。模型插件对比绑定和生效账号，发布 `model-custom/account.added`、`model-custom/account.removed`、`model-custom/account.switched`。仅用稳定账号 ID 和可选的认证版本，禁止传入密钥。同账号更新密钥不触发切换。
- 会话配置写入方保存成功后调用 `ThinkingNotifications` 服务，传入会话 ID、保存前后的开关值。值变化才发布 `cac-llm/settings.thinking_changed`。单次请求的思考参数不触发通知。两个服务的调用示例见 [插件接入测试](../crates/core/plugins/model-management/model-custom/tests/plugin.rs)。
- 企业适配器在主会话模型流中返回 `Chunk::Extension`，`kind` 为 `queue.status_changed`，`payload` 示例为 `{"queueCount":3,"estimatedWaitSeconds":20}`。首次或数值变化时发布 `cac-llm-enterprise/queue.status_changed`。独立队列驱动也可每次请求创建一个 `QueueNotifications`，收到网关状态后调用 `update`。没有会话时用 `QueueNotifications::for_workspace` 指明工作区。同一请求只使用一种上报方式。HTTP 429 不能证明已经排队。
