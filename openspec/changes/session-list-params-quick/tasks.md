# 会话列表参数落实任务

## 1. 服务层过滤

- [x] 1.1 Implement：新增 `session/list_filter.rs`，把 `directory`、`path`、`roots`、
  `include_worktrees`、`exclude_team`、`include_archived`、`start`/`end`、`workspace`、`search`
  收进 `ListFilter`，提供 `resolve` 与 `matches`。
- [x] 1.2 Implement：新增 `session/worktrees.rs`，只读 git 落盘布局解析主检出与 linked worktree。
- [x] 1.3 Implement：`queries.rs` 的 `session_metas` 返回元数据投影加团队标记；`Listed` 增加
  父会话与团队标记；`list_sessions` 改为收集、过滤、排序、分页四步。
- [x] 1.4 Write tests：`tests/unit/codeagent/session/{list_filter,worktrees}/tests.rs` 覆盖
  路径前缀判定与工作树解析（主检出、linked worktree、子模块、非仓库）。
- [x] 1.5 Write tests：`tests/integration/codeagent_session.rs` 覆盖五个参数的正反例。

## 2. 传输层口径

- [x] 2.1 Implement：`session_http.rs` 的 `ListQuery` 按契约收 `start`/`end`/`limit` 为 number、
  `offset` 为 `i64`，非法值返回 `400 session.invalid_request`。
- [x] 2.2 Implement：`excludeCurrentSession` 在 HTTP 层剔除当前会话，`limit` 加一后截断。
- [x] 2.3 Write tests：`tests/plugin/http.rs` 覆盖小数、负数、越界与当前会话剔除的分页行为。

## 3. 验证与交付

- [x] 3.1 Verify：`cargo fmt`、`cargo clippy -p codeagent-plugin-session-management --all-targets`、
  `cargo test -p codeagent-plugin-session-management`、`cargo doc -p
  codeagent-plugin-session-management --no-deps`。
- [x] 3.2 Verify：黑盒验证——启动真实 Core，铺三条落盘会话（主检出 / 子目录 / linked worktree）
  后逐个参数调用
  `GET /api/v2/session`。
- [x] 3.3 Ship：单 commit 提交并创建 PR。

## 4. 会话 ID 校验放宽

- [x] 4.1 Implement：`context-management-contracts` 的 `validate_session_id` 改为文件名安全性校验，
  新增 `SESSION_ID_MAX_BYTES`；`validate_agent_id` 保持原样。
- [x] 4.2 Write tests：新增 `tests/unit/validation/tests.rs`（任意文件名形状接受；穿越、保留字符、
  保留设备名、超长拒绝）。
- [x] 4.3 Write tests：把依赖「非 UUID 即 400」的用例改为「不能当文件名的 ID」，并补「非 UUID 但
  合法 → 404」的正例。
- [x] 4.4 Verify：`cargo test -p context-management-contracts@0.1.0`、
  `cargo test -p codeagent-plugin-session-management`、`cargo test -p
  codeagent-plugin-session-controller`。
- [x] 4.5 Verify：黑盒验证——真实 Core 下用非 UUID 会话 ID 列会话 / 查详情成功，不能当文件名的
  ID 返回 400。
