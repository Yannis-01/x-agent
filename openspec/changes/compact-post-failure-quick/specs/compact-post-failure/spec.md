## Purpose

规定压缩主流程在 `pre/compact` 之后未能生成候选摘要时，如何以带失败原因的 `post/compact` 收尾，
使 `pre/compact` 与 `post/compact` 在引擎阶段的任何结局下都成对出现。

## ADDED Requirements

### Requirement: An engine-stage failure publishes `post/compact` with the failure

`pre/compact` 已发布后，压缩因压缩引擎或其依赖的服务不可用、引擎调用失败、摘要为空、超过截止时间或请求被取消而未能生成候选摘要时，主流程 SHALL 在返回失败之前发布一次 `post/compact`。该载荷的 `failure` SHALL 为导致失败的那个 `CompactError`；`candidate` SHALL 为没有摘要的空壳，其中 `messages_summarized` 为 0；`summary` 与 `summary_text` SHALL 为空串。压缩请求的返回值与既有的收尾事件（`compact/completed`、手动路径的 `compaction/ended`）SHALL 与此前一致。

#### Scenario: Engine reports an error
- **WHEN** 压缩引擎返回 `Err(CompactError::Engine("model unavailable"))`
- **THEN** 恰好发布一次 `post/compact`，`failure` 为 `Some(CompactError::Engine("model unavailable"))`，`summary` 与 `summary_text` 为空串，`candidate.messages_summarized` 为 0；请求返回 `CompactionFailure::Failed`；会话消息未被改写

#### Scenario: Request token is cancelled while the engine runs
- **WHEN** 引擎尚未返回摘要时请求令牌被取消
- **THEN** 恰好发布一次 `post/compact`，`failure` 为 `Some(CompactError::Aborted)`；请求返回 `CompactionFailure::Aborted`；会话消息未被改写

#### Scenario: Deadline passes while the engine runs
- **WHEN** 引擎尚未返回摘要时请求的截止时间已到
- **THEN** 恰好发布一次 `post/compact`，`failure` 为 `Some(CompactError::DeadlineExceeded)`；请求返回 `CompactionFailure::Failed`；会话消息未被改写

### Requirement: A generated candidate publishes `post/compact` without a failure

候选摘要生成后发布的 `post/compact` SHALL 保持既有内容，并以 `failure` 为 `None` 标示：`candidate` 与 `summary` 来自生成的候选结果。

#### Scenario: Engine returns a summary
- **WHEN** 压缩引擎返回摘要
- **THEN** 恰好发布一次 `post/compact`，`failure` 为 `None`，`candidate.messages_summarized` 为被压缩的消息条数，`summary` 非空

### Requirement: Decisions on a failed `post/compact` are ignored

载荷带 `failure` 时，主流程 SHALL 忽略订阅方给出的决策：`Abort` 与 `result_override` 都不改变压缩以原错误结束的结果，`result_override` SHALL NOT 被写入会话。

#### Scenario: Subscriber tries to replace a failed result
- **WHEN** 引擎返回错误，`post/compact` 的订阅方返回 `Abort` 并给出 `result_override`
- **THEN** 请求仍以原来的引擎错误返回 `CompactionFailure::Failed`；`result_override` 没有被写入会话

### Requirement: A failing failure publication does not mask the compaction error

发布带 `failure` 的 `post/compact` 时订阅方返回错误，主流程 SHALL 记录一条 warn 日志，并仍以原始的压缩错误结束请求。

#### Scenario: Subscriber fails on the failed publication
- **WHEN** 引擎返回 `CompactError::Engine("model unavailable")`，`post/compact` 的订阅方返回错误
- **THEN** 请求返回 `CompactionFailure::Failed`，其 `error` 为原始引擎错误的 Debug 文本 `Engine("model unavailable")`

### Requirement: A `pre/compact` abort publishes no `post/compact`

`pre/compact` 的决策为中止时，压缩没有进入引擎阶段，主流程 SHALL NOT 发布 `post/compact`。

#### Scenario: Hook aborts in `pre/compact`
- **WHEN** `pre/compact` 的订阅方返回 `Abort`
- **THEN** 不发布 `post/compact`；压缩引擎未被调用；请求返回 `CompactionFailure::Aborted`
