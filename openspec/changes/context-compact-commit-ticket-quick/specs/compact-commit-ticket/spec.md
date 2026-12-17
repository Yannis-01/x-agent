## Purpose

规定压缩结果的提交票据、手动接管失败的决策取值、预备摘要的来源区分位、预备摘要的前缀 token 下限。

## ADDED Requirements

### Requirement: 压缩结果携带提交票据

`CompactionResult` SHALL 提供 `commit_ticket: Option<CommitTicket>`，取值包含生成摘要时的操作标识与目标会话修订号。能读到会话修订的生成方（如手动接管）SHALL 在生成成功时填写；其余生成方 SHALL 留空。

#### Scenario: 生成方填写票据
- **WHEN** 响应式路径接管手动压缩并成功生成摘要
- **THEN** 返回的压缩结果带票据，票据的操作标识与摘要消息的操作标识一致，目标修订号等于生成摘要前读到的会话修订

#### Scenario: 没有票据的普通结果
- **WHEN** 压缩引擎路径生成摘要（无生成时快照）
- **THEN** 压缩结果的票据为空，提交步骤不做票据核对

### Requirement: 提交步骤核对票据

提交压缩边界前 SHALL 核对票据的目标修订号与当前会话修订。票据为空时 SHALL 跳过核对；票据与当前修订不一致时 SHALL 以可诊断错误（`CompactError::CommitTicketMismatch`）结束，不得改用最新修订提交。核对位置 SHALL 在提交重试循环内，每次写入前重新核对。

#### Scenario: 修订号一致
- **WHEN** 票据目标修订号等于提交前读到的会话修订
- **THEN** 边界与摘要按既有流程写入，压缩成功

#### Scenario: 修订号不一致
- **WHEN** 票据目标修订号与提交前读到的会话修订不同
- **THEN** 本次压缩以 `CommitTicketMismatch` 失败，会话消息保持不变

#### Scenario: 重试期间票据失效
- **WHEN** 第一次写入因修订冲突需要重试，重试前读到的新修订与票据不一致
- **THEN** 立即以 `CommitTicketMismatch` 失败，不继续重试

#### Scenario: 无票据时保持既有重试
- **WHEN** 压缩结果没有票据且写入返回修订冲突
- **THEN** 按既有 `COMMIT_RETRIES` 上限重试，重试成功即提交成功

### Requirement: 手动接管失败使用决策变体

`CompactManualRequestedDecision` SHALL 提供 `TakeoverFailed { error_code, reason }` 变体，表示「已接管但未成功」。接管方失败或中止时 SHALL 返回该变体而不是以错误结束瀑布事件；`error_code` 为 `aborted` 或失败码，`reason` 为错误种类名。

主流程 SHALL 把该变体还原为压缩错误：`error_code` 为 `aborted` 时还原为 `CompactError::Aborted`，否则还原为 `CompactError::Engine(reason)`；该次手动压缩 SHALL 直接结束，不回退默认路径，也不调用压缩引擎。

`compact_manual_takeover_failed` 日志 SHALL 保留，属性只含错误种类。

#### Scenario: 接管生成失败
- **WHEN** 响应式路径接管手动压缩且摘要生成失败
- **THEN** 事件链正常返回 `TakeoverFailed`，主流程以失败结束这次压缩，引擎未被调用，会话消息不变

#### Scenario: 接管被中止
- **WHEN** 响应式路径接管手动压缩且摘要生成被中止
- **THEN** 决策的 `error_code` 为 `aborted`，主流程以中止结束这次压缩

### Requirement: 压缩结果带来源区分位

`CompactionResult` SHALL 提供 `origin: CompactResultOrigin`，取值 `Engine`（普通压缩结果）与 `Prepared`（预备摘要）。`compact-prepare` 交付预备摘要时 SHALL 填 `Prepared`；主流程 SHALL 据此判断下游 `pre/compact` 订阅方是否还有机会撤销这次压缩（`Prepared` 表示事件链在给出决策处结束，下游没有撤销机会）。

#### Scenario: 预备摘要命中
- **WHEN** 预备摘要通过校验链并作为压缩结果交付
- **THEN** 结果的 `origin` 为 `Prepared`，主流程按「下游已无撤销机会」处理并记录诊断日志

#### Scenario: 普通压缩结果
- **WHEN** 压缩引擎生成摘要
- **THEN** 结果的 `origin` 为 `Engine`

### Requirement: 预备摘要的前缀 token 下限

`compact-prepare` SHALL 使用 `CODEAGENT3_PREPARED_COMPACTION_MIN_PREFIX_TOKENS`（默认 20000）作为前缀 token 下限，用 `ContextTokenMeterService` 对「锚点之前的前缀消息切片」计量后比较。前缀低于下限时 SHALL 跳过本次预生成；计量失败时 SHALL 跳过本次预生成，不得视为通过。

#### Scenario: 前缀达到下限
- **WHEN** 前缀切片计量结果不小于下限
- **THEN** 继续按既有档位判定启动预生成

#### Scenario: 前缀不足下限
- **WHEN** 前缀切片计量结果小于下限
- **THEN** 本次不预生成，日志带实际值与下限

#### Scenario: 计量失败
- **WHEN** 计量服务不可用或计量返回失败
- **THEN** 本次不预生成，与校验链的 `TokensUnavailable` 同义处理

### Requirement: 预备摘要交付不经过压缩引擎

预备摘要 SHALL 由 `compact-prepare` 在 `pre/compact` 上以 `provided_result` 交付；压缩主流程采用该结果后 SHALL NOT 调用压缩引擎。`compact-llm` SHALL NOT 查询预备摘要租约，也 SHALL NOT 在命中时跳过 pass 2：引擎每次运行都是一次完整生成（pass 1 与第 12 节轨迹）。

#### Scenario: 预备摘要命中
- **WHEN** 预备摘要通过校验链并在 `pre/compact` 上交付
- **THEN** 主流程直接提交该结果，压缩引擎未被调用，不存在 pass 2 开销

#### Scenario: 引擎运行
- **WHEN** 主流程走引擎路径，或 `compact-prepare` 后台调用 `generate_summary`
- **THEN** 引擎执行完整生成：pass 1 与 pass 2 各调用一次模型
