# context-management session HTTP 契约对齐设计

状态：基于上一轮端点审计，修正 context-management 领域内可归属的 HTTP 契约漂移。范围只含
`context-management/` 与契约文件；`session-controller` 目录下的问题按用户要求留待总结，不改。
`prompt_async`、`work-items`、无契约的 media 端点不处理；`directory` / `workspace` 查询参数按
用户口径可忽略。

## Context

### 横切约定

- 对外错误沿用 `ApiError` 信封；参数非法 400，会话不存在 404。
- `core-wire` 可选字段使用 `present` 反序列化：键缺席表示没有值，非 nullable 字段不接受显式
  `null`。
- 契约 DTO 与实现保持同形；测试用契约类型反序列化响应，避免仅断言手写 JSON 子集。
- 不修改 session-controller 实现；本次发现属于该模块的问题在最终交付说明中汇总。

### 知识路由

- `routed_skills`: []

## 决策

### D1 会话 JSON 投影省略无值可选字段

`plugin/codeagent/session_view.rs` 的 `session_json` 是 context 领域会话端点（list/get/fork/revert）
共用投影。当前无条件写入 `tag`、`fileSize`、`messageCount`，`None` 会序列化为显式 `null`；
`fileSize`、`messageCount` 在契约里不是 nullable 字段。改为仅在有值时写入，与 session-controller
的投影和契约 `present` 口径一致。`tag` 是 `Option<Option<String>>`，无值时同样省略，保持输出稳定。

### D2 `session.revert` 实现对齐契约 `Session`

契约已由 `SessionRevertResponse200`（`core_wire::responses::session::Session`）声明：
响应是裸 `Session`，回退详情位于 `Session.revert`，字段为 `messageID`、可选 `partID`、
可选 `operation`、可选 `snapshot`、可选 `diff`（字符串）、`removedMessageIds`、
`summaryMessageIds`。实现此前返回私有的 `{ session, revert: { ..., removedMessageIDs } }`
包装，导致契约类型无法反序列化（且字段拼写不一致）。

修复只改实现，不改契约：

- `session_revert.rs` 的 HTTP handler 返回 `session_json(&result.session)`，把内部
  `RevertInfo` 投影到 `Session.revert`；
- `messageID` 取目标消息；`partID` 取请求中的 `partID`（非空时）；`operation` 取操作线名；
  `removedMessageIds` 取被移除消息 ID；
- `RevertInfo.diff` 是 `DiffStats`，契约要求字符串：把统计序列化为 JSON 字符串放在 `diff`，
  无文件变更时省略该键（契约可选字段用 `present` 解析，不输出显式 `null`）；
- `snapshot` / `summaryMessageIds` 当前无数据来源，按契约可选语义省略；
- 删除本地新增的 `core-openapi` 响应 DTO，恢复 v1/v2 契约对 `SessionRevertResponse200` 的引用；
- 更新集成测试与真实 HTTP 黑盒断言，按 `Session` 契约解码并校验嵌套 `revert` 字段。

### D3 `feedback` 透传到 summarize 压缩请求

`core-wire` 的 `SessionRevertRequest.feedback` 文档为“Optional user feedback for summarize
operations”。在本地 `context-management-contracts` 的 `SessionRevertParams` 增加
`feedback: Option<String>`（缺省 `None`）；HTTP handler 映射 `body.feedback`；服务在
`Summarize` / `SummarizeUpTo` 分支把它写入 `CompactRequest.custom_instructions`，其他操作忽略。
同步更新所有 `SessionRevertParams` 构造点。

### D4 `turn-diffs` 的 `from` / `to` 为 1 起始闭区间

`SessionTurnDiffsQuery` 的 `from` / `to` 最小值都是 1。`/turn-diffs` 注册改为提取
`Query<SessionTurnDiffsQuery>`：

- `from` / `to` 缺省表示不限；出现时必须 `>= 1`；
- 两者同时出现时要求 `from <= to`，否则 400 `session.invalid_request`；
- 过滤依据是响应里的 `turnIndex`（`summary.turn_index + 1`），即原始轮次号，不按过滤后数组重新编号；
- `directory` / `workspace` 按用户口径忽略，测试只覆盖 from/to；
- `/turn-diffs/summary` 契约没有 from/to，保持现状（directory/workspace 忽略）。

### D5 v1 不注册 activate

`session.setActive` 只存在于 v2 契约（internal，TUI 内部使用）。`session_http.rs` 当前在 v1/v2
循环中为 5 个端点都注册；把 `/activate` 拆出，仅注册 `/api/v2/session/{session_id}/activate`。
同步调整 `tests/plugin/http.rs` 的端点计数与 activate 用例到 v2 路径。

### D6 summarize v2 响应投影已有压缩回执字段

`CompactionCommitted` 已携带 `pre_tokens`、`messages_summarized`、`trigger`。v2 handler 把它们写入
`SessionSummarizeResponse` 的 `preTokens`、`messagesSummarized`、`trigger`（trigger 按契约映射
auto/manual）。`postTokens`、`autoCompactThreshold`、`userContext`、`compressionCount`、`reason`
当前无可靠数据来源，按契约可选语义保持缺席，不编造值。

## 文件结构

| 文件 | 改动 |
| --- | --- |
| `crates/core/contracts/context-management-contracts/src/session/session-revert/types.rs` | `SessionRevertParams` 增加 `feedback` |
| `crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_view.rs` | 可选字段无值时省略 |
| `crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_http.rs` | activate 仅注册 v2 |
| `crates/core/plugins/context-management/session-management/src/plugin/codeagent/file_backup.rs` | turn-diffs 解析并应用 from/to |
| `crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_revert.rs` | HTTP handler 透传 feedback；响应按契约返回带嵌套 `revert` 的 `Session` |
| `crates/core/plugins/context-management/session-management/src/codeagent/session_revert/session_revert.rs` | summarize 分支把 feedback 作为 custom_instructions |
| `crates/core/plugins/context-management/session-management/src/plugin/codeagent/compact_http.rs` | v2 summarize 补充 preTokens/messagesSummarized/trigger |
| `crates/core/plugins/session-controller/src/api/session.rs` | create body 按 `parentID`/`workspaceID` 解析（兼容 camelCase 别名），校验并透传 `metadata`，响应补 `workspaceID` |
| `crates/core/plugins/context-management/session-management/src/codeagent/session_meta/mod.rs`、`session_meta/session_meta/mod.rs` | 创建请求 `metadata` 逐项写入 session-meta KV（插件名 `session`） |
| 对应 tests | 新增/调整契约断言与回归用例 |

## Test Design

| 用例 | 输入 | 期望 |
| --- | --- | --- |
| 会话投影省略空可选字段 | `SessionResponse` 的 tag/fileSize/messageCount 为 None | JSON 中三个键均缺席，无显式 null |
| revert 响应契约 | HTTP `POST /session/{id}/revert` 成功 | 响应可反序列化为 `SessionRevertResponse200`（`Session`），`revert` 嵌套字段齐全，无顶层 `session` 包装，无值可选字段省略 |
| revert feedback | HTTP/服务调用 `operation=summarize` 且带 feedback | 捕获的 `CompactRequest.custom_instructions` 等于 feedback |
| turn-diffs 范围 | 两轮有文件变更的会话请求 `from=2`、`to=1`、`from=2&to=2`、`from=0`、`from=3&to=2` | 分别返回第二轮的原始 turnIndex=2、空数组、第二轮、400、400 |
| v1 activate 不存在 | 插件挂载后的路由表 | v2 activate 存在，v1 activate 不存在，总路由数为 9 |
| summarize v2 回执字段 | v2 summarize 成功 | 响应含 `messagesSummarized=2`、`trigger=manual` 等来自回执的字段 |
| create body 字段名 | 请求体带 `parentID`、`workspaceID`、`metadata`（及 camelCase 别名） | 解析到对应字段；`metadata` 非对象返回 400 |
| create metadata 持久化 | 创建会话时带 `metadata` 对象，创建返回后立即查询 | 会话详情的 `metadata` 与 session-meta KV 均包含全部键值 |

### D7 create 的 parentID / workspaceID 与 metadata

- `CreateBody` 对 `parent_id` / `workspace_id` 显式使用契约拼写 `parentID` / `workspaceID`，
  同时保留 `parentId` / `workspaceId` 别名兼容既有调用方；创建响应在 `get_workspace_id`
  可读时写入 `workspaceID`。
- `metadata` 在 HTTP 边界校验为对象（非对象 400），原始请求参数照常转交创建订阅方；会话
  元数据核心在 `on_session_created` 的等待路径里把对象字段逐项写成 `MetadataChanged` 事实
  （写入方插件名 `session`，排序位于业务插件之前，系统字段优先），因此创建返回前即可从会话
  详情/列表读到，并随转录持久化恢复。

## 风险

- 移除 v1 activate 可能影响未按契约调用 v1 的内部调用方；仓库内测试与契约都只使用 v2，按契约对齐。
- `session.revert` 响应从实现私有的包装改为契约 `Session`，按旧包装读取顶层 `session` 的调用方
  需要改为读取响应本身；回退详情字段名按契约使用 `removedMessageIds`，`diff` 为字符串。
- turn-diffs 的 `from`/`to` 精确语义在契约中只有最小值约束；采用 1 起始闭区间是最小惊讶解释。
