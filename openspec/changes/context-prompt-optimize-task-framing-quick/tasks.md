# 提示词优化补齐改写任务声明

## 1. 回归测试

文件与依据见 design.md「文件结构」表；用户已授权实施，沿用当前 worktree 与中文注释约定。

- [x] 1.1 Write tests：新增 `the_template_declares_the_rewrite_task_and_forbids_answering`（输入 `你是谁、今天天气怎么样`，断言 `<task>` 存在、先于 `<user_input>`、含「改写」与「不要回答」、首次调用即生效），确认 RED。
- [x] 1.2 Update tests：既有 `the_template_is_self_contained_with_policy_context_and_constraints` 的块序数组补 `<task>` / `</task>`。

## 2. 模板实施

- [x] 2.1 Implement：`OPTIMIZE_PROMPT_TEMPLATE` 最前面新增 `<task>` 块（改写任务、保留原意与原语言、禁止回答与执行、只输出改写结果）。
- [x] 2.2 Implement：收窄 `<context_policy>` 三条为改写口径；`<output_constraints>` 补「不要输出答案、不要以助手口吻回答」。
- [x] 2.3 Update：模块文档「提示词格式」段补 `<task>` 块的说明与「禁止作答」口径；`TODO(prompt-placeholder)` 记为后续项。

## 3. 验证

- [x] 3.1 Verify：`cargo test -p codeagent-plugin-session-management`（含新增用例）。
- [x] 3.2 Verify：`cargo fmt --check`、`cargo check --workspace --all-targets --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 无新增。
- [x] 3.3 Verify：`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`、`openspec validate context-prompt-optimize-task-framing-quick --strict`。
- [x] 3.4 持久化内容清理审查：确认本次无临时脚本、无过期夹具、无被替代文档遗留。
