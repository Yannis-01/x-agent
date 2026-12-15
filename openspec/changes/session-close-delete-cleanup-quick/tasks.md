# 会话关闭连带下级、删除连带数据目录

## 1. 关闭连带下级

文件及依据见 design.md 文件结构表；沿用现有工作树与中文注释约定。

- [x] 1.1 Write tests：`tests/unit/codeagent/session/registry/tests.rs` 补 `descendants_are_collected_deepest_first`、`descendants_ignore_self_reference_and_cycles`、`descendants_skip_sessions_that_do_not_belong_to_the_parent`；`tests/codeagent_session.rs` 补连带关闭顺序、关闭原因、重复关闭、切换场景四条集成用例。
- [x] 1.2 Implement：`Registry::descendants` 返回后序闭包（只收 `ParentType::Parent` 的下级）；`SessionEntry` 记录 `parent_type`；`Session::close_order` / `dispose_in_order` / `dispose_tree`；`close_with_reason` 先关下级；`create` 的 `dispose_session_id` 改走 `dispose_tree`。
- [x] 1.3 Update：`close_with_reason`、`dispose_tree` 与 `delete` 文档写明连带关闭、顺序与分支会话例外；既有 `branch_child_survives_a_deleted_parent_with_its_own_records` 守住 `ForkRoot` 不随父会话关闭。

## 2. 删除连带数据目录

- [x] 2.1 Write tests：`tests/unit/codeagent/transcript_jsonl/store/tests.rs` 补「无主转录文件时清掉数据目录、不误删其他会话目录」；`tests/plugin/session_data_dir.rs` 补真实栈 `delete_session` 后数据目录消失。
- [x] 2.2 Implement：`Layout::find_session_dir`；`plan_deletion` 回退到数据目录；`finish_deletion` 支持没有主文件的计划。
- [x] 2.3 Update：`delete` 与 `DeletePlan` 的文档补上数据目录保证与「主文件可选」。

## 3. 收口

- [x] 3.1 Verify：`openspec validate session-close-delete-cleanup-quick --strict`、目标 crate 的 fmt / clippy / check / test，`python -B scripts/check_test_layout.py`、`check_plugin_boundaries.py`，以及持久化内容清理审查。
- [x] 3.2 Write tests：`crates/core/bootstrap/tests/integration/session_close_delete_cleanup.rs` 回环 HTTP 黑盒用例：删除父会话连带关闭子代理子孙会话、清掉数据目录，无关会话与 fork 分支不受影响。
