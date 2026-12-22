## Context

`transcript-jsonl` 主后端通过 `Layout` 定位会话转录：主转录是 `{project_dir}/{session_id}.v2.jsonl`，子代理形态会话的主转录是 `{project_dir}/{parent}/subagents/agent-{session_id}.v2.jsonl`。兼容插槽承接主后端不持有的历史会话，翻译时生成主后端可直接加载的 v2 会话。

旧会话数据可能包含 `{session_id}.jsonl` 与 `{session_id}/subagents/agent-*.jsonl`。当前 `Layout::find_session_agent_file` 在两级精确匹配后保留旧形态兜底，但过滤条件只检查 `.jsonl` 后缀，会把旧格式 `agent-*.jsonl` 当成 `{session_id}` 的主转录返回；随后读取因首条条目缺少当前格式版本返回 `BackendError`，兼容插槽没有机会承接。

## Decisions

### D1 主后端只识别 `.v2.jsonl`

- `find_session_agent_file` 的旧形态兜底改为只收集文件名以 `TRANSCRIPT_SUFFIX`（`.v2.jsonl`）结尾的 `agent-*.jsonl`，与主转录、精确匹配、扫描列表使用同一后缀。
- 保留旧目录形态 `{session_id}/subagents/agent-*.v2.jsonl` 的兜底；它仍是 v2 文件，只改变目录布局。
- 非 v2 的 `.jsonl` 不进入任何 `find_*` 结果，主后端对会话返回 `BackendUnavailable`/空结果，路由层按既有规则交给兼容插槽翻译并导入。

### D2 不改路由错误语义

不在路由层把主后端的解析错误吞掉当作不存在：那会把真正的 v2 损坏文件也转去兼容插槽，且生成/写入仍会落到同一路径再次失败。根因修复在识别层，主后端只认领 v2 文件。

## 文件结构

| 文件 | 变更 |
| --- | --- |
| `crates/core/plugins/context-management/session-management/src/codeagent/transcript_jsonl/layout.rs` | `find_session_agent_file` 旧形态兜底只匹配 `TRANSCRIPT_SUFFIX`；相关注释同步为 `.v2.jsonl` |
| `crates/core/plugins/context-management/session-management/tests/unit/codeagent/transcript_jsonl/layout/tests.rs` | 新增旧非 v2 `agent-*.jsonl` 不被识别、旧形态 `.v2.jsonl` 仍命中的布局用例 |
| `crates/core/plugins/context-management/session-management/tests/integration/codeagent_transcript_compat.rs` | 新增真实 JSONL 主后端遇到旧 `xxx.jsonl` 与旧子代理文件时交给兼容插槽生成 v2 会话的用例 |

## Test Design

| 场景 | 用例 |
| --- | --- |
| 旧形态目录里只有非 v2 的 `agent-*.jsonl` 时主后端不认领 | `find_session_agent_file_ignores_non_v2_legacy_files` |
| 旧形态目录里的 `agent-*.v2.jsonl` 仍被识别 | `find_session_agent_file_keeps_the_legacy_own_directory_form`（既有） |
| 真实 JSONL 主后端遇到旧 `xxx.jsonl` 与旧 `xxx/subagents/agent-*.jsonl` 时由插槽翻译生成 v2 会话并加载 | `legacy_jsonl_files_are_imported_from_the_compat_slot` |

验证命令：`cargo test --offline --locked -p codeagent-plugin-session-management --lib layout`、`cargo test --offline --locked -p codeagent-plugin-session-management --test integration codeagent_transcript_compat`、`cargo fmt --all -- --check`、`cargo clippy -p codeagent-plugin-session-management --lib --tests --no-deps`、`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`、`openspec validate session-transcript-v2-only-quick --strict`。
