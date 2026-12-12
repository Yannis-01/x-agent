## Context

子代理在 `agent-coordination` 里有三种执行形态，全都通过 `SessionApi::create_session(session_id = agent_id, parent_session_id = 父会话)`（同步/后台）或 `SessionApi::fork_session`（继承型）得到**独立子会话**，然后 `run_agent` 驱动。因此「子代理会话」今天就是普通会话：`create_transcripts` 只收到 `(session_id, working_directory)`，路径恒为 `{project_dir}/{session_id}.jsonl`。

仓库里同时存在一条没人用的旁链路径：`append_entry` 的条目带 `isSidechain: true` + `agentId` 时写 `{session_dir}/subagents/agent-{agent_id}.jsonl`（`store/append.rs::sidechain_agent_id`），但 `codec.rs::chain_input` 把 `is_sidechain` 硬编码为 `false`、`agent_id` 硬编码为 `None`，生产没有写入者。`ForkOptions.agent_id` 是唯一的「子代理形态」入口，但也没有生产调用方传 `Some`。

三处描述互相矛盾，必须先裁决：

| 位置 | 说法 |
|---|---|
| 契约 `ForkOptions.agent_id` 注释 | `{源会话目录}/subagents/agent-{agent_id}.jsonl` |
| 实现 `store/fork.rs::target_paths` | `{目标会话目录}/subagents/agent-{agent_id}.jsonl` |
| `execute_inherited.rs` 注释 | 按「源会话目录」理解，并据此拒绝传 `agent_id` |

本变更把口径统一为「**子代理会话的转录落在父会话目录的 `subagents/` 下，文件名用子会话 ID**」；形态判据：`create_session` 看 `parent_session_id` 是否存在，`fork_session` 看既有 `agent_id` 是否给出；`parent_type` 只作为 init 条目里记录的形态结果。

## Goals / Non-Goals

**Goals:**

- 子代理会话带 `parent_type`，持久化进 init 条目（`parentType`），内存侧由本仓会话条目持有（契约的 `SessionContext` 不改字段）。
- 子代理会话的主转录落 `{project_dir}/{parent_session_id}/subagents/agent-{session_id}.jsonl`。
- 单会话定位有两级探测：`{project_dir}/{sid}.jsonl` 优先，其次 `projects/*/*/subagents/agent-{sid}.jsonl`（精确文件名）。
- 老数据（无 `parentType`、自己的主文件）读写与删除行为不变。
- 删除父会话时，`subagents/` 下的子代理转录随会话目录一并清除。

**Non-Goals:**

- 不改 `SessionResponse` 的 HTTP 字段（`parent_type` 只在 init 条目与本仓内部投影里可见）。
- 不做子会话记录的级联清理：删父会话只保证**文件**被清，子会话在内存注册表 / SQLite 里的登记可能成为孤儿，由后续变更处理。
- 不删 `isSidechain` 旁链写入分支（它写父会话目录的 `subagents/`，与子代理会话共用目录、靠文件名里的会话 ID 精确区分）。
- 不改 `list_sessions` / `list_children` 的过滤语义：`list_transcripts` 仍只扫项目目录一级的主文件，
  因此**会话列表不含**子代理会话；`list_session_ids`（`list_children` 用）则从两级目录提取 ID，包含它们。
- 不隔离工作区、不改 `run_agent` / 审批 / 事件路由。

## Decisions

### 1. `ParentType` 的取值与缺省

```rust
pub enum ParentType { Root, ForkRoot, Parent }
```

| 值 | 含义 | 落点 |
|---|---|---|
| `root` | 无父的普通会话 | `{project}/{sid}.jsonl` |
| `fork_root` | `fork_session` 派生、但本身是主会话（用户可见、可继续对话） | `{project}/{target}.jsonl` |
| `parent` | 子代理会话（派发层创建 / 继承型分叉 / 团队成员） | `{project}/{parent}/subagents/agent-{sid}.jsonl` |

`InitInfo.parent_type`（本仓投影）用 `Option<ParentType>`：`None` 表示**旧数据未记录**，此时一切按「自己的主文件」处理（与现状一致）；新建会话一定有值。不写成非 `Option` 是因为旧 init 同时存在「有 parent 但落 own file」的子代理会话，任何缺省值都会把它们误判成另一种形态。**契约的 `SessionContext` 不增字段**——落点只在创建时决定一次，恢复路径不重新创建转录。

推导规则（唯一入口 `CreateParts::from` / `ForkOptions`）：

- `create_session`：`parent_session_id.is_some()` → `Parent`，否则 `Root`。`CreateSessionParams.agent` 不参与（D11 已声明「接受但无效」）。
- `fork_session`：沿用契约既有的 `ForkOptions.agent_id` 表达形态：`Some(..)` → `Parent`（子代理），`None` → `ForkRoot`（fork 出来的主会话）。

### 2. 契约：`ForkOptions.agent_id` 保留，语义收窄为「子代理形态」

不改字段是硬约束：契约一旦增删结构体字段，Core 的构造点就会在刷新锁文件时编译失败。因此继续用既有 `agent_id`：

- `agent_id: None` → fork 出来的主会话，落自己的主文件。
- `agent_id: Some(..)` → 子代理形态，落源会话目录的 `subagents/`；文件名一律用**目标会话 ID**（按会话 ID 才能两级反查），字段值只随 `session/created` 事件透传。
- `execute_inherited.rs` 传 `Some(plan.agent_id)`（继承型子代理）；`session_fork_http.rs` / `SessionForkService` 门面不传。

`ForkOutcome` 不变。

### 3. 契约：`create_transcripts` 增加 `Option<SessionId>` 父会话参数

```rust
fn create_transcripts<'a>(
    &'a self,
    session_id: &'a SessionId,
    working_directory: &'a Path,
    parent_session_id: Option<SessionId>,   // None = 自己主文件；Some = 父会话目录的 subagents/
) -> BoxFuture<'a, Result<(), TranscriptError>>;
```

契约仓只做声明、不带实现（Rust 也没有默认参数），因此加参数是**签名级破坏**：Core 的 72 处调用点与 8 个实现方必须同批改。这是用户明确选择的取舍（要「契约只留一个入口」就必然同批合入）。

父会话目录由 `find_session_file(parent_session_id)` 定位后取父文件所在项目目录，拼 `{parent_id}/subagents/agent-{session_id}.jsonl`。父会话必然已初始化（子代理只能由已存在的会话派生），因此该探测不会落空；落空时退回 `working_directory` 推导的项目目录，并记一条 WARN。

### 4. 定位：两级精确探测

`locate_session_for_read` / `locate_session_for_write` / `plan_deletion` 的会话定位顺序：

1. 已登记会话：用登记项（路径唯一，Windows 大小写与拼写一致）；
2. `find_session_file(sid)` = `projects/*/{sid}.jsonl`（老数据、普通会话）；
3. `find_session_agent_file(sid)` = `projects/*/*/subagents/agent-{sid}.jsonl`（新的子代理会话）。

第 3 条从「扫 `{sid}/subagents/*` 取 mtime 最新」改成「两级目录 + 精确文件名」，这是本变更的核心修正：旧写法会把「`{sid}` 派生的子代理文件」当成 `{sid}` 自己的主转录（容器歧义），新写法靠文件名里的会话 ID 精确匹配消除歧义。

`session_dir_of` 相应调整：只有当 `subagents/` 的父目录名**等于** `sid`（旧 fork 形态）时才退回祖父目录；否则会话目录恒为 `{project_dir}/{sid}`（子代理会话自己的目录，用来放它派生的下一层子代理）。

### 5. 列表、删除与导出的连带影响

- `list_session_ids`：从「项目目录一级」扩到两级——`{project}/*.jsonl` 的文件名、`{project}/*/` 的目录名、`{project}/*/subagents/agent-*.jsonl` 的文件名（`agent-` 前缀与 `.jsonl` 后缀之间是会话 ID）。去重后仍是 `Vec<String>`。
- 删除子代理会话：先按两级定位找到文件 → 删文件 → 删自己的会话目录 `{project}/{sid}`（含它派生的子代理文件）。
- 删除父会话：`remove_dir_all({project}/{parent})` 天然带走 `subagents/` 下的子代理转录。**这是行为变化**：此前删父不删子文件。它与「子代理依附父会话」的语义一致，写入 Risks。
- 导出：`TranscriptTarget::Agent { session_id: parent, agent_id: child }` 的读取语义与新布局完全一致（`{parent}/subagents/agent-{child}.jsonl`），不需要改。

### 6. init 条目

`init_entry` 增加 `parentType` 字段（`"root"` / `"fork_root"` / `"parent"`），与既有 `parentSessionId` 同层。`project()` 读回 `InitInfo.parent_type`。clone 形态的 `clone_entries` 会过滤源 init，branch 形态只写基线指针，两种形态都由 `register_forked_session` 写新 init——因此 **clone 与 branch 都要写 `parentType`**。

## Risks / Trade-offs

- [删父会话会连带删除子代理转录文件] → 与「子代理依附父会话」一致，且解决了「关闭父会话清不掉子代理文件」；代价是子会话登记/DB 记录可能成为孤儿，已列为 Non-Goal 并由后续变更处理。
- [两级扫描增加目录遍历成本] → 只在「未登记会话」的定位路径上发生（重启恢复、删除、未登记读取），稳态读写走内存登记；`list_session_ids` 本来就要扫项目目录，多一层 `read_dir` 可接受。
- [契约仓改动] → `create_transcripts` 增加 `Option<SessionId>` 参数：契约仓不带实现，Rust 无默认参数，因此这是签名级破坏，**必须与 Core PR 同批合入**（用户已确认一起合）。结构体字段仍未改；本地联调用 `[patch]` 指向检出，不得提交该 patch。
- [旧数据形态判定为 `None`] → 旧子代理会话仍落自己的主文件，`parent_type` 只是不在 init 里；任何依赖 `parent_type` 的新逻辑必须先把 `None` 当成「按现状」而不是「不是子代理」。
- [跨责任田文件] → `agent-coordination/src/subagent/execute_inherited.rs` 需要改一行（传 `agent_id: Some(..)`），已获用户对本变更范围的确认。

## Test Design

| 场景 | 输入及字面量期望 | 测试 |
|---|---|---|
| 子代理会话落父目录 | `create_session(parent = Some(p))`；路径恰为 `{project}/{p}/subagents/agent-{child}.jsonl`，父亲的 `{p}.jsonl` 不含子消息 | `subagent_session_transcript_lives_under_the_parent_directory` |
| 普通会话不受影响 | `create_session(parent = None)`；路径恰为 `{project}/{sid}.jsonl` | `root_session_transcript_stays_in_the_project_directory` |
| fork 主会话 | `fork_session(agent_id: None)`；目标路径 `{project}/{target}.jsonl`，init 的 `parentType == "fork_root"` | `forked_session_transcript_stays_in_the_project_directory` |
| 继承型子代理 fork | `fork_session(agent_id: Some(..))`；目标路径 `{project}/{source}/subagents/agent-{target}.jsonl`，`parentType == "parent"` | `inherited_subagent_transcript_lives_under_the_source_directory` |
| 重启后按会话 ID 恢复 | 只留 `{p}/subagents/agent-{child}.jsonl`（无 `{child}.jsonl`）；`open_session(child)` 读到子会话历史 | `subagent_session_recovers_from_its_parent_directory` |
| 容器歧义不串味 | `{p}/subagents/` 下同时有 `agent-{p}.jsonl`（旧 fork 形态）与 `agent-{grandchild}.jsonl`；`open_session(grandchild)` 只读到 grandchild 的记录 | `subagent_lookup_matches_the_exact_session_id` |
| 老数据可读可续写 | 手写 `{sid}.jsonl`（无 `parentType`）；`open_session` 成功，后续 `append` 仍写该文件 | `legacy_transcript_without_parent_type_still_works` |
| 删除子代理会话 | 删除 child；`agent-{child}.jsonl` 与 `{project}/{child}` 目录都消失，父文件保留 | `deleting_a_subagent_session_removes_its_file_and_directory` |
| 删除父会话 | 删除 p；`{project}/{p}` 连同 `subagents/` 整体消失 | `deleting_the_parent_removes_its_subagent_transcripts` |
| 列表包含子代理会话 | `list_session_ids` 同时返回 `{p}`、`{child}`、`{grandchild}`，去重且有序 | `list_session_ids_includes_subagent_sessions` |
| 旧 fork 形态（`{sid}/subagents/`）仍可读 | 手写 `{target}/subagents/agent-a1.jsonl`；`open_session(target)` 命中 | `legacy_agent_form_transcript_still_resolves` |
