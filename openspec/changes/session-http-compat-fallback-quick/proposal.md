## Why

三个会话 HTTP 端点的实现比 3.2 基线或现有契约更严格，导致兼容性用例失败：

- `session.list` 的 `limit=-1` 被 400 拒绝，但契约中的 `limit` 没有最小值约束，
  3.2 基线按默认行为返回 200 与全部会话。
- `session.context` 对不存在的会话在部分路径会物化会话并返回实际用量；
  3.2 基线返回 200 默认上下文（`summary="Session not active"`、`attachments=[]`），
  且查询不应对不存在的会话产生副作用。
- `session.diff`（及同目标的 `working-tree-diff`）对不存在的会话仍返回 404；
  3.2 基线不校验会话存在性，回退到 `directory` 参数或进程当前目录采集仓库级 diff。

## What Changes

- `GET /session` 的 `limit`：负数视为未传（不限制条数），`0` 仍返回空列表；
  `offset`、`start`、`end` 的负数校验保持不变。
- `GET /session/{sessionID}/context`：会话不存在时返回 200 默认上下文并停止，
  不打开/创建会话或上下文；已存在会话的统计与 `post/context/query` waterfall 不变。
- `GET /session/{sessionID}/diff` 与 `GET /session/{sessionID}/working-tree-diff`：
  会话不存在时以查询参数 `directory`（相对路径按进程当前目录解析），
  缺省时以进程当前目录为目标返回仓库级 diff；不创建会话。
  已存在会话仍以自身绑定的工作区与工作目录为目标。
- 更新并新增插件 HTTP、集成与真实 HTTP 黑盒测试覆盖以上行为。

## Capabilities

### New Capabilities

- `session-http-compat-fallback`: 会话列表 `limit`、上下文查询与 diff 查询对不存在或
  负数输入的兼容语义。

### Modified Capabilities

（无传输契约字段变化。）

## Impact

- 代码：
  `crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_http.rs`、
  `crates/core/plugins/context-management/session-management/src/plugin/codeagent/context_http.rs`、
  `crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_diff_http.rs`。
- 测试：
  `crates/core/plugins/context-management/session-management/tests/plugin/http.rs`、
  `crates/core/plugins/context-management/session-management/tests/integration/codeagent_file_backup_http.rs`、
  `crates/core/plugins/context-management/session-management/tests/codeagent_context/query.rs`、
  `crates/core/plugins/context-management/session-management/tests/codeagent_file_backup_http_blackbox.rs`。
- 兼容性：原先被 400/404 拒绝的请求改为 200 默认或回退行为；不触碰会话存储写入。
