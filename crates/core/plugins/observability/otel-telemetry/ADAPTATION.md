# Agent 执行事件适配指南

适用于 Agent 运行时、模型、工具和权限模块维护者。以下发布点按 Core `949ffddc` 核对。模块只发布业务事实，插件负责匹配起止、构造调用树和导出。不要依赖本插件、导入 OTel 类型、生成 Span ID、读取遥测配置或为遥测重复派发通知。

## 各模块需要做什么

| 负责方 | 现有能力 | 需要适配的场景 |
|---|---|---|
| Agent 运行时 | 每次 Run 独立建链，内部多轮 Turn 共用一条 Trace | 要把子代理首次运行挂到父代理下，按下节补充身份标签 |
| 模型 | 运行时已有每次回复尝试的起止通知 | 需要首包前耗时或单次请求用量时，需另行约定请求级事实 |
| 工具 | 运行时已有工具调用起止通知 | 需要观测准备阶段、执行前拒绝或取消时，需明确准备与实际执行边界 |
| 权限审批 | 已有逐条询问和终态通知 | 工具触发的询问若缺失关联，先核对原始会话、调用和请求标识 |

已有模型、工具、审批链路无需再次埋点。新增事实应先在所属契约中明确含义和兼容策略，再由插件维护方更新[事件监听器](src/plugin/events.rs)和[关联规则](src/trace.rs)。未知字段不会自动导出。

导出时由插件在 [OTLP 编码层](src/wire.rs) 设置 `gen_ai.operation.name`。`agent.run`、`model.reply` 和 `tool.call` 分别使用 `invoke_agent`、`chat` 和 `execute_tool`。发布方无需把这些值加到事件中。端点、认证头与回执处理均由插件负责，部署配置见 [README](README.md)。

## 运行时如何提供父子身份

当前上游发布的 `LoopStart` 没有身份标签。子代理使用自身会话和独立 Trace，仍可观察其模型、工具和审批。以下是供运行时维护方采用的可选改动，插件测试用模拟通知覆盖这一约定。

在 [LoopEngine::emit_stage](../../execution-and-scheduling/agent-runtime/src/v2/loop_runtime/engine.rs) 中保留原来的 `plugin_ctx` 检查和 `turn_id` 计算。用下列代码替换最后一条 `plugin_ctx.emit::<LoopStageEvent>(envelope(...))` 语句。沿用已有导入、事件信封和派发方式，每次阶段只发一次。

```rust
let mut event = envelope(
    LoopStageEvent::NAME,
    ctx.input.session_id.to_string(),
    LoopStageNotification {
        session_id: ctx.input.session_id.clone(),
        run_id: ctx.run_id().clone(),
        turn_id,
        stage,
    },
);
if matches!(&event.properties.stage, LoopStage::LoopStart) {
    let agent = ctx.agent_context();
    let tags = event.meta.tags.get_or_insert_with(Default::default);
    tags.insert("agent_id".into(), agent.agent_id.as_str().to_owned());
    if let Some(parent) = &agent.parent_agent_id {
        tags.insert("parent_agent_id".into(), parent.as_str().to_owned());
    }
}
let _ = plugin_ctx.emit::<LoopStageEvent>(event);
```

主代理与子代理都提供自己的 `agent_id`。仅有直接父级时才提供 `parent_agent_id`，值应与父代理的 `agent_id` 完全一致。两者来自本次运行的业务上下文，不要用显示名、角色、会话标识或 `agent_instance_id` 替代。保留原会话与 Run 标识，其他阶段无需加标签。

插件以子会话的 `AgentCreatedEvent` 为创建记录，只在其后的首次 `LoopStart` 尝试关联。此时必须恰有一个活动 Run 的代理标识与父标识匹配，且该 Run 开始不晚于子实例创建。满足时，子 Run 的父 Span 为父 Run，沿用同一 Trace 和根 `session.id`，子会话另记为 `codeagent.session.id`。父级先结束不会改变已建立的关联。缺失创建记录、父级已结束、多个候选或复用子实例再次运行时，独立建链。

**延迟派发的限制**　身份标签无法证明排队任务由哪一次 Run 派发。若任务跨 Run 后才创建实例，可能误关联到当前运行。要精确关联后台续跑、延迟创建或具体派发工具，需由调度方保存派发时的父会话、父运行及父调用标识，协同契约和插件维护方演进。当前插件不会推断派发工具或读取这组扩展字段。

## 核对现有通知

运行时通知使用 `agent_runtime_contracts::services::execution_and_scheduling::events` 中的事件类型。权限通知使用 [permission_contracts::events](../../../contracts/permission-contracts/src/events.rs)。两者均通过 Cordis 发送 `EventEnvelope`，复用契约定义的类型。表中字段默认位于 `properties`，信封字段单独标注。

| 通知类型 | 插件使用的字段和时机 |
|---|---|
| `AgentCreatedEvent` | `identity.session_id`，记录实例创建时点，供可选父子关联使用 |
| `LoopStageEvent` | 仅 `stage = LoopStage::LoopStart`。以 `session_id` 和 `run_id` 开始运行，按需读取信封 `meta.tags` |
| `AgentCompletedEvent` | `identity.session_id`、`run_id` 匹配运行，`abort_requested` 优先于 `outcome`。从 `usage` 读取 `prompt_tokens`、`completion_tokens`、`model_requests`、`tool_calls` |
| `ContextAssemblyStartedEvent`、`ContextAssemblyCompletedEvent` | `session_id`、`run_id`、`turn_id` 配对，结束取 `outcome` 类别 |
| `LlmReplyStartedEvent`、`LlmReplyCompletedEvent` | 在上述三个标识外增加 `message_id`，开始取 `model_id`、`provider_id`，结束取 `outcome` 类别 |
| `ToolCallStartedEvent`、`ToolCallCompletedEvent` | `session_id`、`run_id`、`turn_id`、`call_id` 配对，开始取 `tool`，结束按 `result` 变体及完成结果的 `is_error` 判定状态 |
| `PermissionRequestAsked`、`PermissionRequestResolved` | 使用信封的 `session_id`。询问时以 `call_id` 定位工具，按 `request_id` 配对，结束读取 `outcome` 的批准、拒绝、到期或取消 |

- [模型回复发布点](../../execution-and-scheduling/agent-runtime/src/v2/loop_runtime/reply_events_invoke.rs)在响应开始标记或首个内容块到达后发布开始通知。此前即失败的尝试可能没有回复事件。保留重试间独立的消息标识，放弃尝试用 `Abandoned` 结束。回复时长不覆盖完整请求耗时，Run 合计不能分摊到各次回复。
- [工具调用发布点](../../execution-and-scheduling/agent-runtime/src/v2/loop_runtime/tool_execution_invoke.rs)依赖模型回复中的工具块位置。准备期已有终态或执行前取消时，可能只有结束通知。没有开始记录就不生成该操作的 Span。并发调用要有不同的调用标识，结束顺序可不同。
- [审批发布点](../../agent-permissions-and-security/permission-approval/src/permission_approval/publish_permission_events.rs)从请求展示信息的 `tool_call.callID` 或 `call_id` 取调用标识。使用实际触发工具的会话和调用标识。询问时该会话只能有一个活动 Run，且其中恰有一个匹配的活动工具。结束时也需能唯一确定 Run。缺失或歧义会跳过对应通知。不要用 Agent 整体的等待与恢复通知替代逐条审批。

## 数据与故障边界

标识和名称仅允许 1 至 256 字节的 ASCII 字母、数字及 `_-.:/`，不得以斜杠开头或包含 `..`、`:/`。必要标识不合法会跳过通知，可选名称不合法只会省略该属性。格式校验无法识别所有秘密。不得把密钥、用户正文、路径、URL、模型内容、工具参数和输出、审批规则或错误正文塞进标识、名称、标签及诊断日志。

发布方保持原有执行和失败语义，勿等待导出、重发业务操作或因监听器缺席而失败。插件限量入队。Run 结算时，仍未配对的活动操作标为 `unknown`。卸载或闲置回收时，未结束的 Run 和操作也按 `unknown` 尝试收尾，时长截至回收时刻，不补造用量。等待审批的 Run 可闲置 25 小时，其他 Run 为 30 分钟。回收、过载和退出超时都可能造成数据缺失。

## 验证改动

在仓库根目录运行以下测试。常规插件测试使用模拟通知和本机接收器，不验证真实运行时是否已发布标签。

```sh
cargo test --locked -p codeagent-plugin-agent-runtime --test loop_plugin_ctx --test loop_part_events --test permission_wait
cargo test --locked -p codeagent-plugin-otel-telemetry
```

发布方适配后应在自己的测试中监听真实 `LoopStageEvent`，断言每个 Run 只发一次 `LoopStart`，主代理只有自身身份，子代理携带直接父级，其他阶段和原有信封字段保持不变。测试无需导入遥测插件。

接入测试用 OTLP/HTTP 接收端后，在同一会话连续执行两次输入，并在首次运行中同时创建两个子代理。确认两次顶层 Run 使用不同 Trace ID。具备标签且满足关联条件时，两个子代理并列挂在首次 Run 下。缺标签、父级已结束或身份冲突时，应看到独立 Trace。另测两个并发工具按相反顺序结束审批，核对各审批只出现在所属工具下。关闭插件或令接收端不可达，业务结果应保持一致。
