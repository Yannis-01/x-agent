# 模型调用接入指南

本文面向权限模式、AgentLoop 和上下文模块的开发者。以 Core 当前实现为准，契约版本见根 [Cargo.toml](../Cargo.toml)。

## 从 settings.json 接入模型

Core 默认读取 `~/.cac/settings.json`。设置 `CODEAGENT3_CONFIG_DIR` 时，读取该目录中的 `settings.json`。通过默认启动入口装配模型目录时，Core 会登记 `enterprise.providers` 中启用、协议可用且地址、主模型和凭据齐全的接入。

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

## 模型调用方式

模型目录装配完成后，Core 在 Cordis 发布 `core_runtime_services::llm::LlmRuntimeService`，服务名是 `codeagent.model.inference`。需要该入口的插件在 `Plugin::inject` 返回 `InjectSpec::none().require::<LlmRuntimeService>()`，再从插件上下文获取服务。

当前 `core-combine` 的锁文件使用 Contracts 提交 `5513217`，目录推理联调使用上面的 Core 类型。切换到独立契约仓的 `model_access_contracts::services::LlmRuntimeService` 时，Core 和 AgentLoop 须使用包含该服务的同一契约版本。

```rust
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::{CallContext, ModelRouteScope};
use core_runtime_services::llm::LlmRuntimeService;
use model_access_contracts::inference::{AdapterCall, ChunkStream};

async fn stream_model(
    context: &PluginRunContext,
    call_context: CallContext,
    routes: Option<ModelRouteScope>,
    input: AdapterCall,
) -> Result<ChunkStream, Box<dyn std::error::Error + Send + Sync>> {
    let service = context.service_snapshot::<LlmRuntimeService>()?;
    let runtime = service.bind(call_context, routes.as_ref())?;
    let prepared = runtime.prepare_call(None, Some(input.signal.clone())).await?;
    Ok(prepared.stream(input))
}
```

`CallContext` 由可信宿主认证并授权，`turn_id` 须留空。工作区调用须传入与调用主体和工作区一致的 `ModelRouteScope`。已接纳的正式 Turn 由调度器提供绑定本轮模型的 `LlmRuntimeApi`。

拿到 `LlmRuntimeApi` 后，调用方先通过 `prepare_call` 绑定模型，再将 `AdapterCall` 交给 `PreparedCall`。

| 调用方式 | 返回内容 | 使用场景 |
| --- | --- | --- |
| `PreparedCall::complete(AdapterCall).await` | 聚合的终态或失败 | 权限模式的辅助判断等一次性推理 |
| `PreparedCall::stream(AdapterCall)` | 逐块读取增量与 `Finish` 终态 | 目录模式下正式 Turn 的 AgentLoop 等流式用例 |

每个 `PreparedCall` 只有一次分发资格。`complete` 内部消费同一条流直到收到 `Finish`。上下文模块通过 `model_context_window` 读取实际模型、总窗口和已声明的输入、输出上限。

消费流时按 `block_index` 归集 `TextDelta` 和 `BlockCompleted`。调用结算读取 `Finish` 中的最终用量，失败终态也可能携带已知用量。

### 参数与返回值

| 方法 | 参数 | 返回值 |
| --- | --- | --- |
| `prepare_call(options, signal).await` | `options` 可指定 `target` 和控制项覆盖。省略时使用当前作用域的默认值。`signal` 是可选的附加取消令牌 | `Ok(PreparedCall)` 携带已绑定的模型信息和重试提示。`Err(CoreError)` 表示准备失败。此步完成选模和绑定 |
| `prepared.stream(input)` | `input` 是本次实际发送的 `AdapterCall` | `ChunkStream` 按需返回增量及唯一的 `Finish(Result<ModelReply, CallFailure>)`。开始轮询时才尝试分发，流在终态后结束 |
| `prepared.complete(input).await` | 与 `stream` 相同的 `AdapterCall` | `Ok(ModelReply)` 携带完整内容、停止原因及用量。`Err(CallFailure)` 携带失败类别和已知用量。仅返回终态 |

`ModelTargetOptions.route` 是接入 ID，对应 `ModelRef.provider_id`。例如两个接入都注册了 `org/model`，传 `route: Some("gateway-a".into())` 搭配 `model_id: Some("org/model".into())` 即选中 `gateway-a` 下的模型。目录调用仅传 `model_id` 时，该 ID 须在可见接入中唯一。仅传 `route` 时，它须匹配当前模型的接入。已绑定的正式 Turn 使用本轮模型，`target` 留 `None`。

`PrepareCallOptions.controls` 可整体省略。需要覆盖控制项时，从 `CallControls::default()` 开始赋值。`enable_prompt_caching` 和 `skip_cache_write` 默认均为 `false`，`tool_choice` 默认是 `None`，调用方只设置需要的控制项。

`AdapterCall` 由调用方提供下列字段。系统提示和工具列表可为空，可选对象可用 `None`。

| 字段 | 用途 |
| --- | --- |
| `messages` / `system` | 有序会话消息与独立系统提示 |
| `tools` | 本次调用提供的工具定义。当前 Core 文本兼容层要求空列表 |
| `params` / `metadata` | 本次生成参数和宿主元数据。`metadata.input_token_count` 仅填投影后的可信精确计数 |
| `purpose` | 调用用途，例如 `Primary`、`Auxiliary` 或 `Probe`，运行时据此应用调用策略 |
| `budget` / `task_budget` | `budget` 是本次调用的绝对截止时间和含首发的最大尝试次数。`task_budget` 表达上游任务预算，当前 Core 文本兼容层使用 `None` |
| `signal` | 本次请求的必填取消令牌。它与宿主令牌及准备时提供的附加令牌共同生效 |

## 权限模式旁路

用例是权限模式需要模型协助分类或解释，最终权限判定仍由权限策略完成。当前 Core 提供通用进程内入口。权限模式的调用方需要由宿主接入，现有 [Probe](../crates/core/bootstrap/src/model_probe.rs) 可作为生产调用示例。

1. 由可信宿主先认证主体并授权这次辅助推理，再调用 [`LocalService::model_inference`](../crates/core/bootstrap/src/service.rs)。宿主提供 `CallContext` 和已验证的 `ModelRouteScope`。工作区、主体必须相符。此入口遇到带 `turn_id` 的上下文、作用域不匹配或目录未装配时返回 `None`。需要关联到某轮的旁路任务，由宿主另建具有独立授权、截止时间和取消信号的辅助上下文。
2. 优先用 `route` 指定获准的接入 ID，并用 `model_id` 指定完整模型 ID。`target` 为 `None` 时沿用当前会话模型，无会话时使用个人及部署默认链。
3. 用 `CallPurpose::Auxiliary` 表示通用辅助调用，同时设单次预算和宿主截止时间。当前实现将非主流程限制为单次发送。`AutoClassifier` 额外收紧到 8 秒，权限模块仍需自行完成授权。
4. 将回复当作辅助判断的输入。模型失败或超时按权限模块既有策略处理，模型回复本身不能产生授权或替代审批。

下面的调用从宿主已经给出的 `LlmRuntimeApi` 句柄开始。传入的取消令牌来自该辅助任务，`deadline` 是它的绝对截止时间。

```rust
use core_contracts::CancellationToken;
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallBudget, CallFailure, CallParams, CallPurpose,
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
    let prepared = runtime
        .prepare_call(
            Some(PrepareCallOptions { target: Some(target), controls: None }),
            Some(signal.clone()),
        )
        .await
        .map_err(AuxiliaryError::Prepare)?;

    let mut params = CallParams::default();
    params.max_tokens = Some(64);

    prepared
        .complete(AdapterCall {
            messages: vec![AdapterMessage {
                role: Role::User,
                content: MessageContent::Text(input),
            }],
            system: vec![],
            tools: vec![],
            params,
            metadata: Default::default(),
            purpose: CallPurpose::Auxiliary,
            budget: Some(CallBudget { max_attempts: NonZeroU32::MIN, deadline }),
            task_budget: None,
            signal,
        })
        .await
        .map_err(AuxiliaryError::Call)
}
```

当前兼容入口接受文本消息。非空 `tools` 和 `Some(task_budget)` 会在发网前返回校验失败。只有宿主掌握投影后请求的精确 token 数时，才填 `metadata.input_token_count`。窗口压力估算留给上下文模块。

## AgentLoop 主流程

`core-combine` 的内置 V2 Loop 通过 `codeagent.agent-runtime.llm` 读取宿主显式提供的模型。需要接入 `settings.json` 模型目录的插件按上文注入 `core_runtime_services::llm::LlmRuntimeService`，并使用可信调用上下文绑定模型。

目录模式下，调度器读取该 Turn 已接纳的模型和 Provider 配置身份，在派发前复核绑定，并向 AgentLoop 提供绑定本轮 Provider 的模型运行时。路由退休、配置身份变化或绑定缺失时，派发链返回对应错误。

1. AgentLoop 用本轮消息、剩余 token、剩余费用和宿主提供的 `CallContext` 做本地预检。预检通过后，记录这一步的预算，再创建受本次调用的截止时间和取消信号约束的上下文。
2. AgentLoop 将请求转换成 `CallPurpose::Primary` 的 `AdapterCall`，直接调用 `runtime.prepare_call(None, Some(input.signal.clone())).await`，然后调用 `prepared.stream(input)`。此处的 `None` 表示使用运行时已经绑定的本轮模型。
3. AgentLoop 逐块读取流，将 `TextDelta` 转给宿主，收到 `Finish` 后取得内核动作或失败。成功和失败中已有的可信用量均按终态记账。成功终态里的工具动作交给工具权限检查。

按[目录路由绑定](../crates/core/bootstrap/src/scheduler/dispatch/catalog.rs)、[AgentLoop 的 `model_step`](../crates/core/plugins/execution-and-scheduling/agent-runtime/src/v1/agent_loop/execution.rs)、[运行时的 `prepare_call`](../crates/core/plugins/model-management/cac-llm/src/inference.rs)和[失败用量回归](../crates/core/plugins/model-management/cac-llm/tests/unit/inference.rs)阅读源码。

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

- **接纳前或独立辅助任务**。宿主可用已授权的进程内句柄查询。传 `None` 查询当前模型；指定目标时同时提供接入与完整模型 ID。返回的 `window.model` 可作为随后准备调用的显式目标。
- **已接纳的 Turn**。宿主用本轮已绑定的运行时调用 `model_context_window(None)`，再把返回的窗口传给需要容量的上下文模块。查询沿用这轮已复核的 Provider 绑定。`LocalService::model_inference` 面向独立进程内用例，正式 Turn 的运行时由调度器装配。
- **目录没有有效窗口**。查询返回 `CoreError::Unavailable`。调用方应区分明确容量与估算，不把缺值当成某个模型家族的已声明容量。

实现见[窗口查询](../crates/core/plugins/model-management/cac-llm/src/inference.rs)和[配置窗口回归](../crates/core/plugins/model-management/model-custom/tests/settings_window.rs)。
