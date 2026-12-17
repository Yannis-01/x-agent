## 1. 契约

- [x] 1.1 Contracts：`CompactionResult` 增 `commit_ticket: Option<CommitTicket>` 与 `origin: CompactResultOrigin`，字段文档写明「为何需要」与「迁移到 CodeAgentContracts 时要一起搬」
- [x] 1.2 Contracts：`CompactError` 增 `CommitTicketMismatch`；`CompactManualRequestedDecision` 增 `TakeoverFailed { error_code, reason }`

## 2. 实现

- [x] 2.1 Implement：`compact/commit_ticket.rs` 票据核对与来源判定（纯函数）
- [x] 2.2 Implement：`compact/compact.rs` 提交循环内核对票据；接管决策新增失败变体；采用 provided result 时按来源记录诊断；删除 `CompactHookError`
- [x] 2.3 Implement：`compact/reactive.rs` 手动接管记录会话修订号并填票据，失败/中止返回 `TakeoverFailed`
- [x] 2.4 Implement：`compact-prepare` 前缀 token 下限（`prefix_gate`）与 `origin = Prepared`
- [x] 2.5 Review：C7 复核——租约命中由 `pre/compact` 拦截天然满足（主流程采用 provided_result 后不调引擎），不在 `compact-llm` 内实现租约端口
- [x] 2.6 Doc：`prepare.rs`、`detect.rs` 的 TODO 改写为 `NOTE(...)`；删除已落地的旧 TODO（票据、来源、前缀下限）

## 3. 测试

- [x] 3.1 Unit：`tests/unit/codeagent/compact/commit_ticket.rs` 票据核对与来源判定
- [x] 3.2 Unit：`tests/unit/codeagent/compact_prepare/prepare.rs` 前缀下限表驱动
- [x] 3.3 Unit：`compact-llm` 保持全量生成（pass 1 + pass 2 各一次）；原租约单测随实现一并移除
- [x] 3.4 Integration：`tests/codeagent_compact_commit_ticket.rs` 票据一致提交、票据过期失败、`TakeoverFailed` 不回退
- [x] 3.5 Integration：更新 `tests/codeagent_compact_reactive.rs` 的接管失败断言；更新受新字段影响的既有测试构造点

## 4. 验证

- [x] 4.1 Verify：`cargo fmt`、`cargo clippy -p codeagent-plugin-session-management -p context-management-contracts --all-targets`、`cargo check --workspace --all-targets --locked`
- [x] 4.2 Verify：`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`、session-management 目标测试
- [x] 4.3 Ship：先创建 PR 跑 CI，再做黑盒验证并回填 PR 描述
