# 子代理会话查询入口设计（路径即关系）

## 1. 结论先行

父子关系**由落点直接给出**，不需要读 init、也不需要会话层的任何新字段：

```
{projects_root}/{sanitized_cwd}/          ← 项目目录
    {parent_session_id}.jsonl             ← 父会话自己的主转录
    {parent_session_id}/                  ← 父会话的会话目录
        subagents/agent-{child_session_id}.jsonl   ← 子代理会话的转录（父 = 目录名，子 = 文件名）
```

- 「在 `{sid}/subagents/` 下的 `agent-{uuid}.jsonl`」= 子会话，**父会话 ID 就是 `{sid}`**
- 因此列表只需要扫目录，详情只需要按「父会话目录 + 子会话 ID」拼路径

## 2. 决策

### D1 详情：`parentSessionId` 按路径精确定位

`GET /session/{id}?parentSessionId=P`：

1. 定位 `{P 的主转录所在项目目录}/{P}/subagents/agent-{id}.jsonl`；父会话目录同样由路径推导
   （`{project_dir}/{session_id}`，对子代理形态的父会话也成立）。
2. 文件不存在 → `404`；不用 init 记录再校验父子关系（路径就是证据）。
3. 登记表里已有该会话时直接用它（文件位置已在内存里）。
4. 不给 `parentSessionId` 时行为与今天完全一致（按会话 ID 定位，含既有兜底扫描）。

`TranscriptTarget::SubSession { session_id, parent_session_id }` 只表达「按路径定位、不回落全项目
扫描」，`BackendUnavailable` 表示该父会话目录下没有这个文件。

### D2 列表：`withSubSession` 只多一遍目录扫描

`GET /session?withSubSession=true`：

- 扫 `projects/*/*/subagents/agent-*.jsonl`，父会话 = 目录名。文件名主干必须是 UUID 形状（挡掉
  `agent-not-a-session.jsonl`），`agent-*.meta.json` 等旁路文件按扩展名挡掉；**不读 init 判身份**。
- 与主会话摘要一起过滤（scope / directory / search / 归档 / 时间窗 / workspace）、按 `updated_at`
  降序排序，最后统一 `offset` / `limit`。
- 缺省（`false` / 缺省）时候选集合与今天逐字节相同。

### D3 响应标识：`parentType` 只断言路径能证明的事

- 转录在 `{父}/subagents/` 下 → `parentType = "parent"`
- 其余（主文件）→ **省略该键**

不猜 `root` / `fork_root`：那需要 init 条目里的 `parentType`（另一批变更引入的数据），本变更不引入
对该数据的依赖。客户端判定「是不是 subsession」只需要看 `parentType == "parent"`（缺省即不是）。

### D4 契约以「带缺省实现的新方法」扩展，不改既有签名

- `SessionApi::get_sub_session`：缺省实现退化为 `get_session`（既有 36 个调用点不动）
- `TranscriptApi::list_sub_transcripts` / `TranscriptStoreBackend::list_sub_transcripts`：
  缺省实现返回空（既有实现不动）
- `SessionInfo.parent_type`、`ListSessionsParams.with_sub_session` 是结构体字段扩展，仓内构造点补齐

### D5 线上命名

沿用同组既有参数的 camelCase：`parentSessionId`、`withSubSession`；Rust 字段 `parent_session_id`、
`with_sub_session`。

## 3. 逐文件变更

### 契约仓（CodeAgentContracts，PR !86）

| 文件 | 变更 |
| --- | --- |
| `context-management-contracts/src/session/session/types.rs` | `SessionInfo.parent_type`、`ListSessionsParams.with_sub_session` |
| `context-management-contracts/src/session/session/api.rs` | 新增 `get_sub_session`（缺省委托）与文档 |
| `context-management-contracts/src/transcript/transcript/types.rs` | `TranscriptTarget::SubSession`、`SubSessionSummary` |
| `context-management-contracts/src/transcript/transcript/api.rs` | 新增 `list_sub_transcripts`（两个 trait 各一份缺省实现） |
| `core-wire/src/requests/session/mod.rs` | `SessionGetQuery.parentSessionId`、`SessionListQuery.withSubSession` |
| `core-wire/src/responses/session/mod.rs` | `Session.parentType`（inline 枚举） |

### 本仓（CodeAgentCore）

| 文件 | 变更 |
| --- | --- |
| `transcript_jsonl/lite.rs` | `scan_sub_summaries`：项目目录 → 会话目录 → `subagents/` 三级扫描（父 = 目录名） |
| `transcript_jsonl/store.rs` | `SubSession` 目标按父会话目录定位（`{父目录}/subagents/agent-{id}.jsonl`）；实现 `list_sub_transcripts` |
| `transcript_jsonl/store/shared.rs` / `transcript/transcript.rs` | 转发新方法与新目标分支 |
| `session/queries.rs` | 列表合并子代理扫描、`get_sub_session`、`parentType` 按「来自子代理扫描」判定 |
| `session/session.rs` | `SessionApi::get_sub_session` 转发 |
| `plugin/codeagent/session_http.rs` | `parentSessionId` / `withSubSession` 解析 |
| `plugin/codeagent/session_view.rs`、`session-controller/api/session.rs` | 投影 `parentType` |
| 测试支撑 | 内存后端加 `sub_parents`（模拟落点）、`SubSession` 目标与 `list_sub_transcripts` |

## 4. 边界与失败语义

- 父会话 ID / 会话 ID 非 UUID 形状 → `400`
- 父会话目录下没有该文件、或文件不属于该父会话 → `404`
- `subagents/` 目录不存在是常态（不报错）；项目目录不可读 → `IoError`（不以部分列表冒充完整列表）
- 单文件损坏 → 跳过并记 `debug`（与主扫描一致）
- 父会话的父会话：嵌套派发同样成立（父会话自己的转录也可能在祖父的 `subagents/` 下）

## 5. 依赖与基线

- 契约侧依赖 !80（`create_transcripts` 的 `parent_session_id` 参数）与 !86（本变更的 API）。
  !80 的 **Core 侧签名适配**只在「子代理会话落点」那个 Core PR 里，因此本分支基于它；等该 PR 合入
  后，本分支 rebase 到 master，并把 `Cargo.toml` 的 16 处 `rev` 删成「跟随默认分支」。
- 本变更**不**依赖那批提交里的任何 Rust 符号（`InitInfo.parent_type`、`CreateParts.parent_type`、
  `agent_session_file` 等）：只依赖 §1 的目录约定与 `subagents/` 目录本身。

## 6. 测试策略

| 层 | 用例 |
| --- | --- |
| 单元 `lite` | `subagents/` 下的转录都算子会话、父会话取目录名；非 UUID 文件名与 `.meta.json` 跳过；排序与 limit；没有 `subagents/` 或根目录不存在时为空 |
| 集成 `codeagent_session` | `get_sub_session` 命中/父不匹配 404/未知子会话 404；`with_sub_session` 合并与过滤；子代理会话带 `parentID` 与 `parentType=parent`；根会话省略 `parentType` |
| 黑盒 | 真实回环 HTTP + 真实 JSONL：`parentSessionId` 命中与 404、重启后按父定位、列表开关打开后含子会话且带 `parentType` |
| 契约 | `core-wire` 线上形状用例；`cargo check --all-targets` |
