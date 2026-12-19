## ADDED Requirements

### Requirement: 首轮记录静态上下文开销

`session-meta-usage` SHALL 订阅会话用量更新事件；当该会话尚未记录 `static_usage`，且最新有效助手 usage 之前的对话消息恰好只有一条时，SHALL 写入 `(session-meta-usage, static_usage)` 元数据，值为 `input_usage + cache_usage - estimate_messages(prompt)`（饱和减）。附件与边界消息不参与“一条对话消息”计数，但参与 prompt 估算。后续轮次或条件不满足时 SHALL 不写入。

#### Scenario: 首轮写入

- **WHEN** 会话首轮用量更新，prompt 含一条用户消息与可选日期提醒附件
- **THEN** 元数据 `static_usage` 被写入，值为 full input（input + cache）减去该 prompt 的本地 token 估算

#### Scenario: 后续轮次不覆盖

- **WHEN** 会话已有 `static_usage`，或本轮 prompt 含多处对话消息
- **THEN** 不写入也不覆盖 `static_usage`

### Requirement: 压缩后记录摘要锚点与修正量

compact 与区间压缩 SHALL 在摘要消息头部 meta 记录 `usageAnchor`；全量压缩（无尾部锚点）时锚点输入为 `static_usage + summary_tokens`（摘要模型输出 token 优先，缺失时本地估算）；区间替换时若尾部存在可用锚点且被替换区间估算量不大于尾部估算量，SHALL 记录 `usageDelta` 与 `usageDeltaUntil`，否则记录 `usageAnchorOnly`。

#### Scenario: 全量压缩

- **WHEN** 压缩替换整个旧上下文且会话已有 `static_usage`
- **THEN** 摘要消息 meta 的 `usageAnchor.input_tokens` 等于 `static_usage + 摘要模型输出 token`（或摘要消息估算），并带 `usageAnchorOnly=true`

#### Scenario: 区间压缩保留尾部

- **WHEN** 替换区间之外仍有带 usage 的尾部消息且被替换消息估算量不超过尾部估算量
- **THEN** 摘要消息记录 `usageDelta = summary_tokens - replaced_tokens` 与 `usageDeltaUntil`，不记录 `usageAnchorOnly`

### Requirement: get_last_api_usage 计入压缩记录

计量服务的 `get_last_api_usage` 与 `get_token` SHALL 识别摘要消息的 `usageAnchor`；存在 `usageAnchorOnly` 时 SHALL 使用摘要锚点并忽略其后旧助手锚点；否则 SHALL 对摘要之后的旧助手锚点叠加之前 `usageDelta`（只作用于创建时间不晚于 `usageDeltaUntil` 的锚点），找不到尾部锚点时回退摘要锚点。替换后新产生的助手锚点 SHALL 不叠加旧修正量；无摘要记录时保持遇 `CompactBoundary` 停止的既有行为。

#### Scenario: 压缩后读取

- **WHEN** 压缩边界后的摘要消息携带 `usageAnchor`
- **THEN** `get_last_api_usage` 返回该绝对锚点，`get_token` 以其为 base 并追加摘要之后消息的估算

#### Scenario: 新区间后新回复

- **WHEN** 区间替换后追加了新的助手回复（时间戳晚于摘要）
- **THEN** 新助手 usage 不被旧的 `usageDelta` 修正

### Requirement: CompactionResult 三项计数在生产路径填充

compact 主流程 SHALL 在 `post/compact` 派发前填充候选结果的 `pre_compact_token_count`、`post_compact_token_count`、`true_post_compact_token_count`：前两者口径分别为替换前旧视图与替换后模拟视图的 `get_token(input_only=true)`，`post` 与 `true_post` 同值；post 决策替换结果时 SHALL 重算。摘要模型调用的输出 token SHALL 被捕获并优先用于摘要 token。

#### Scenario: PostCompact 载荷计数

- **WHEN** 计量服务在场且压缩候选生成
- **THEN** PostCompactPayload.candidate 的 `pre_compact_token_count` 为替换前输入侧 token，`post_compact_token_count` 与 `true_post_compact_token_count` 等于替换后模拟视图输入侧 token
