## Why

上一轮 HTTP 端点审计发现 context-management 领域仍有几处对外契约漂移：

- `session.revert` 的实际响应是 `{ session, revert }`，而 `core-openapi` v1/v2 契约把响应声明为
  单个 `Session`（`SessionRevertResponse200`，回退详情嵌套在 `Session.revert` 字段）；
- `session.revert` 请求体的 `feedback` 字段未被消费（契约注明用于 summarize 操作）；
- 会话 JSON 投影无条件写入 `tag` / `fileSize` / `messageCount`，缺省值会输出显式 `null`，与
  `core-wire` 的 `present` 解析口径冲突；
- `GET /session/{sessionID}/turn-diffs` 的 `from` / `to` 分页/范围查询参数被忽略；
- `POST /api/v1/session/{sessionID}/activate` 在实现中注册但 v1 契约不存在；
- v2 `session.summarize` 响应只填了 `summaryText` / `trigger` / `direction`，压缩回执里已有的
  `preTokens`、`messagesSummarized` 等字段没有投影进响应。

## What Changes

- `session.revert` 不改契约：实现按契约返回裸 `Session`，把回退详情写入 `Session.revert`
  （`messageID`、`partID`、`operation`、`diff`、`removedMessageIds`）；HTTP 测试按契约类型
  反序列化响应，并补充真实 HTTP 黑盒用例。
- 在本地 context-management contract 的 `SessionRevertParams` 增加可选 `feedback`，HTTP 层透传，
  服务在 `summarize` / `summarize_up_to` 分支写入 `CompactRequest.custom_instructions`。
- 会话 JSON 投影只在字段有值时写入可选 `tag`、`fileSize`、`messageCount`，不再输出显式 `null`。
- `/turn-diffs` 解析并校验 `from` / `to`（1 起始、闭区间、from <= to），按原始轮次号过滤；
  `directory` / `workspace` 按本次口径忽略。
- 移除未在 v1 契约声明的 `/api/v1/session/{sessionID}/activate` 路由注册，同步调整端点断言测试。
- v2 `session.summarize` 响应补充 `preTokens`、`messagesSummarized`，`trigger` 取实际压缩回执的触发
  来源；无数据来源的可选字段保持缺席。
- `session.create` 按契约字段名读取 `parentID` / `workspaceID`（保留 `parentId` / `workspaceId`
  兼容别名），创建响应补齐 `workspaceID`；请求体 `metadata` 校验为对象并在创建会话时写入
  session-meta KV，创建返回前即可通过会话查询读到。
- 不改 `prompt_async`、`work-items`、session-controller 目录下的实现；media 端点无契约按本次要求
  不处理。

## Capabilities

### New Capabilities

- `session-http-contract`: context-management 的 session HTTP 响应、请求字段与路由声明同契约一致。

### Modified Capabilities

- `session.revert`：响应按契约返回带嵌套 `revert` 的 `Session`，`feedback` 透传到 summarize 压缩请求。
- `session.turnDiffs`：`from` / `to` 查询参数生效。
- `session.messages` / `session.get` / `session.list` / `session.fork` / `session.revert` 的会话
  对象投影不再输出非法可选 `null`。
- `session.summarize` v2：补充压缩回执中可用的响应字段。
- `session.create`：`parentID` / `workspaceID` 与 `metadata` 入参生效。

## Impact

- 代码：`crates/core/plugins/context-management/session-management/src/plugin/codeagent/`
  的 `session_http.rs`、`session_view.rs`、`file_backup.rs`、`session_revert.rs`、`compact_http.rs`
  与 `src/codeagent/session_revert/session_revert.rs`。
- 契约：本地 `crates/core/contracts/context-management-contracts` 的
  `SessionRevertParams.feedback`；`core-openapi` 的 `session.revert` 契约保持原样。
- 测试：session-management 的 `tests/plugin/http.rs`、`tests/integration/codeagent_file_backup_http.rs`、
  `tests/integration/codeagent_session_revert.rs`、`tests/codeagent_compact_http.rs`、
  `tests/unit/codeagent/session_view/tests.rs` 及 core-openapi 导出测试。
- 兼容性：`/api/v1/session/{id}/activate` 不再提供（v1 契约从未声明）；`session.revert` 响应
  从实现私有的 `{ session, revert }` 包装改为契约 `Session`，客户端可按契约读取
  `revert` 嵌套字段；其余变化只补充缺失字段或修正非法 null。
