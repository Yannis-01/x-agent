# 去掉 `session.messages` 目录/工作区归属校验任务

## 1. 定位与排查

- [x] 1.1 Locate：确认 `session.messages` 的 `directory`/`workspace` 归属校验由
  `reject_conflicting_bindings` 与 `validate_binding` 实现（含 `get_cwd`/`get_workspace_id`）。
- [x] 1.2 Locate：排查其他 HTTP 端点，确认 `session.diff` / `working-tree-diff` 存在同样的归属
  断言，`session_export` workspace 为导出范围语义，`GET /session` 为过滤语义。

## 2. 代码修改

- [x] 2.1 Implement：`session_http/messages.rs` 删除归属校验函数与调用，
  `directory`/`workspace` 保留为接受但忽略的字段。
- [x] 2.2 Implement：`session_diff_http.rs` 删除 `directory`/`workspace` 归属断言，保留会话自身
  工作区/cwd 与工作树解析。

## 3. 测试与验证

- [x] 3.1 Write tests：更新 `tests/plugin/http.rs`、`tests/integration/codeagent_file_backup_http.rs`
  与 `apps/server/tests/session_message_params.rs`，并在
  `tests/codeagent_file_backup_http_blackbox.rs` 补 diff 黑盒，断言归属参数被接受且不改变响应，其他校验仍 400。
- [x] 3.2 Verify：运行相关插件/黑盒测试，`cargo fmt`、改动文件 clippy、测试布局与插件边界检查。
- [x] 3.3 Verify：`openspec validate session-message-ignore-bindings-quick --strict`。
- [x] 3.4 Ship：单 commit 提交（`[Bug]` 标题与 commit 模板）。
