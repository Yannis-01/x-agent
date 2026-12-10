# Design

## Context

本 change 是 AgentKernel 从现有 agent-runtime 抽核迁移的首个不变量增量，不是完整微内核落地。初始代码基线为 AgentCore `master@43029eb2a3aee02d2633497c5fd523007f78c72b`，交付前已合入 `master@16f4530e`；权威架构为 AgentDesign `master@b30f21baf5e6434b36427666bac88c89de2f9482` 的《Agent 微内核（0号插件）架构设计说明书》V0.4，原文见 [架构说明](https://gitcode.com/rit-cac/AgentDesign/blob/b30f21baf5e6434b36427666bac88c89de2f9482/arch_spec/Agent%E5%BE%AE%E5%86%85%E6%A0%B8%EF%BC%880%E5%8F%B7%E6%8F%92%E4%BB%B6%EF%BC%89%E6%9E%B6%E6%9E%84%E8%AE%BE%E8%AE%A1%E8%AF%B4%E6%98%8E%E4%B9%A6.md)。

现状代码 `session_append_invoke.rs` 把 `expected_revision` 固定为 `None`；`tool_execution_invoke.rs` 在调用已经交给工具运行时后因取消丢弃 future 并返回 `Cancelled`；`context_assembly_invoke.rs::remove_incomplete_tools` 会删除未配对调用。现有契约已经提供 `MessageView.revision`、条件追加和 `ToolResult::OutcomeUnknown`，所以本 change 只改使用方式，不修改契约仓。

### 横切约定

策略: 翻译→重构
参考源: `../AgentDesign/arch_spec/Agent微内核（0号插件）架构设计说明书.md:156-184`（§5 核心不变量、§6 事件支撑）与 `:237-251`（§10.2 迁移、§10.4 回滚）

- 以架构不变量 2、3、4 为本批边界：条件提交保护会话事实；已发起副作用无回执时必须可观察为未知；不得为继续模型请求而抹除调用。
- 沿用当前插件、Service、事件、消息和工具结果契约；公开名称不在本批迁移。
- 所有外部写入失败均向上返回；不新增自动重试，不以 `None`、`Cancelled` 或空消息列表降级。
- 生产代码遵守仓内 Rust 编码契约；测试放在现有 `tests/` 布局，不新增三方依赖。

### 知识路由

tags: []
routed_skills: []

当前会话未提供 `rb-knowledge-routing` 与 `rust-*` 技能，无法执行路由；本批不新增依赖，PB-A 无依赖选型需求。现有源码与契约仓库作为 PB-C 的可用替代依据。

## Goals / Non-Goals

**Goals:**

- 让每次 loop 会话追加都携带基于当前视图的条件修订，并把竞争失败暴露给现有运行报告。
- 区分“未开始而取消”与“已经发起但结果未知”，同时保留取消和结果同时就绪时的真实回执。
- 将历史未闭合调用转为模型可见的显式未知结果，保持调用与结果的消息邻接关系。

**Non-Goals:**

- 不完成 RunStore、fencing_token、审批持久化、事件 journal 或六条不变量的全部实现。
- 不把 crate/plugin/service 更名为 `agent-kernel`/`agent_kernel`，不调整 L2 目录与依赖纯净性。
- 不实现工具回执查询、幂等键恢复或跨进程崩溃恢复；`OutcomeUnknown` 只是如实结算，不等于已恢复。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/session_append_invoke.rs` | 所有会话追加采用读当前修订后条件写入 | `../AgentDesign/arch_spec/Agent微内核（0号插件）架构设计说明书.md:156-162`；`CodeAgentContracts/crates/context-management-contracts/src/session/session/api.rs:198-222` | 1 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/tool_execution_invoke.rs` | 在工具批次边界区分未开始取消与在途未知 | `../AgentDesign/arch_spec/Agent微内核（0号插件）架构设计说明书.md:157-163` | 1 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/loop_runtime/context_assembly_invoke.rs` | 保留未闭合调用并插入显式未知结果 | `../AgentDesign/arch_spec/Agent微内核（0号插件）架构设计说明书.md:159-163` | 1 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/envelope.rs` | 移除同类型毫秒值的冗余转换以解除 Clippy 阻断 | `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/envelope.rs::unix_ms_now` | 1 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/runtime/inheritance.rs` | 移除自动解引用场景中的显式解引用 | `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/runtime/inheritance.rs::InheritanceIndex::build` | 1 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/runtime/registry.rs` | 将单分支 match 等价改为 if let | `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/runtime/registry.rs::acquire_instance` | 1 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/support/session_recorder.rs` | 用真实修订状态验证条件写入并注入竞争 | `specs/agent-kernel-invariants/spec.md::会话事实使用条件提交` | 1 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/new_events.rs` | 删除未使用的 trait 导入以解除 Clippy 阻断 | `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/new_events.rs:9-14` | 1 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/tool_execution_invoke.rs` | 覆盖在途、未开始及结果竞态 | `specs/agent-kernel-invariants/spec.md::工具副作用未知终态` | 1 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/unit/v2/loop_runtime/context_assembly_invoke.rs` | 覆盖多个未闭合调用、重复 ID 与无效结果边界 | `specs/agent-kernel-invariants/spec.md::未闭合调用保留未知结果` | 1 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_tool_batch.rs` | 通过公开 Loop 验证在途中止返回未知 | `specs/agent-kernel-invariants/spec.md::工具副作用未知终态` | 1 |
| `crates/core/plugins/execution-and-scheduling/agent-runtime/tests/loop_session_append.rs` | 通过公开 Loop API 验证修订与上下文行为 | `specs/agent-kernel-invariants/spec.md::会话事实使用条件提交`、`::未闭合调用保留未知结果` | 1 |

### D1-1. 会话追加采用“读取当前修订 + 条件追加”

在 `append_message` 的唯一服务调用闭包内先调用 `get_session_messages(session_id, None)`，取得 `MessageView.revision`，再把它的值作为 `expected_revision=Some(revision)` 传给 `append_message`。读取失败直接返回错误；存储在追加时发现修订已变则返回既有 `StaleRevision`，当前写入失败并进入现有 Loop 错误路径。

选择这一方案是因为所有用户输入、模型块、工具结果和中止说明已经汇聚到该 helper，修改一处即可消除无条件写入。读取与条件写入不是跨操作的锁；真正的原子性由存储检查 `expected_revision` 提供。竞争后不在 loop 内重读重试，避免把外部更新覆盖为“最后写入者获胜”。备选方案是由 LoopContext 缓存修订，但它需要跨多个流式调用点同步且仍须处理外部写入，因此不采用。

### D1-2. 取消结果由是否已发起决定

`invoke_or_cancel` 入口已取消时仍返回 `Cancelled`，因为 `invoke` 尚未调用。已经进入 `tokio::select!` 后，取消分支改为 `OutcomeUnknown`：此时 `BatchRuntime::invoke` 已执行，工具运行时可能已产生副作用。使用 `biased` 并先轮询结果分支的现有顺序保持不变，因此真实结果与取消同时就绪时仍返回真实结果。

不尝试在取消后重新调用工具、查询不存在的回执接口或等待被丢弃的 future。备选方案“继续等待真实结果”会破坏取消的及时性；统一记 `Cancelled` 则违反架构的副作用未知要求。

### D1-3. 未闭合调用转为邻接的显式未知结果

将 `remove_incomplete_tools` 改为 `close_incomplete_tools`，分两步处理：

1. 按原算法扫描消息与内容块，收集按既有邻接规则已经配对的 `ToolResult` ID，同时记录有效结果的 `(message_index, block_index)`；没有前置调用的结果和乱序结果不属于有效回执。
2. 顺序重建消息：保留每个 `ToolUse`，仅保留位置被第一轮登记为有效的 `ToolResult`（不能只按 ID 判断，否则早期乱序结果会被后续有效结果误留），其余非工具内容原样保留；对当前消息内每个未配对且尚未补过结果的调用，紧接该消息插入一条 `Role::User` 消息，其中每个 `ContentBlock::ToolResult` 的 `content` 为 `Some(MessageContent::Text("tool outcome unknown"))`、`is_error=Some(true)`、`cache_control=None`。

同一 `ToolUse` 不再被删除，未知结果也不追加到新的用户提示之后。已有有效结果时不生成替代结果。此方案复用模型契约已有表达，不修改会话存储；它只恢复“事实未知”的可观察性，不授权 loop 自动重放工具。

### D1-4. 测试替身执行真实修订检查

`RecordingSessions` 增加独立修订计数和实际收到的 expected revision 记录。`get_session_messages` 返回当前修订；`append_message` 检查 expected 与当前值，不匹配时返回既有 `StaleRevision`。测试可安排“读取后、追加前”外部修订前进，以证明 loop 不会无条件覆盖。

该替身仍走公开 `SessionService` 与 Cordis 调用链，不用 mock 掉被测的 `append_message` helper。工具取消测试沿用 `ScriptedRuntime`，利用真实 future 释放记录证明在途调用确实已开始且被取消释放。

### D1-5. 门禁阻断只做等价清理

当前 master 的同 crate 源码在 Rust 1.100.1 Clippy `-D warnings` 下已有四处独立 lint。为使命门禁真实通过，本批仅移除 `u128 -> u128` 的冗余转换、自动解引用处的冗余 `*`，并把无其他分支的 `match` 改为 `if let`，删除未使用的 trait 导入。不调整任何值、分支顺序或副作用；由全量 agent-runtime 回归验证等价性，不新增 allow。

## Risks / Trade-offs

- [读取当前视图会增加每次追加的一次同步读取] → 读取发生在既有服务调用内，不新增网络或存储实现；本批优先满足条件提交，性能影响由聚焦回归和后续基准观察。
- [显式未知结果可能让模型自行选择再次调用] → 结果明确 `is_error=true` 且文本为未知；loop 不自动重试或重放，后续幂等键与回执查询属于独立迁移任务。
- [历史中的重复 call ID 无法表达两个独立副作用] → 不为重复 ID 伪造多份结果；未知结果最多补一次，测试覆盖该边界，后续由协议校验处理重复 ID。
- [会话历史存在孤儿或乱序结果] → 继续忽略无效结果，并将可定位的未闭合调用标为未知，避免把无回执记录误当成功。

## Migration Plan

本批直接替换 v2 loop 的内部行为，公开协议与存储格式不变，无需数据迁移。若出现回归，回滚本 change 的提交即可恢复旧行为；不得通过把 expected revision 改回 `None` 或在取消分支恢复 `Cancelled` 来“修复”测试。后续更名、RunStore 和恢复迁移应另开 change，并继续保留本批测试作为反作弊回归。

## Test Design

### 测试策略

- 单元测试: 在 `tests/unit/v2/loop_runtime/tool_execution_invoke.rs` 验证工具批次状态，在 `context_assembly_invoke.rs` 验证历史边界；通过 `src` 内仅有 `#[cfg(test)] #[path]` 入口接入，不新增生产测试钩子。
- 集成测试: 在既有 `tests/loop_session_append.rs` 中经 `LoopFactory::create`/`LoopHandle::run` 和真实 Cordis 服务引用验证公开行为；`RecordingSessions` 只替代外部存储。

### Spec → Test 映射

| 行为 | 前置 | Test Function | Type | 期望值 |
|------|------|---------------|------|--------|
| 连续追加带当前预期修订 | 新会话修订为 0；模型回复含 thinking 与两个 text 块 | `fn sdv_session_appends_use_expected_revisions()` | sdv | 四次追加的 expected revision 字面值依次为 `[Some(0),Some(1),Some(2),Some(3)]`；运行完成 `[../AgentDesign/arch_spec/Agent微内核（0号插件）架构设计说明书.md:158-162]` |
| 读取后发生修订竞争 | 初次读取返回 0，返回后外部修订前进为 1 | `fn sdv_stale_revision_fails_closed()` | sdv | 第一次追加收到 `Some(0)` 并被 `StaleRevision` 拒绝；运行失败且无 loop 消息追加 `[../AgentDesign/arch_spec/Agent微内核（0号插件）架构设计说明书.md:158-162]` |
| 并行在途调用被取消 | 调用 a 已进入 invoke 并挂起，b/c 尚未开始 | `fn ut_cancellation_stops_waiting_for_a_running_parallel_call()` | ut（内部） | 结果为 `[OutcomeUnknown,Cancelled,Cancelled]`，仅 a 被释放 `[../AgentDesign/arch_spec/Agent微内核（0号插件）架构设计说明书.md:159-163]` |
| 公开 Loop 的在途中止 | 独占调用 a 已进入真实服务适配的 invoke，运行中止且工具不返回 | `fn sdv_abort_does_not_wait_for_a_running_call()` | sdv | 运行在 1 秒内以 Interrupted 结束，a 的公开结果为 `OutcomeUnknown` `[../AgentDesign/arch_spec/Agent微内核（0号插件）架构设计说明书.md:159-163]` |
| 串行在途调用被取消 | 独占调用 a 已进入 invoke 并挂起 | `fn ut_cancellation_stops_waiting_for_a_running_sequential_call()` | ut（内部） | 结果为 `[OutcomeUnknown,Cancelled,Cancelled]`，b/c 未准备 `[../AgentDesign/arch_spec/Agent微内核（0号插件）架构设计说明书.md:159-163]` |
| 结果与取消同时就绪 | a 在 invoke 内取消令牌后立即返回 `done:a` | `fn ut_a_result_ready_together_with_the_cancel_keeps_the_real_result()` | ut（内部） | a 保留 `Completed("done:a")`，b/c 为 `Cancelled` `[../AgentDesign/arch_spec/Agent微内核（0号插件）架构设计说明书.md:159-163]` |
| 历史调用缺少结果 | 历史只有 Assistant/ToolUse(old)，随后是新用户提示 | `fn sdv_an_unanswered_tool_call_is_closed_as_outcome_unknown()` | sdv | 请求依次含 ToolUse(old)、邻接的 User/ToolResult(old)，文本为 `tool outcome unknown` 且 `is_error=Some(true)` `[../AgentDesign/arch_spec/Agent微内核（0号插件）架构设计说明书.md:159-163]` |
| 完整工具交换 | 历史含 ToolUse(old) 与有效 ToolResult(old) | `fn a_completed_tool_exchange_survives_context_assembly()` | sdv | 原调用与结果均保留，不新增未知结果 `[../AgentDesign/arch_spec/Agent微内核（0号插件）架构设计说明书.md:159-163]` |
| 多个未闭合调用与无效结果 | 同一 Assistant 消息含 a/b；另有孤儿结果及重复调用 ID | `fn ut_close_incomplete_tools_preserves_order_and_boundaries()` | ut（内部） | a/b 各有一个邻接未知结果；孤儿结果被忽略；重复 ID 最多一个未知结果；早期乱序结果即使后续有有效结果也不保留；其他内容不丢失 `[../AgentDesign/arch_spec/Agent微内核（0号插件）架构设计说明书.md:159-163]` |

## Review Focus

1. **调用 a 的 future 已首次轮询后取消，与尚未调用 invoke 的 b/c 混合**：a SHALL 为 `OutcomeUnknown`，b/c SHALL 为 `Cancelled`；由 `ut_cancellation_stops_waiting_for_a_running_parallel_call` 与串行对应测试覆盖。
2. **工具结果与取消在同一个轮询点同时就绪**：真实结果 SHALL 优先，不得改成未知；由 `ut_a_result_ready_together_with_the_cancel_keeps_the_real_result` 覆盖。
3. **读取修订 0 后外部写入使其变为 1**：追加 SHALL 被 `StaleRevision` 拒绝，不得二次读取后覆盖；由 `sdv_stale_revision_fails_closed` 覆盖。
4. **多个未闭合调用、孤儿结果、乱序结果和重复 call ID**：有效历史 SHALL 保留，未知结果 SHALL 邻接且不重复补同一 ID；由 `ut_close_incomplete_tools_preserves_order_and_boundaries` 与公开未闭合调用测试覆盖。
5. **已有完整 ToolUse/ToolResult 交换**：不得额外插入未知结果或改变有效结果文本；由 `a_completed_tool_exchange_survives_context_assembly` 覆盖并增加无未知结果断言。
