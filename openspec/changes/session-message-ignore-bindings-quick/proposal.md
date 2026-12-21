## Why

`session.messages` 在 !764 中新增了 `directory` / `workspace` 查询参数与会话归属校验：
`directory` 必须是绝对路径且等于 `get_cwd(session_id)` 或其规范路径，`workspace` 必须等于会话
工作区标识，二者互斥，不匹配一律 400。会话 ID 已唯一确定会话，这类基于本机路径的归属校验会把
客户端传入的目录/工作区形状差异放大成请求失败，不应作为读取消息的前置条件。

同一套 `directory` / `workspace` 归属断言也存在于 `session.diff` 与
`session.working-tree-diff`（`DiffRoutes::target`），需要一并排查清理。

## What Changes

- 删除 `GET /session/{sessionID}/message` 的 `directory` / `workspace` 归属校验：参数仍可传入
  且被接受，但不再参与定位或校验，不再因不匹配、相对路径或同时出现返回 400。
- 保留消息端点其余参数校验与语义（`limit`、游标、`role`、`skipGlobalScan`、`expandSubagent`、
  `parentSessionId`）以及 pre-compact 展示所需的会话目录读取。
- 排查并删除 `session.diff` / `session.working-tree-diff` 中同样的 `directory` / `workspace`
  归属断言；差异目标继续由会话自身的绑定工作区与工作目录决定。
- 更新对应插件 HTTP 测试与真实 Core 黑盒测试：改为断言这些参数被接受且不改变响应。

## Capabilities

### New Capabilities

- `session-message-ignore-bindings`: `session.messages` 与 `session.diff` 系列端点接受但忽略
  `directory` / `workspace` 查询参数，不再做路径/工作区归属校验。

### Modified Capabilities

（无契约字段变化；`SessionMessagesQuery`、`SessionDiffQuery` 等传输契约保持原样，其他参数行为不变。）

## Impact

- 代码：`session-management/src/plugin/codeagent/session_http/messages.rs`、
  `session-management/src/plugin/codeagent/session_diff_http.rs`。
- 测试：`session-management/tests/plugin/http.rs`、
  `session-management/tests/integration/codeagent_file_backup_http.rs`、
  `apps/server/tests/session_message_params.rs`。
- 兼容性：原先被 400 拒绝的 `directory` / `workspace` 组合改为忽略并正常返回；不传这些参数时
  响应不变。
