## Context

设计依据：`function_spec/内核/Core-Context/会话/详细设计-内核-上下文-上下文管理-压缩.md`（下称「压缩设计」）。

- 第 605 行：`insufficient_savings` 的口径是 `summary + tail ≥ current_tokens`。
- 第 645/653 行（AR-PREP-B02）：收益性校验 = `insufficient_savings`，miss 原因枚举同名。

本仓对应位置：`compact_prepare/validate.rs::messages_after_compaction` 与 `prepare.rs::token_counts` 的文档/TODO。

判定归属：`post_compact_threshold_exceeded` 已由用户决定改归 `compact-auto`（压缩成功后自行计量判定），设计文档同步
修订中（删 payload 的 `compact_threshold_tokens` P0、删 10 步链该步、改写 AR-COMPACT-SM02、新增 compact-auto 自检
AR）。因此本单元**不**引入 compact 侧的阈值感知。

## Goals / Non-Goals

**Goals**

- 压缩后计量口径与设计一致：`summary + tail`，不含压缩边界。
- 删掉「计量接口只能整体算」的 TODO。

**Non-Goals**

- 不实现「压缩后仍超阈值」判定/余量告警（归 compact-auto，后续单独 PR）。
- 不为阈值新增任何契约字段、trait 或环境开关。
- 不改外部契约仓、wire DTO、HTTP 形状。

## Decisions

### D1 压缩后列表 = 摘要 + 保留尾部（单次计量）

`messages_after_compaction` 去掉 `boundary_message(placeholder)` 一项，只保留摘要消息与锚点之后的消息；`token_counts`
仍是一次 `get_token`（两侧都 `without_usage`）。不拆成两次计量，也不新增「摘要/尾部」分别上报——设计只定义总量。

### D2 阈值判定不在本 PR

用户决定：阈值判定与余量告警由 `compact-auto` 在压缩成功后自行计量判定，compact 不接收阈值。上一版自加的
`CompactRequest.compact_threshold_tokens`、`PreCompactPayload.compact_threshold_tokens`、
`ValidateInput.compact_threshold_tokens`、`MissReason::PostCompactThresholdExceeded` 与相关测试**全部回退**，
不保留替代通道。设计修订落地后，compact-auto 的自检按新 AR 单独实现。

### D3 已删的恢复链实现不回来

`compact_llm.rs` 的 `TODO(design)` 改写为 `NOTE(design)`：列 AR-LLM-F04/F05/F06 未实现、依赖缺口（六类附件提供方
与 fork 子 agent 摘要路径）与 session start hooks 的 hook 侧归属。只作文档说明，不加接口。

## Risks / Trade-offs

- 压缩后估算比原口径少一条边界消息：更贴近设计（边界对模型不可见），预备摘要交付判定略微放宽。
- 校验链里的「压缩后仍超阈值」一步暂时缺失：由 compact-auto 的后续 PR 承担；本 PR 在描述中标注 BLOCKED，不做替代。

## Migration Plan

1. 修正计量列表与文档。
2. 单测/集成用例改为新口径；三个假计量改为按占位摘要消息识别压缩后列表。
3. 跑 rustfmt/clippy/workspace 库目标、本 crate 测试、布局与边界门禁；CI 到绿。
4. 回滚：单 commit，回退即恢复原口径。

## Open Questions

无。阈值判定改归 compact-auto 的细节以其设计修订与后续 PR 为准。
