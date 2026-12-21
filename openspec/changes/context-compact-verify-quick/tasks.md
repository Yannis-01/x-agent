## 1. 实现

- [x] 1.1 Implement：`compact_prepare/validate.rs::messages_after_compaction` 去掉压缩边界（设计 `summary + tail`），保留单次计量
- [x] 1.2 Doc：`prepare.rs::token_counts` 文档改为设计口径，删除「计量只能整体算」的 TODO
- [x] 1.3 Cleanup：回退上一版自加的阈值通道（契约两处字段、compact 三处透传、compact-auto 参数与请求字段、prepare/validate 入参、`PostCompactThresholdExceeded` 与分支），不保留替代通道
- [x] 1.4 Doc：`compact_llm.rs` 保持 `NOTE(design)`（AR-LLM-F04/F05/F06 未实现 + 依赖缺口 + hook 侧归属）

## 2. 测试

- [x] 2.1 Unit：`tests/unit/codeagent/compact_prepare/validate.rs` 改为断言「压缩后列表不含边界」（`messages_after_compaction_is_summary_plus_tail_without_boundary`）
- [x] 2.2 Integration：三个假计量（`codeagent_compact_prepare`、`..._flow`、`..._http`）按占位摘要消息识别压缩后列表，与设计口径一致
- [x] 2.3 Cleanup：删除阈值相关用例与构造点字段（flow/unit/各 `CompactRequest` 构造点）

## 3. 验证

- [x] 3.1 Verify：`rustfmt --check`（改动文件）、`cargo clippy -p codeagent-plugin-session-management -p context-management-contracts --all-targets`、`cargo check --workspace --locked`
- [x] 3.2 Verify：`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`、session-management 与 contracts 测试目标
- [x] 3.3 Black-box：真实 `codeagent` + `prompt_async` 跑「预备摘要因 `insufficient_savings` 被拒」场景
- [x] 3.4 Ship：单 commit + 更新现有 PR，CI 到绿
