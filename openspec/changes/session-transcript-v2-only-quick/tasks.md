## 1. 主后端只识别 v2 转录

文件与依据见 design.md 的「文件结构」与「Test Design」表。

- [x] 1.1 Write tests for 主后端识别：layout 用例断言旧形态目录里的非 v2 `agent-*.jsonl` 不命中、`.v2.jsonl` 仍命中；集成用例断言真实 JSONL 主后端遇到旧 `xxx.jsonl` 与旧 `xxx/subagents/agent-*.jsonl` 时由兼容插槽生成 v2 会话并加载
- [x] 1.2 Implement `Layout::find_session_agent_file` 旧形态兜底只匹配 `TRANSCRIPT_SUFFIX`，同步相关注释
- [x] 1.3 Verify：聚焦 `cargo test --offline --locked -p codeagent-plugin-session-management` 的 layout 与 compat 用例、`cargo check --all-targets --locked`、`cargo fmt --all -- --check`、`cargo clippy --all-targets --no-deps -- -D warnings`、`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`、`openspec validate session-transcript-v2-only-quick --strict`
- [x] 1.4 整理提交：单个提交，标题 `[Bug] 修复主后端误认领旧格式转录的问题`
