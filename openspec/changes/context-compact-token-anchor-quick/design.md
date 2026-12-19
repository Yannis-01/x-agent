## 目标

让压缩/区间压缩后的上下文占用尽量复用真实 API usage，只对发生变化的消息做本地估算；补齐 `CompactionResult` 的三项 token 计数，并让 `get_last_api_usage` 能读到压缩记录的 usage。

## 设计

### 1. 首轮静态上下文开销（session-meta-usage）

`session-meta-usage` 订阅 `ContextUsageEvent`。仅在元数据尚未写入、且本轮最新有效助手 usage 之前的对话消息（User/Assistant/Tool，附件与边界不计）恰好为 1 条时，取该 prompt 切片（可含日期提醒等附件消息），用计量服务的 `estimate_messages` 计算消息估算，写入：

`static_usage = input_usage + cache_usage - estimate_messages(prompt)`

元数据键固定为 `(session-meta-usage, static_usage)`，写入后不再刷新；模型或计量服务不可用时跳过并留 debug 日志。

### 2. 替换记账（compact 与 range-compress 共用）

对一次替换 `prefix + replaced + tail` → `prefix + replacement + tail`：

- `replaced_tokens = estimate_messages(replaced)`；`summary_tokens` 优先使用摘要模型真实输出 token（compact 路径），否则用 `estimate_messages(replacement)`（range-compress 路径）。
- 摘要锚点输入 = `prefix_tokens + summary_tokens`。`prefix_tokens`：`start == 0` 用 `static_usage`（缺失时用替换前 `get_token` 减全量消息估算兜底）；前缀有锚点时用 `get_token(prefix)`，否则用 `static + estimate(prefix)`。
- 尾部有锚点且 `replaced_tokens <= estimate(tail)` 时，保留尾部锚点并记录 `usageDelta = summary_tokens - replaced_tokens`，`usageDeltaUntil` 为摘要消息创建时间；否则记录 `usageAnchorOnly`，读取时忽略摘要之后的旧助手锚点。
- 摘要锚点与修正量写入摘要消息 `head.meta`（User 消息 meta 随转录持久化；CompactBoundary 的 meta 在 codec 读回时会被丢弃，因此不放边界）。

### 3. 计量服务锚点读取

`usage_anchor` 与 `get_last_api_usage` 先找最后一条带 `usageAnchor` 的摘要消息：

- 带 `usageAnchorOnly`：直接返回摘要锚点；
- 否则从摘要之后反向寻找有效助手锚点，按 `usageDeltaUntil` 只修正创建时间不晚于摘要的旧锚点；找不到时回退摘要锚点；
- 没有摘要锚点时保持原逻辑：反向找助手锚点、遇 `CompactBoundary` 停止。

`adjust_usage` 只修正输入侧总量，输出 token 不变；无修正量时原样返回，避免破坏缓存字段。

### 4. CompactionResult 三项计数

- `pre_compact_token_count`：替换前旧视图 `get_token(input_only=true)`。
- `post_compact_token_count` / `true_post_compact_token_count`：同值，对替换后的模拟视图（写入相同 meta 的消息列表）调用 `get_token(input_only=true)`。
- 在 `post/compact` 派发前对候选结果记账；post 决策返回 `result_override` 时按替换后结果重算；`CompactionCommitted.pre_tokens` 优先使用该 `pre` 值。

### 5. 摘要模型输出 token

本地契约 `CompactSummary { text, output_tokens }` 作为 `CompactEngine::compact` 与 `CompactApi::generate_summary` 的返回类型；`RuntimeSummaryClient` 在流中读取 `Chunk::Usage`，终态 `ModelReply.usage` 优先，`CompactLlm` 在返回值里累计 pass 1 与 pass 2 输出 token。`CompactionResult.summary_output_tokens` 随结果传递（预备摘要存入 `ScopeState::Ready` 与 `PreparedHit`，响应式接管经 `generate_summary` 返回值带入），记账时 `0` 回退摘要消息本地估算；不使用进程内侧通道。

## 测试与验证

- token meter 集成测试：摘要锚点读取、尾部锚点按旧时间修正、新回复不叠加旧修正、`usageAnchorOnly` 忽略尾部锚点。
- replacement 单元测试：全量压缩 `static_usage + output`、区间压缩两种策略的选择与 meta 内容。
- session-meta-usage 单元测试：首轮提示词口径（含附件）、后续轮次跳过、静态开销饱和减法。
- compact 集成测试：PostCompact 候选结果的三个计数非零、相等关系与摘要锚点 meta 落库；`CompactionCommitted.pre_tokens` 一致。
- 运行受影响 crate 的 fmt/clippy、token meter/compact/compact_llm/session_meta_usage 测试、`check_test_layout.py`、`check_plugin_boundaries.py`；全 workspace 检查受工作树缺失生成文件 `clients/agent-client-sdk/rust/src/gen/mod.rs` 阻塞（既有问题）。

## 黑盒验证结果

- 使用隔离 `--data-dir` 启动真实 `codeagent` 二进制，真实模型为 `volc-test/baidu/deepseek-v4.1-flash`（HTTPS 网关，请求日志 status=200）。
- 首轮后 transcript 写入 `(session-meta-usage, static_usage)`；流式 thinking/text 拆成同一消息标识的两条 assistant 记录时，修复 prompt 切片排除整条同响应记录后 `static_usage` 正常写入。
- 全量压缩：摘要消息 meta 写入 `usageAnchor.input_tokens=12126`、`usageAnchorOnly=true`；`/context` 从 11052 变为 12126（等于 `static_usage=11020` 加摘要输出 1106），`apiUsage` 返回摘要锚点。
- `up_to` 区间压缩保留尾部：摘要 meta 写入 `usageAnchor.input_tokens=11679`、`usageDelta=634`、`usageDeltaUntil`；`/context` 从 11082 变为 11716（旧尾部锚点 base 11082 + 634），`apiUsage` 为 input 11696 + output 20，验证尾部锚点修正生效。
