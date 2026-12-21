## Why

预备摘要的收益性校验（`insufficient_savings`）在设计里比较的是 `summary + tail`，当前实现把压缩后的消息列表写成
「边界消息、摘要消息、锚点之后的消息」，把压缩边界也算进了压缩后一侧——口径与设计不一致，代码里还留着一条
「计量接口只能整体算」的 TODO。

边界只是位置标记、对模型不可见，不产生任何收益；把它计入压缩后一侧会让压缩后估算偏大，属于无依据的保守。

## What Changes

- **计量口径对齐**：`compact_prepare/validate.rs::messages_after_compaction` 改为只返回「摘要消息 + 锚点之后保留的
  消息」，不再包含压缩边界；`prepare.rs` 的收益性计量仍是一次 `get_token`，并删掉「计量只能整体算」的 TODO。
- **不引入任何阈值通道**：本 PR 不新增 `CompactRequest` / `PreCompactPayload` 字段，不让 compact 感知自动压缩阈值。
  「压缩后仍超阈值」判定与余量告警归 `compact-auto`，后续单独 PR；设计文档正在修订（删 payload 的
  `compact_threshold_tokens` P0 输入与 10 步链该步、改写 AR-COMPACT-SM02、新增 compact-auto 自检 AR）。
- **不恢复任何已删的恢复链实现**：`compact_llm.rs` 的 `NOTE(design)` 仅说明 AR-LLM-F04/F05/F06 未实现与归属。

## Capabilities

### New Capabilities

- `compact-verify`：预备摘要收益性校验的压缩后计量口径。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- 责任田内改动：`crates/core/plugins/context-management/session-management/`（`compact_prepare/`、`compact_llm.rs`
  文档、对应测试）。
- 契约 crate 无改动；compact / compact-auto / compact-reactive / compact-http 无改动（阈值通道已全部回退，文件与上游一致）。
- 不改外部 CodeAgentContracts 仓；不改 wire DTO 与 HTTP 形状；不新增环境变量。
