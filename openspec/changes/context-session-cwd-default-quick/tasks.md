## 1. 按设计收敛目录规则

- [x] 1.1 核对 5 份设计文档，确认「工作区表 / `root_path` 补全 cwd」无设计依据（`root_path` 0 命中、`workspace` 明确「契约保留，当前不参与定位」）
- [x] 1.2 Write tests：`create_with_only_a_workspace_id_uses_the_process_cwd`
- [x] 1.3 Implement：`plan_create` 改为 `resolve_cwd(cwd)` + `SessionDirectory { id, cwd: Some(cwd) }`；删除 `resolve_create_cwd` / `new_workspace` / `project_cwd`
- [x] 1.4 Write tests：`open_restores_a_workspace_id_without_a_recorded_cwd` 期望 `process.cwd()`
- [x] 1.5 Implement：`restored_context` 无记录目录时回退 `process.cwd()`，项目目录总能推导
- [x] 1.6 Write tests：`a_workspace_with_only_an_id_falls_back_to_the_process_cwd`
- [x] 1.7 Implement：新增 `effective_cwd`，`get_cwd` / `get_create_cwd` / `change_cwd` / `change_worktree_cwd` / `session_data_dir` 统一回退；`get_workspace` 不合成目录
- [x] 1.8 Implement：删除 `workspace_table_missing` / `workspace_cwd_missing` 与全部「表未落地」措辞

## 2. TODO 清理

- [x] 2.1 Implement：13 处 `TODO(workspace-table)`（`lifecycle.rs` 11、`registry.rs` 1、`queries.rs` 1）改为设计口径的 `NOTE(workspace-reserved)`
- [x] 2.2 Implement：3 处测试同义注释一并改写；`fork.rs` 的「新的工作区表项」改为「新的工作区标识」

## 3. 门禁

- [x] 3.1 `cargo fmt`（只格式化本任务文件，撤销 rustfmt 对无关文件的重排）
- [x] 3.2 `cargo clippy -p codeagent-plugin-session-management --all-targets`：改动文件无告警
- [x] 3.3 `cargo test -p codeagent-plugin-session-management`：lib 1208 通过；integration 539 通过 / 17 个既有失败（与本变更无关，见 PR）
- [x] 3.4 `python -B scripts/check_plugin_boundaries.py`、`python -B scripts/check_test_layout.py` 通过
- [x] 3.5 `openspec validate context-session-cwd-default-quick --strict` 通过
- [x] 3.6 单 commit 更新 PR !675，跟踪 CI

## 4. 未做 / BLOCKED

- [ ] 4.1 BLOCKED(design)：设计缺「工作区记录 → 会话主工作目录」映射，需先补设计才能实现查表补全
- [ ] 4.2 黑盒：本机磁盘 100% 满 + 既有契约补丁漂移，`codeagent` 二进制构建失败（rustc `STATUS_STACK_BUFFER_OVERRUN` / 磁盘不足），改以插件栈集成用例覆盖
