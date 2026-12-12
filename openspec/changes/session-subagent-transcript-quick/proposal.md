## Why

子代理会话（派发层的同步/后台子代理、团队成员、继承型分叉）今天是**普通会话**：主转录落在 `{project_dir}/{session_id}.jsonl`，与用户会话混在同一个项目目录里。这带来三个实际后果：

1. 会话列表里混入子代理会话，用户看到一堆不是自己打开的会话；
2. 删除父会话不会清理子代理转录，导出父会话也不含子代理上下文；
3. 仓库里已经存在 `subagents/agent-*.jsonl` 布局与 `isSidechain` 判定，但**生产代码没有任何写入者**（`chain_input` 硬编码 `is_sidechain: false`、`agent_id: None`），是一条死路径；同时契约注释（`{源会话目录}/subagents/...`）、实现（`{目标会话目录}/subagents/...`）与 `execute_inherited` 注释三处互相矛盾。

本次把「子代理会话」明确成一种存储形态：会话带 `parent_type` 并持久化进 init 条目，子代理会话的转录落到**父会话目录**的 `subagents/` 下，读路径按「自己的主文件 → 父目录的精确子代理文件」两级探测，老数据（无 `parentType` 的 init + 自己的主文件）继续可读可写。

## What Changes

- 契约仓 `context-management-contracts` 新增 `ParentType`（`root` / `fork_root` / `parent`），`SessionContext` 增加 `parent_type: Option<ParentType>`（`None` = 旧数据未记录）。
- 契约仓把 `ForkOptions.agent_id` 替换为 `parent_type: Option<ParentType>`：`None`（缺省）= fork 出来的主会话（落自己的主文件），`Some(Parent)` = 子代理形态（落父会话目录）。
- 契约仓把转录创建入口改为带位置：`create_transcripts(session_id, working_directory, location)`，`TranscriptLocation::{Session, Agent { parent_session_id }}`。
- 本仓 init 条目写入 `parentType`；`CreateSessionParams` 派生规则：带 `parent_session_id` → `Parent`，否则 `Root`。
- 本仓 `fork_session` 按 `ForkOptions.parent_type` 决定落点：`ForkRoot` → `{project}/{target}.jsonl`，`Parent` → `{project}/{source}/subagents/agent-{target}.jsonl`。
- 本仓转录后端：`locate_or_derive` 支持 Agent 位置；子代理会话的**按会话 ID 反查**改为两级精确匹配（`projects/*/*/subagents/agent-{sid}.jsonl`）；`session_dir_of`、`list_session_ids`、删除定位同步适配。
- 本仓 `execute_inherited` 显式传 `parent_type: Some(Parent)`（继承型子代理确实是子代理）。
- 不改变：`isSidechain` 旁链写入路径（仍写父会话目录的 `subagents/`，与子代理会话共用目录、靠文件名里的会话 ID 精确区分）、`SessionResponse` 的 HTTP 字段、`list_sessions` 的既有过滤语义。

## Capabilities

### New Capabilities

- `session-subagent-transcript`: 子代理会话的存储形态、`parent_type` 持久化与按会话 ID 的两级定位

### Modified Capabilities

（无；`transcript-jsonl` 的既有布局要求被本变更扩展，未改写原有要求）

## Impact

- 契约仓：`crates/context-management-contracts/src/session/session/types.rs`、`src/transcript/transcript/{api,types}.rs`。
- 本仓：`crates/core/plugins/context-management/session-management/src/codeagent/{session/{codec,lifecycle,fork}.rs, transcript_jsonl/{layout,store,store/{append,fork,delete}}.rs, plugin/codeagent/{session_fork,session_fork_http}.rs}`；`crates/core/plugins/execution-and-scheduling/agent-coordination/src/subagent/execute_inherited.rs`（跨责任田，需用户确认）。
- 数据：新增 `parentType` 字段（旧 init 无该字段按未记录处理）；子代理会话新增落点 `{project}/{parent}/subagents/agent-{child}.jsonl`。
- 兼容性：老会话（自己的主文件）读写行为不变；`ForkOptions.agent_id` 被替换，仓内所有调用点同步（无生产调用方传 `Some`）。
