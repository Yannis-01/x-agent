# 设计：会话转录延迟落盘 + 列表过滤空会话

## 1. 基线事实

- `Session::create`（`codeagent/session/lifecycle.rs`）在登记注册表后立即
  `write_init_entry`：`TranscriptApi::create_transcripts`（JSONL 后端此时
  `ensure_transcript_file` 建文件）+ `append_entry(init)`。因此 `create_session` 返回时磁盘上
  已经有 `{project_dir}/{session_id}/{session_id}.jsonl`。
- 创建还会触发两条自动元数据事实，同样追加转录（因此也是创建文件的一方）：
  `session-meta-cwd` 的 `session-meta/create` 钩子写 cwd 记录，`session-meta-gitbranch` 的同一
  钩子探测并写 git 分支。
- `Transcript` 是 `TranscriptApi` 的唯一实现（`codeagent/transcript/transcript.rs`），所有转录写入
  都经它的 `append_entry`；`create_transcripts` 在业务代码里只有 `write_init_entry` 一处调用。
- `list_sessions` 的标题回退链（`queries.rs::resolve_title`）在 `custom_title` / `ai_title` /
  首条 prompt 都缺时回退到 [`DEFAULT_TITLE`] = `(session)`。
- 契约层（`CodeAgentContracts`）的 `TranscriptApi` / `TranscriptStoreBackend` 形状不改：物化只
  在实现侧完成。

## 2. 目标语义

1. `create_session` **不写盘**：init 条目登记在进程内，随「第一次真实写入」一起落盘，且 init
   恒为转录首条记录。
2. **记账类自动写入**（cwd 记录、git 分支）在会话尚未落盘时跳过，会话落盘后由第一条消息补写；
   它们不制造空会话文件。
3. **显式写入**（消息、创建时带 `title`、改标题/标签、`cd`、Worktree 进入/退出）算作用户意图，
   允许立即物化会话文件。
4. `list_sessions` 不列出标题回退到 `(session)` 的会话（即没有用户/AI 标题，也没有首条 prompt）。

## 3. 设计

### 3.1 待落盘登记表 `PendingInits`

新增 `codeagent/transcript/pending.rs`：进程级 `SessionId → PendingInit` 映射，
`PendingInit { working_directory, parent_session_id, entry }`（`EntryInput` 可克隆）。

| 方法 | 语义 |
|---|---|
| `defer(session_id, cwd, parent, entry)` | 登记待落盘的 init（同 ID 覆盖：重新登记用新落点） |
| `get(session_id) -> Option<PendingInit>` | 取副本，用于物化 |
| `is_pending(session_id) -> bool` | 会话是否还没有落盘 |
| `forget(session_id)` | 丢弃登记（创建失败、关闭收尾、删除） |
| `relocate(session_id, working_directory) -> bool` | `cd` 之后更新落点目录，返回是否命中 |

`PendingInits` 以 Cordis 服务 `codeagent.transcript.pending-init` 发布（`Service` 实现在
`plugin/codeagent/transcript.rs`，业务模块不引 SDK，与 `SessionDirectoryLookup` 同形）。
`Transcript` 把握同一份状态（字段 `pending: PendingInits`，`PendingInits` 克隆共享），并提供
`Transcript::pending_inits()` 让装配与测试拿到同一实例。

### 3.2 `Transcript` 物化

`Transcript` 新增私有 `materialize(session_id)`，在 `append_entry` 之前调用：

1. 快速路径：`pending.is_pending(session_id)` 为假直接返回；
2. 取会话初始化锁（复用 `create_transcripts` 的 `init_locks`，把现有实现拆出
   `create_selected` 后共用），串行化同一会话的物化；
3. 锁内复查登记（并发下别人已经物化就收手），`create_selected`（选型 + 建转录）后
   `backend.append_entry(init)`；
4. 成功才 `forget`；失败保留登记并原样返回错误，下一次写入重试。

init 因此恒为首条记录，调用方本条目的修订号紧随其后，与「创建时立即写 init」的修订布局一致。

### 3.3 其余转录方法对「待落盘」的语义

| 方法 | 待落盘时 |
|---|---|
| `flush` | `Ok(())`：磁盘上没有需要排空的内容（`close`/`cd` 不因此失败） |
| `relocate_transcript` | 只更新登记的落点目录（`cd` 后第一次落盘直接落在新项目目录） |
| `delete_transcript` | 先 `forget`；无后端可路由时按「没有可删转录」返回空 `DeleteReport` |
| `read_events` | 主转录按空列表返回：与「文件不存在」一致，不把路由缺失说成读取失败 |
| `list_transcripts` | 不受影响：没有文件就不会出现在列表里 |

### 3.4 会话创建与收尾

- `Session::create` → `register_created`：把 `write_init_entry` 换成 `pending.defer(...)`，
  不再有「init 写失败回滚登记」的分支。
- 创建门闩的清理闭包（失败 / Future 被取消）追加 `pending.forget`。
- `finish_dispose` 移除注册表条目后 `pending.forget`：空会话关闭后不留登记。
- `delete` 在 `delete_transcript` 前同样 `forget`（facade 侧也已幂等）。

### 3.5 记账类元数据

- `SessionMetaGitBranch::refresh` / `record`：会话待落盘（`pending.is_pending`）时直接返回
  （debug 日志），覆盖创建钩子、`session/cwd_change`、Worktree 进入/退出四个触发点。
- 插件新增 `message/created` 订阅：会话落盘后第一次消息时补写分支；`write` 内部先读当前值，
  相同即跳过，因此每轮只多一次内存投影读，不做多余的 git 探测。
- `SessionMetaCwd::record_switch`（`cd` 记账）与创建钩子同样在待落盘时跳过；插件新增
  `message/created` 订阅，按「读当前 cwd 记录 → 与新目录比对」补写。
- 两个插件新增 `.require::<PendingInits>()`。

### 3.6 列表过滤

`queries.rs::Listed::passes` 增加一条硬规则：`self.title() == DEFAULT_TITLE` 的会话不通过。
这与「没有用户/AI 标题、也没有首条 prompt（即没有任何用户消息）」等价，也是空会话的定义。
`get_session` 按 ID 查询不受影响；`search` 也不会命中这些会话（它们不在结果集里）。

## 4. 取舍与影响

- **空会话关闭后不复存在**：磁盘上没有东西，`open_session` 对它就返回 `NotFound`（此前能恢复
  出只有 init 的空会话）。这是「空会话不落盘」的直接推论。
- **转录后端错误的暴露时点后移**：后端不可用 / IO 失败从「create 报错」变成「第一次写入报错」。
- **空会话不能派生**：`fork_session` 的源没有转录文件，返回转录错误（此前能派生出空会话）。
- **记账元数据的写入时点后移**：新建会话的 cwd 记录与 git 分支在第一条消息之后才出现；期间
  `cd`/Worktree 事件也会跳过记账，由第一条消息补写。
- 不新增用户可见配置；不改契约、数据库、事件名与 HTTP 形状。

## 5. 文件结构

| 文件 | 改动 |
|---|---|
| `codeagent/transcript/pending.rs` | 新增 `PendingInits` + `PendingInit` |
| `codeagent/transcript/mod.rs` | 导出 `PendingInits` |
| `codeagent/transcript/transcript.rs` | `pending` 字段、`materialize`、`create_selected` 抽取、各方法待落盘语义、`pending_inits()` |
| `codeagent/session/session.rs` | `SessionInner.pending`、`Session::new` 入参 |
| `codeagent/session/lifecycle.rs` | create 改为登记、门闩清理与 dispose/delete 收尾 |
| `codeagent/session/queries.rs` | 列表过滤默认标题会话 |
| `codeagent/session_meta_cwd/session_meta_cwd.rs` | 记账写入跳过待落盘 + `on_session_message` |
| `codeagent/session_meta_gitbranch/session_meta_gitbranch.rs` | 同上 |
| `plugin/codeagent/transcript.rs` | 实现 `Service for PendingInits` 并 `provide` |
| `plugin/codeagent/session.rs` | 注入 `PendingInits` |
| `plugin/codeagent/session_meta_cwd.rs` | 注入 + `message/created` 订阅 |
| `plugin/codeagent/session_meta_gitbranch.rs` | 注入 + `message/created` 订阅 |
| `crates/core/bootstrap/src/service/default_plan.rs` | transcript 条目 `provides`，session / session-meta-cwd 条目 `requires` |
| `tests/**` | 见 tasks.md |

## 6. 验证思路

- 单元：`PendingInits` 的 defer/get/forget/relocate；`Transcript` 物化的首条记录是 init、
  并发写入只物化一次、物化失败可重试；`Listed::passes` 的默认标题过滤。
- 集成：`create_session` 后目录里没有文件；第一条消息后文件里 init 为首条；空会话关闭后
  `open_session` → `NotFound`；`cd` 后第一条消息落在新项目目录；`create_transcripts` 不被
  create 调用（用内存后端记录 `created()` 断言）。
- 插件：`message/created` 触发 cwd/分支补写；待落盘时创建钩子不写。
