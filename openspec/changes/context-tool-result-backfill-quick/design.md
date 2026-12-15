# 未配对工具调用的请求内回填设计

## Context

`get_request_context` 是四类上下文使用方的唯一组装入口：主循环下一轮、旁路提问（`QuerySource("side_question")`）、压缩（`QuerySource("compact")`）与子代理 fork。当前顺序是：读消息视图 → 读工具 → 构造 `PreContextPayload` → 派发 `pre/context`（`Continue` / `Return` / fail-open）→ `base_request`（系统提示、静态附件、会话消息、adapter 转换、请求级消息覆盖）→ `post/context`。

本次要回答并落地的四个问题：

1. **当前 `tool_use` 怎么进入 messages？** 模型流式回复时，每个完成的内容块由 agent-runtime 的 `append_completed_block` 立即写成一条会话消息（`session_append_invoke.rs`），`ToolUse` 因此先于工具执行进入会话；工具结果在工具执行结束后由 `append_tool_results` 写入。两者之间存在真实窗口。
2. **工具执行过程中查询上下文会不会异常？** 会看到在途 `ToolUse`。不经处理时，请求里的未配对调用可能被模型提供方拒绝；但把它补成“结果丢失”又是错误事实——工具仍在执行。正确做法是用 agent-runtime 已有的 `LoopStageEvent`：`Before(ToolExecution)` 登记本轮调用，`After(ToolExecution)`/收尾清除；组装时把登记中的在途调用从本次请求里移除。子代理 fork 继承父会话时，父会话的在途调用标识通过全局集合识别，也从子会话请求里移除。
3. **回填应放在哪里？** `pre/context` 之后：订阅方改写后的 `messages` 是本次装配的权威输入；转换点之后的 `AdapterMessage` 也已按模型回复 id 合并，工具调用与结果都是单块消息，便于配对。
4. **内存回填还是落盘回填？** 必须内存回填。落盘会在真实工具结果到达后产生同一 `tool_use_id` 的重复 `ToolResult`，破坏会话事实并使后续请求非法；本设计只改本次 `Vec<AdapterMessage>`，不调用 `append_message`。

### 横切约定

策略: 自主设计

- 责任田：`context-management/session-management`；不改 agent-runtime、bootstrap 与外部契约仓。
- 生产代码不新增 `unwrap` / `expect`；数值字面量带类型后缀。
- 日志只记固定句子与结构化属性，不记消息正文、工具参数与结果内容。
- 函数不超过 100 行，单文件除注释不超过 1000 行。

## Goals / Non-Goals

**Goals:**

- `get_request_context` 对本次请求中所有没有后续有效 `ToolResult` 的 `ToolUse` 补一条 `is_error: true`、内容为 `tool result lost` 的 `ToolResult`；仍在执行的调用改为从请求里移除，不补结果。
- 回填只发生在内存中，不改变会话视图与转录；同一会话后续请求只由会话事实决定。
- 已有配对、多个未配对调用、同一标识重复等边界有确定行为。
- 覆盖主循环之外的旁路提问、压缩与子代理 fork 场景。

**Non-Goals:**

- 不修改 agent-runtime 的 `close_incomplete_tools`（保留为主循环兜底；本变更先回填后它不会重复补）。
- 不处理孤儿结果与乱序结果的丢弃（agent-runtime 现有逻辑继续负责；旁路/压缩场景维持现状）。
- 不处理压缩的区间覆盖路径（`compact` 在指定 `direction` / `message_id` 时用选中的消息整体替换 `request.messages`，属于装配后的另一条路径）。
- 不改 agent-runtime 的阶段事件与调用点；在途识别只消费现有的 `LoopStageEvent`。
- 不新增工具调用标识到事件载荷；在途标识从会话消息读取，事件只提供阶段边界。
- 不新增配置开关、事件、HTTP 字段或持久化格式。

## Decisions

| # | 决策 | 理由 |
|---|---|---|
| D1 | 位置：`base_request` 中 `adapter_messages` + `apply_message_option` 之后、构造 `RequestContext` 之前 | `pre/context` 已结束；消息已完成模型转换并应用请求级覆盖，回填看到的是最终发给模型的消息 |
| D2 | 输入：`Vec<AdapterMessage>` | 会话消息已按模型回复 id 合并，`ToolUse` / `ToolResult` 都是单块消息，插入位置语义清晰 |
| D3 | 算法：倒序识别缺失标识，再正序插入 | 倒序保证“结果必须在调用之后”的配对方向；正序插入让结果紧邻调用所在消息，满足提供方的邻接要求 |
| D4 | 内容：`MessageContent::Text("tool result lost")`、`is_error: Some(true)`、`cache_control: None` | 用户指定文案；错误标记让模型知道这是失败结果 |
| D5 | 同一标识最多补一次 | 与 agent-runtime 既有口径一致；避免重复标识产生多个结果 |
| D6 | 内存回填，不落盘 | 真实结果稍后写入；落盘会产生重复 `ToolResult` 并污染会话事实 |
| D7 | 在途调用从请求里移除，不补丢失结果 | 工具仍在执行，补“结果丢失”是错误事实；移除后请求里不残留未配对调用，模型提供方不会拒绝。识别用 `Before/After(ToolExecution)` 维护的全局调用标识；子代理继承父会话时也能匹配 |

### 算法

```
fn begin_tool_execution(session_id)          // LoopStage::Before(ToolExecution)
  ids = 会话最后一条 assistant 回复里的 ToolUse 标识
  tracker.begin(session_id, ids)

fn end_tool_execution(session_id)            // After(ToolExecution) / TurnStart / TurnEnd / LoopStart / LoopEnd
  tracker.end(session_id)

fn remove_inflight_tool_uses(messages, inflight) -> usize
  missing = missing_tool_use_ids(messages)
  remove = inflight ∩ missing
  for message in messages:
    drop ToolUse(block.id in remove)
    若 assistant 消息因此没有正文也没有工具调用，整条丢弃

fn backfill_missing_tool_results(messages: &mut Vec<AdapterMessage>) -> usize
  // 1. 倒序：统计每个调用之后可见的结果；没有结果的调用进入 missing
  let mut results: HashMap<ToolCallId, usize>
  let mut missing: HashSet<ToolCallId>
  for message in messages.iter().rev():
    for block in blocks(message).iter().rev():
      ToolResult { tool_use_id } => results[tool_use_id] += 1
      ToolUse { id } => match results.get_mut(id):
        Some(count) if *count > 0 => *count -= 1
        _ => missing.insert(id)
  // 2. 正序：在每个含未配对调用的消息之后插入一条 User 消息
  let mut synthesized: HashSet<ToolCallId>
  let mut out: Vec<AdapterMessage>
  for message in messages:
    out.push(message)
    let ids = blocks(message).filter(ToolUse in missing && synthesized.insert(id))
    if !ids.is_empty():
      out.push(User { Blocks(ids.map(|id| ToolResult {
        tool_use_id: id,
        content: Some(Text("tool result lost")),
        is_error: Some(true),
        cache_control: None,
      }))})
  *messages = out
```

非工具块不参与配对；`MessageContent::Text` 消息不参与。只统计块内容，不读会话头、来源或运行标识。
`remove_inflight_tool_uses` 先于回填执行；在途调用不会进入回填的 `missing` 集合。

## Test Design

| 场景 | 输入及字面量期望 | 测试 |
|---|---|---|
| 历史调用缺少结果 | 会话：user、assistant(ToolUse old)、user(next)；请求在 assistant 后含 User(ToolResult old, “tool result lost”, is_error true)，会话视图不变 | `missing_tool_result_is_backfilled_in_memory` |
| 已有完整交换 | assistant(ToolUse old)、tool(ToolResult old, “ok”)；请求只有原结果，文本不变、不追加 | `paired_tool_result_is_kept_verbatim` |
| 在途调用从请求里移除 | 发布 `Before(ToolExecution)` 后，会话末尾的 assistant(ToolUse running) 整条从请求移除，不产生 ToolResult；发布 `After` 后才按丢失回填 | `in_flight_tool_use_is_removed_while_tool_execution_is_active` |
| 只移除当前批次 | 请求里有更早的未配对调用与当前在途调用；只移除在途调用，较早调用仍补“tool result lost” | `only_the_current_batch_is_removed_while_tool_execution_is_active` |
| 旁路提问兜底 | 未配对工具交换在旁路请求构造时被截断；已配对交换不变 | `stripping_removes_an_unanswered_tool_call_and_partial_results` / `stripping_keeps_a_fully_paired_tool_exchange` |
| 同一消息多个未闭合调用 | assistant(ToolUse a, ToolUse b)；请求在消息后插入一条含 a、b 的 User 结果，顺序与调用一致 | `ut_multiple_calls_produce_one_ordered_result_message` |
| 相同标识最多补一次 | 两个消息含同一 id 且都没有结果；请求只补一个结果 | `ut_duplicate_missing_id_is_synthesized_once` |
| 正常多轮对话 | 真实插件栈跑两轮；请求与会话里都没有 `ToolResult`，也没有 `tool result lost` | `normal_conversation_only_contains_its_own_messages` |
| 真实工具执行 | 模型脚本先返回 `range-compress` 调用再返回文本；下一轮请求带真实 `ToolResult`，会话只有一条非错误结果，工具确实执行 | `real_tool_execution_round_trips_without_lost_results` |
| 主循环黑盒 | 未配对调用在请求中显示为 `tool result lost` | `session_compact_range_blackbox.rs` 现有用例 |

## Risks / Trade-offs

- 在途识别依赖 `LoopStageEvent` 的 `Before/After(ToolExecution)`。事件缺失（例如插件刚重启、错过阶段通知）时，在途调用会退回“结果丢失”回填；旁路提问另有一层截断兜底，主循环由 agent-runtime 兜底。工具调用标识按全局集合匹配，依赖其跨会话唯一。
- 在途调用被移除只影响本次请求转发给模型的内容，会话视图与转录不变；真实结果写入后下一次请求恢复原样。
- 回填只处理模型适配器消息；`pre/context` 的 `Return` 短路结果不补（订阅方对最终上下文负责），post 只追加附件。
- agent-runtime 与本次回填的文案不同（`tool outcome unknown` vs `tool result lost`）。主循环路径上本次回填先执行，agent-runtime 不会重复补；两者的单元测试各自独立。

## Migration Plan

1. 新增回填模块与调用点。
2. 补充请求组装测试并更新黑盒断言。
3. `cargo fmt` / `cargo check` / `cargo clippy` / 目标测试通过后提交。
4. 回滚：删除回填调用即可；没有契约、数据或配置迁移。
