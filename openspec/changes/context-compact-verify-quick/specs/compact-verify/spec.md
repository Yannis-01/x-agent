## Purpose

规定预备摘要收益性校验（`insufficient_savings`）的压缩后计量口径，并说明「压缩后仍超阈值」判定的归属。

## ADDED Requirements

### Requirement: 压缩后计量口径为摘要加保留尾部

收益性校验的压缩后列表 SHALL 为「摘要消息 + 锚点之后保留的消息」，SHALL NOT 包含压缩边界消息（边界只是位置标记、
对模型不可见）。计量 SHALL 为一次 `get_token`，不拆分为摘要与尾部两次计量上报。

依据：压缩设计第 605/653 行 AR-PREP-B02（`insufficient_savings`：summary+tail ≥ current_tokens）。

#### Scenario: 锚点之后仍有消息
- **WHEN** 预备摘要就绪，锚点之后存在消息 `c`、`d`
- **THEN** 压缩后计量列表为「占位摘要消息、`c`、`d`」，不含压缩边界

#### Scenario: 锚点是最后一条消息
- **WHEN** 锚点是被压缩区间的最后一条消息
- **THEN** 压缩后计量列表只有一条占位摘要消息

### Requirement: compact 不感知自动压缩阈值

压缩契约与 `pre/compact` 载荷 SHALL NOT 新增自动压缩阈值字段；本 crate SHALL NOT 在 compact 侧判定「压缩后是否仍
超阈值」。该判定与余量告警归 `compact-auto`，由其后续单元实现。

依据：用户决定（阈值判定改归 compact-auto）；设计修订中同步删除 payload 的 `compact_threshold_tokens` P0 输入与
10 步链的 `post_compact_threshold_exceeded` 一步。

#### Scenario: 校验链
- **WHEN** 阅读 `compact_prepare` 的校验链
- **THEN** 只有收益性校验与既有各项，没有阈值入参、阈值分支，也没有 `post_compact_threshold_exceeded` miss 原因

#### Scenario: 契约
- **WHEN** 检查 `CompactRequest` / `PreCompactPayload`
- **THEN** 不含阈值字段，也没有等价的替代通道

### Requirement: 已删除的恢复链实现不恢复

压缩后恢复预算、六类附件压缩后重声明与会话 start hooks SHALL NOT 在本 crate 内实现或预留接口；SHALL 在
`compact_llm.rs` 以 `NOTE(design)` 记录未实现项、设计依据与依赖缺口。

依据：压缩设计第 503-505 行 AR-LLM-F04/F05/F06、第 549 行 sr.compact-llm.post_compact_restore_and_dedup。

#### Scenario: 阅读引擎入口
- **WHEN** 阅读 `compact_llm.rs` 模块文档
- **THEN** 能看到未实现的恢复预算/附件重声明/session start hooks 项、设计 AR 编号与缺失依赖，且没有对应的代码接缝
