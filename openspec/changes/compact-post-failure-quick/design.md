## Context

压缩主流程 `Compact::compact_and_commit`（`src/codeagent/compact/compact.rs`）在一次未被接管的压缩里
依次执行：发布 `pre/compact` 瀑布并采纳其决策，调用压缩引擎生成候选摘要，发布 `post/compact`
瀑布，提交。前两步合在 `candidate()` 里，任一步出错都以 `?` 返回，所以 `post/compact` 只有在
候选摘要生成之后才发布。

现状要点：

- `pre/compact` 之后的错误全部来自 `run_engine` 与其后的 `check_request`：压缩引擎未注册、会话或
  上下文服务不可用、取上下文视图失败、模型调用失败、摘要为空、超过截止时间、请求令牌被取消。
- `post/compact` 的载荷 `PostCompactPayload` 定义在本仓的本地契约
  `crates/core/contracts/context-management-contracts`，`candidate: CompactionResult` 必填，没有
  表达失败的字段。
- `post/compact` 的生产订阅方有两个：`hook-management`（触发 `PostCompact` hook）与
  `ecosystem-compatibility`（通知 OpenCode sidecar 的 `session/compact` After）。两者都经
  `Listener::around` 挂在瀑布上，只读取 `candidate` 的计数字段与 `raw_summary`。
- 失败的压缩已有收尾：`request_compaction` 记录 `compaction_failed` 或 `compaction_aborted`，
  发布 `compact/completed`（手动路径还有 `compaction/ended`），返回 `CompactionFailure`。

### 横切约定

- 只改上下文责任田：`session-management` 的压缩主流程与测试，以及本地契约
  `context-management-contracts` 的 `PostCompactPayload`。不改 `hook-management`、
  `ecosystem-compatibility` 与外部契约仓。
- 日志只记流程与触发：新增日志只有一条发布失败的 warn，不记提示词、摘要或模型响应。
- 注释与文档使用中文；测试放在 crate 的 `tests/` 下，是 `codeagent_compact` 的又一个子模块。
- 生产代码不使用 `unwrap`、`expect` 或可能 panic 的下标，不新增 `allow`。

## Goals / Non-Goals

**Goals**

- `pre/compact` 已发布而压缩在引擎阶段失败或被取消时，仍发布一次带失败原因的 `post/compact`。
- 成功路径的 `post/compact` 内容与行为不变，只多一个取值为 `None` 的 `failure`。
- 失败发布不改变请求的返回值，也不改变既有的收尾事件。

**Non-Goals**

- 不让 `PostCompact` hook 的 stdin JSON 或 OpenCode sidecar 通知携带失败原因。这两处在责任田外，
  由负责人后续读取 `failure` 接入。
- 不改变 `pre/compact` 被中止或出错时不发布 `post/compact` 的现状。
- 不处理压缩 future 被整体丢弃或 panic 的情况。

## Decisions

### 载荷新增 `failure` 字段，`candidate` 保持必填

`PostCompactPayload` 新增 `failure: Option<CompactError>`，候选已生成时为 `None`。订阅方以
`failure` 是否有值区分两种载荷。

备选是把 `candidate` 改成 `Option` 或引入「候选 / 失败」枚举。它能让编译器强制每个订阅方处理
失败，但会让责任田外的两个订阅方编译失败，本次不采用。

### 失败时候选是没有摘要的空壳

失败载荷的 `candidate` 由主流程按请求构造：`boundary_marker` 与成功候选使用同一个构造函数，
`summary_messages` 为空，`raw_summary` 为空，`messages_summarized` 与各 token 计数为 0，
`trigger` 取本次请求的触发来源。`summary` 与 `summary_text` 为空串。空壳不会被写入会话。

### 沿用瀑布发布，失败载荷上的决策一律忽略

失败载荷与成功载荷走同一个 `CompactPostCompactEvent` 瀑布，订阅方无需另挂事件。终位回退仍返回
`Final`。订阅方在失败载荷上给出的决策没有可作用的对象：`Abort` 对应的结局已经发生，
`result_override` 没有可替换的提交。主流程不读取决策，直接返回原始错误。

### 发布失败只记 warn，不掩盖原始错误

失败载荷的瀑布返回错误时只记一条 `post_compact_failure_publish_failed`，随后仍返回原始的
压缩错误。成功路径上瀑布出错会以 `post/compact hook failed` 结束压缩，那是因为订阅方的决策是
提交的前提；失败路径没有这个前提。

### 把引擎阶段从 `candidate()` 中拆出

`candidate()` 拆成两步，以便只对引擎阶段的错误发布：

- `pre_candidate`：发布 `pre/compact`，处理中止与 `provided_result`，返回给出的结果或 `None`。
  它的错误照旧直接返回，不发布 `post/compact`。
- `engine_candidate`：构造引擎请求、调用 `run_engine`、其后的 `check_request`。
  `compact_and_commit` 在它出错时先发布失败的 `post/compact`，再返回该错误。

被响应式路径接管的手动压缩跳过这两步，行为不变。

### 载荷构造与失败发布放在独立文件

`compact.rs` 已接近单文件行数上限。成功载荷与失败载荷的构造、失败发布放进
`src/codeagent/compact/compact/post_compact.rs`，与既有的 `publish.rs` 并列；`compact.rs` 里
成功路径的载荷字面量改为调用构造函数。

## Risks / Trade-offs

- **现有订阅方在失败载荷上读到空摘要**：`PostCompact` hook 与 sidecar 的 After 通知会在压缩失败时
  触发，摘要为空且不含原因。→ 契约文档写明以 `failure` 区分；透传失败原因由两个插件的负责人
  后续接入。
- **新增必填字段**：所有构造 `PostCompactPayload` 的位置都要补值。→ 当前只有主流程一处构造，
  由 `cargo check --workspace --all-targets --locked` 核对。
- **失败时也克隆一份消息**：失败载荷与成功载荷一样携带 `messages`。→ 与成功路径开销相同，
  只在压缩失败时发生。

## Migration

无数据或配置迁移。行为变化只有一处：`pre/compact` 已发布而压缩在引擎阶段失败或被取消时，
多发布一次带 `failure` 的 `post/compact`。

## Open Questions

- `hook-management` 与 `ecosystem-compatibility` 何时读取 `failure` 并向 hook 与 sidecar 透传失败
  原因，由各自的负责人决定。

## Test Design

测试放在 `tests/integration/codeagent_compact/post_failure.rs`，复用 `codeagent_compact` 的夹具，
用一个记录载荷字段的 `post/compact` 监听统计发布次数。

| spec 场景 | 测试 | 期望值 |
|---|---|---|
| Engine reports an error | `engine_failure_publishes_post_compact_with_the_failure` | 发布 1 次；`failure` 为 `Some(CompactError::Engine("model unavailable"))`；`summary` 与 `summary_text` 长度为 0；`candidate.messages_summarized` 为 0；返回 `Err(CompactionFailure::Failed)`；会话消息数 2 |
| Request token is cancelled while the engine runs | `cancelling_the_request_token_publishes_post_compact_as_aborted` | 发布 1 次；`failure` 为 `Some(CompactError::Aborted)`；返回 `Err(CompactionFailure::Aborted)`；会话消息数 2 |
| Deadline passes while the engine runs | `an_expired_deadline_publishes_post_compact_as_deadline_exceeded` | 发布 1 次；`failure` 为 `Some(CompactError::DeadlineExceeded)`；返回 `Err(CompactionFailure::Failed)`；会话消息数 2 |
| Engine returns a summary | `a_generated_candidate_publishes_post_compact_without_failure` | 发布 1 次；`failure` 为 `None`；`candidate.messages_summarized` 为 2；`summary` 非空 |
| Subscriber tries to replace a failed result | `decisions_on_a_failed_post_compact_are_ignored` | 返回 `Err(CompactionFailure::Failed)`；会话消息数 2，其中没有 `CompactBoundary` |
| Subscriber fails on the failed publication | `a_failing_failure_publication_does_not_mask_the_engine_error` | 返回 `Err(CompactionFailure::Failed)`，`error` 为 `Engine("model unavailable")` |
| Hook aborts in `pre/compact` | `a_pre_compact_abort_publishes_no_post_compact` | 发布 0 次；引擎调用次数 0；返回 `Err(CompactionFailure::Aborted)` |

截止时间场景用一个迟迟不返回的引擎配合 100 毫秒的请求截止时间：引擎被调用后主流程在截止时间
到达时以 `DeadlineExceeded` 结束，不等待引擎。
