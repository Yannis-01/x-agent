## Why

上一批变更（`session-subagent-transcript-quick`）把子代理会话的转录落到父会话目录的 `subagents/` 之下，并让会话列表不再混入它们。眼下会话的 **HTTP 查询侧**缺少与之配套的能力：

1. `GET /session/{sessionID}` 没有表达父子关系的入口。子代理会话现在只能靠「按会话 ID 全量扫描 `projects/*/*/subagents/`」这种兜底定位读到（`locate_session_for_read` 的第二级），既无法断言「这条会话确实是某个父会话的子代理会话」，客户端传错父会话也不会暴露；每次查询还要扫一遍全部项目目录。
2. `GET /session` 没有开关能列出子代理会话（这是上一批的既定行为，应当保留），于是「在某个父会话下看看它派发过哪些子代理会话」在 API 上做不到。
3. 列表项的 `parentID` 不足以说明「是不是 subsession」：`fork_session` 派生出来的主会话同样有 `parentID`，但它不是子代理会话。
4. 子代理会话的 `fileSize` / `messageCount` 恒为 `null`：`transcript_summary` 依赖 `list_transcripts`，而摘要扫描只覆盖 `projects/*/*.jsonl`。

## What Changes

- 契约（`CodeAgentContracts`）：
  - `ListSessionsParams` 新增 `with_sub_session: Option<bool>`（缺省 `None` = 不列子代理会话）。
  - `SessionInfo` 新增 `parent_type: Option<ParentType>`（复用既有 `ParentType`；`None` = 未记录）。
  - 转录端口新增 `TranscriptTarget::SubSession { session_id, parent_session_id }` 与 `SubSessionSummary`，并以**带缺省实现**的新方法 `list_sub_transcripts(limit)` 暴露子代理会话摘要（不改既有 `list_transcripts` 签名）。
  - `SessionApi` 新增**带缺省实现**的 `get_sub_session(session_id, parent_session_id)`（缺省退化为 `get_session`，既有实现与调用点不受影响）。
- 契约传输层（`core-wire`）：`SessionGetQuery` 加 `parentSessionId`；`SessionListQuery` 加 `withSubSession`；`Session` 响应加 `parentType`（`root` / `fork_root` / `parent`）。
- 契约导出（`core-openapi`）：随 `core-wire` 类型自动生效，刷新 `contracts/openapi/*.json` 与 Rust SDK 生成物。
- 本仓（`session-management`）：
  - `GET /session/{id}?parentSessionId=P`：按 `{父会话所在项目目录}/{P}/subagents/agent-{id}.jsonl` 精确定位子代理会话，定位不到或不属于 `P` 时 404。
  - `GET /session?withSubSession=true`：在同一次扫描里额外收集子代理会话的摘要，与主会话合并后统一过滤、排序、分页。
  - 会话响应投影 `parentType`；子代理会话的 `fileSize` / `messageCount` 不再为空。
  - 已登记会话在注册表条目里记录 `parent_type`，使运行中的子代理会话也能返回 `parentType`。

## Capabilities

### New Capabilities

- `session-subagent-query`: 按父会话查询子代理会话（详情精确定位）与在会话列表中选择性列出子代理会话，并在响应里用 `parentType` 标识形态。

### Modified Capabilities

（无；`session-subagent-transcript` 的落点与列表默认行为保持不变。）

## Impact

- 契约仓：`crates/context-management-contracts/src/session/session/{types,api}.rs`、`crates/context-management-contracts/src/transcript/transcript/{types,api}.rs`、`crates/core-wire/src/{requests,responses}/session/mod.rs`。
- 本仓：`crates/core/plugins/context-management/session-management/src/{codeagent/{session/{queries,lifecycle,session},transcript,transcript_jsonl/{layout,lite,store,store/shared}},plugin/codeagent/{session_http,session_view}}`、`crates/core/contracts/core-openapi`（导出）、`contracts/openapi/*.json`、`clients/agent-client-sdk/rust/src/gen/*`。
- 兼容性：两个新参数均可选；`withSubSession` 缺省 `false` 时列表行为与响应字段集合完全不变（只多一个可能被省略的 `parentType`）。旧数据没有 `parentType` → 省略该键。
- 数据：无格式变更（`parentType` 已在 init 条目里，上一批已写入）。
