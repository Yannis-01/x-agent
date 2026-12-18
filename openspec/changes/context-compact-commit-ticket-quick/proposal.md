## Why

压缩的设计（C1/C2/C7/C9/C11/C13/C19/C21/C22 检查项）要求：摘要生成与提交之间必须能核对「这份摘要依据的是哪一版会话」，接管失败必须走正常决策通道，预备摘要交付后下游订阅方是否还有机会撤销必须可判定，预备摘要的收益性判定必须有前缀 token 下限。当前代码在这些点上都只有 TODO：

- `CompactionResult` 没有操作标识与目标修订号，`compact/compact.rs` 的手动接管分支无法核对修订号：生成摘要与提交之间会话若有新消息写入，被替换的内容与摘要依据的内容可能不一致。
- `CompactManualRequestedDecision` 没有「已接管但未成功」的取值，接管失败只能借用瀑布事件的错误通道表达，订阅方与主流程之间靠 `CompactError` 的下转型传递失败。
- `PreCompactDecision` / 压缩结果没有来源区分位：预备摘要在事件链中途给出决策即结束事件链，主流程无法判断下游订阅方是否还有机会撤销。
- `compact_prepare` 读了 `min_prefix_tokens` 却不使用，前缀很小的会话也会预生成摘要。
- `prepare.rs` / `detect.rs` 的两处 TODO 与 `compact.rs` / `reactive.rs` 的旧 TODO 描述的是「契约补齐后」的将来态，契约与实现补齐后必须收口成明确说明。

## What Changes

- 契约（本仓 `crates/core/contracts/context-management-contracts`）：
  - `CompactionResult` 增 `commit_ticket: Option<CommitTicket>`（操作标识 + 目标修订号）与 `origin: CompactResultOrigin`（区分预备摘要与普通压缩结果）。
  - `CompactError` 增 `CommitTicketMismatch`，表示票据与当前会话修订不一致。
  - `CompactManualRequestedDecision` 增 `TakeoverFailed { error_code, reason }`，接管失败改为正常返回该变体。
- `compact` 主流程：
  - 提交步骤每次写入前核对票据的目标修订号，不一致时以可诊断错误结束，不再静默换用最新修订提交；无票据（普通压缩）仍按 `COMMIT_RETRIES` 重试修订冲突。
  - 手动接管决策新增失败变体后，不再依赖瀑布事件的错误通道还原 `CompactError`；`compact_manual_takeover_failed` 日志保留，只记错误种类。
  - 采用 `pre/compact` 给出的结果时按 `origin` 判断下游订阅方是否还有撤销机会，并记录一条固定句式的诊断日志。
- `compact-reactive`：生成接管摘要时记录会话修订号并写入票据；失败与中止返回 `TakeoverFailed`。
- `compact-prepare`：消费 `min_prefix_tokens`，用计量服务对前缀消息切片计量后与下限比较，计量失败保持「不交付」语义；预备摘要结果的 `origin` 填 `Prepared`。
- `compact-llm`：不新增租约或「跳过 pass 2」逻辑。预备摘要由 `compact-prepare` 在 `pre/compact` 上拦截交付，命中后主流程不调用引擎，交付侧本就没有 pass 2 开销；把租约端口放进引擎会在真实链路里不可达，属于放错层。
- 注释收口：`prepare.rs` 与 `detect.rs` 的两处 TODO 改写为 `NOTE(...)`，写明当前无触发输入的原因与将来补点位置。

## Capabilities

### New Capabilities

- `compact-commit-ticket`：压缩结果的提交票据、接管失败取值、预备摘要来源区分位与前缀 token 下限。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- 责任田内改动：`crates/core/contracts/context-management-contracts/`（`session_management/compact/compact/{types,events}.rs`）、`crates/core/plugins/context-management/session-management/`（`src/codeagent/compact/`、`src/codeagent/compact_reactive/`、`src/codeagent/compact_prepare/`、`src/codeagent/compact_llm/`、`src/plugin/codeagent/compact_prepare.rs` 与对应测试）。
- 契约新增字段会要求 `CompactionResult` 的全部字面量构造点补齐字段：本仓只有 session-management 内的 4 处生产构造与 1 处测试构造，全部在责任田内。
- `PreCompactDecision` 的「结果来源」放到 `CompactionResult.origin` 而非新增决策字段：`PreCompactDecision` 的字面量构造点包含责任田外的 `hook-management`（`src/plugin/bridge.rs` 两处），新增字段会要求改该插件；把区分位放到结果上语义等价且不改责任田外文件。
- 不改外部 `CodeAgentContracts` 仓（`PromptOpts`/`RequestContext`/`SessionApi`/`ContextTokenMeterService` 等）；`CommitTicket` 复用外部契约已有的类型。
- 不改 wire DTO、`core-openapi` 与 HTTP 响应形状。
