## Why

`GET /session/{sessionID}/message`（`session.messages`）在契约里声明了 10 个查询参数
（`core-wire` 的 `SessionMessagesQuery`：`directory`、`workspace`、`limit`、`before`、`after`、
`around`、`role`、`skipGlobalScan`、`expandSubagent`、`parentSessionId`），本仓实现只解析并兑现了
`parentSessionId` 一个。其余 9 个参数被 serde 宽松忽略：调用方按契约传分页游标、角色过滤、
目录/工作区断言、跳过全局扫描或展开子代理都会得到「全量消息 + 恒为 null 的游标」，且没有任何提示。

## What Changes

- HTTP 层完整解析 `SessionMessagesQuery` 的 10 个参数并校验形状：`limit` 按契约的整数口径接收，
  负数/越界 400；`role` 只接受 `user`/`all`；布尔开关接受 `true`/`false`。
- `directory` / `workspace` 作为会话归属断言（与 `session.diff` 同一口径，二者互斥）：
  `workspace` 必须等于会话记录的工作区标识，`directory` 必须是绝对路径且等于会话当前工作目录
  （或其规范路径）；不匹配一律 `400 session.invalid_request`。
- `limit` / `before` / `after` / `around` 按消息 ID 游标分页，返回契约的
  `cursor.previous` / `cursor.next`：`before`/`after` 为开区间边界；`around` 以指定消息为中心；
  无游标时 `limit` 取最新一页。`before`/`after`/`around` 互斥；游标指向不存在的消息时 400。
- `role=user` 只返回投影后 `info.role == "user"` 的消息；`role=all` 或缺省返回全部。
- `skipGlobalScan=true` 时不为未登记的会话做全局转录扫描恢复：无 `parentSessionId` 时直接 404；
  带 `parentSessionId` 的精确父目录定位仍允许。
- `expandSubagent=true` 时把目标会话的下级子代理会话消息并进结果（递归，按时间稳定排序），
  每条消息保留自己的 `info.sessionID`；分页与角色过滤作用在合并后的列表上。
- 不改契约、不改响应字段结构；缺省参数下的响应与现状完全一致（游标仍为两端 null）。

## Capabilities

### New Capabilities

- `session-message-params`: `session.messages` 的 10 个查询参数全部生效，类型口径与
  `SessionMessagesQuery` 契约一致。

### Modified Capabilities

（无；`parentSessionId`、消息合并、工具结果合并、pre-compact 展示与 `is_mute` 过滤的既有行为
保持不变。）

## Impact

- 代码：`crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_http.rs`
  与新增的 `session_http/messages.rs` 子模块（消息投影/分页/展开从主文件拆出，避免主文件超长）。
- 测试：`tests/plugin/http.rs`（参数形状、归属断言、分页/角色/游标、`skipGlobalScan` 与
  `expandSubagent` 展开）与 `apps/server/tests/session_message_params.rs`（真实 Core 组合根 +
  真实 TCP HTTP + 真实 JSONL 的黑盒验证）。
- 兼容性：9 个参数从「接受但无效」变为「有明确语义」；不传参数的请求响应逐字段不变。
- 契约仓：不改。`SessionMessagesQuery` 的字段与 `MessageCursor` 文档已存在。
- 数据：无格式变更。
