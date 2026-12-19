## Why

压缩后 `get_last_api_usage` 遇到 `CompactBoundary` 会丢弃旧 usage 锚点，后续上下文占用只能对整段消息做本地估算；`CompactionResult` 的 `pre_compact_token_count`、`post_compact_token_count`、`true_post_compact_token_count` 所有生产方都写 0；摘要模型调用也没有捕获输出 token，PostCompact 载荷看不到这些计数。区间压缩保留尾部消息时，尾部的旧 usage 锚点仍会包含已被替换区间的 token，直接使用会高估。

## What Changes

- 新增 `session-meta-usage` 组件：订阅 `session-management/context/usage` 事件，在首个用量事件对应的 prompt 只有一条对话消息时写入会话元数据 `(session-meta-usage, static_usage)`，口径为 `input_usage + cache_usage - 本轮 prompt 消息的本地估算`。
- 摘要消息头部 meta 记录三类压缩用量信息：`usageAnchor`（摘要处绝对锚点）、`usageDelta`/`usageDeltaUntil`（对替换前旧尾部锚点的修正量与截止时刻）、`usageAnchorOnly`（忽略尾部旧锚点、改用摘要锚点）。
- 计量服务识别摘要锚点与修正量：`get_last_api_usage`、`get_token`、锚点回溯都计入压缩记录的 usage；替换后新产生的助手回复不叠加旧修正量。
- compact 主流程在 `post/compact` 派发前完成候选结果记账，并填充 `CompactionResult` 的三个计数字段；post 决策替换结果时按替换后的结果重算。
- `CompactEngine::compact` 与 `CompactApi::generate_summary` 的返回值改为携带 `CompactSummary { text, output_tokens }`；摘要引擎在返回值中累计 pass 1 与 pass 2 的输出 token，经 `CompactionResult.summary_output_tokens` 供 compact 后 `static_usage + output` 记账使用，不再使用进程内 side-channel。
- 区间压缩（compact 保留尾段与 `range-compress` 工具）采用混合策略：有可用尾部锚点且被替换区间估算量不大于尾部估算量时修正尾部锚点；否则记录摘要锚点并让尾部走追加估算。

## Capabilities

### New Capabilities

- `compact-token-anchor`：压缩/区间压缩后的 usage 锚点记录与读取、首轮静态上下文开销元数据，以及 CompactionResult 三项 token 计数的填充口径。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- `crates/core/plugins/context-management/session-management`：token meter 锚点与替换记账、compact/compact_llm/compact_range、新增 session_meta_usage 组件与插件、相关测试。
- `crates/core/bootstrap-runtime`：挂载 `codeagent.session-meta-usage` 插件。
- 不改 CodeAgentContracts、HTTP 接口、SSE 事件形状与 hook-management 的 PostCompact 载荷（JSON 形状不变，仅摘要消息 meta 增加内部字段）。
