## Context

会话服务的生命周期只有单会话视角：

- `close_with_reason`（`codeagent/session/lifecycle.rs`）标记目标会话并走 `finish_dispose`，随后返回
  `CloseReport`。注册表里 `SessionContext::parent_session_id` 指向它的会话原样留着。
- `create` 的 `dispose_session_id`（切换场景）直接调 `Session::dispose`，同样只销毁被点名的那一个。
- `delete` 的顺序是「关闭 → 删元数据 → 删转录」，数据目录 `{projects_root}/<sanitize(cwd)>/<sid>/`
  的清除落在 `JsonlStore` 的删除事务里（`store/delete.rs`：unlink 主文件 → `remove_dir_all(会话目录)`）。

子代理会话由 `agent-coordination` 经 `create_session` 创建（`subagent/execute_sync.rs`、
`team/lifecycle.rs`），完成后不做关闭；父会话的关闭或删除也不会替它们收尾。注册表条目占着消息
视图、写锁与元数据门闩，长跑进程里只增不减。

数据目录一侧的缺口在「找不到主转录文件」：`JsonlStore::plan_deletion` 只在能定位主文件（已登记的
`state`、路径缓存、`find_session_file`、`find_session_agent_file`）时给出待删计划，一个都命不中时
认为没有东西可删，**即使数据目录还在**（`media/`、`subagents/` 里已有内容）。这类会话是真实的：
主转录先被清掉、或删除流程中断后重试时，目录都还在。

## Goals / Non-Goals

目标：

- `SessionApi::close_session` 连带关闭全部**已登记**下级会话，递归到更深层级，顺序为先子后父。
- `SessionApi::delete_session` 返回成功后，被删会话的数据目录不再存在；有没有主转录文件都成立。

非目标：

- 不改 CodeAgentContracts 仓：`SessionApi` 签名、`CloseReport` 形状、`SessionCloseReason` 变体都不变，
  下级沿用父会话的关闭原因。
- 不连带删除下级会话的元数据行：下级只被关闭，库表里的元数据与 `session/next/deleted` 事件形状不动。
- 不改 HTTP 传输层、`session-archive` 的标题等待、存储插件与数据库结构。
- 未登记的下级（重启后尚未打开、只在盘上有转录）不参与连带关闭。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 |
|---|---|---|
| crates/core/plugins/context-management/session-management/src/codeagent/session/registry.rs | `SessionEntry` 增加 `parent_type`；新增 `Registry::descendants(root)`：按 `parent_session_id` 加 `ParentType::Parent` 收集下属闭包，按层收集后反转成「深层在前、直接下级最后」 | specs/session-lifecycle/spec.md |
| crates/core/plugins/context-management/session-management/src/codeagent/session/session.rs | 新增 `close_order`（登记检查 + 后序）与 `dispose_in_order`；`dispose_tree` 供切换场景的 `dispose_session_id` 复用 | 同上 |
| crates/core/plugins/context-management/session-management/src/codeagent/session/lifecycle.rs | `close_with_reason` 先关下级再关自身；创建与恢复的条目填 `parent_type`；`create` 的 `dispose_session_id` 改走 `dispose_tree`；`delete` 文档补上数据目录保证 | 同上 |
| crates/core/plugins/context-management/session-management/src/codeagent/transcript_jsonl/layout.rs | 新增 `Layout::find_session_dir`：没有主转录文件时按会话目录名在各项目目录下定位；`find_newest` 抽出「文件/目录」判定 | 同上 |
| crates/core/plugins/context-management/session-management/src/codeagent/transcript_jsonl/store/delete.rs | `plan_deletion` 无主转录文件时回退到数据目录；`finish_deletion` 支持「没有主文件、只清目录」的计划 | 同上 |
| crates/core/plugins/context-management/session-management/tests/unit/codeagent/session/registry/tests.rs | `descendants` 的后序、自指/环防护、无关会话不受影响、`ForkRoot` 与缺 `parentType` 的会话不下探 | 同上 |
| crates/core/plugins/context-management/session-management/tests/integration/codeagent_session.rs | 连带关闭集成用例：顺序、原因、无关会话、重复关闭 | 同上 |
| crates/core/plugins/context-management/session-management/tests/unit/codeagent/transcript_jsonl/store/tests.rs | 无主转录文件时删除清掉数据目录；不误删别的会话目录 | 同上 |
| crates/core/plugins/context-management/session-management/tests/plugin/session_data_dir.rs | 真实插件栈：`delete_session` 之后该会话的数据目录消失 | 同上 |
| crates/core/bootstrap/tests/integration/session_close_delete_cleanup.rs | 回环 HTTP 黑盒：`DELETE /session/{父}` 连带关闭子代理子孙会话、清掉数据目录，无关会话与 fork 分支不受影响 | 同上 |

上表 Rust 相对路径均位于仓库根下；测试按仓库规则放在各 crate 与 `src/` 同级的 `tests/`。

### 连带关闭只覆盖派发形态的子代理会话

注册表里 `parent_session_id` 指向父会话的下级有两种，生命周期完全相反：

| 形态 | `parent_type` | 转录落点 | 与父会话的关系 |
|---|---|---|---|
| 派发形态子代理会话（`create_session` 带父会话、`fork_session` 带 `agent_id`、团队成员） | `Parent` | `{父会话目录}/subagents/agent-{sid}.jsonl` | 父会话的下属，随父会话关闭 |
| 分叉出来的分支（`fork_session` 不带 `agent_id`） | `ForkRoot` | 自己的主文件 `{sid}.jsonl` | 独立会话，父会话删了也照样能读 |
| 旧转录缺 `parentType` | `None` | 未知 | 按独立会话保守处理 |

因此 `SessionEntry` 记录 `parent_type`（创建时取派生值，恢复时取 init 条目），
`Registry::descendants` 只收 `ParentType::Parent` 的下级、也只经它们继续下探。分支会话留在注册表
里：`branch_child_survives_a_deleted_parent_with_its_own_records` 覆盖「父会话删除后分支仍能打开并
读出自己的增量」。

### 连带关闭放在关闭语义层，不放进 `dispose`

`dispose` 是「销毁这一个会话」的收尾原语，还被 `finish_dispose` 的重试路径与并发关闭复用；把
连带关闭塞进 `dispose` 会让「重试一个已被标记的会话」也去扫一遍下级，且与调用方的错误语义混在
一起。连带关闭是**关闭这个会话**的业务语义，因此：

- `Registry::descendants` 只做纯粹的查表，返回后序列表（深层在前）。
- `Session::close_order` 在关闭前取一次顺序（关闭之后注册表里已经查不到下级），未登记返回
  `NotFound`，与变更前 `close_session` 的错误语义一致。
- `Session::dispose_in_order` 按顺序销毁：下级各自快速返回失败（并发关闭、取消后的重试）不阻断，
  调用方点名会话的结果才是本次调用的结果。
- `Session::dispose_tree` = `close_order` + `dispose_in_order`，供 `create` 的 `dispose_session_id`
  （切换场景销毁旧会话）复用：旧会话的下级同样不该留在注册表里。

顺序上先子后父：下级销毁时父会话还在，订阅方（SessionEnd hook、元数据门闩）看到的是完整的
父子上下文；父会话最后销毁时，它的下级都已经撤出注册表。事件方面 `SessionClosedPayload.reason`
逐级沿用，不新增「父会话关闭」这类原因——`SessionCloseReason` 是外部契约仓的枚举，本仓无权扩展。

### 数据目录清除落在转录删除事务里

会话服务不做文件系统 IO：落盘全部经端口（`TranscriptService`、`SessionMetaService`），「数据目录
在哪儿」也是转录后端的布局知识（`Layout`）。把 `remove_dir_all` 塞进 `lifecycle.rs` 会同时破坏这两
条边界，而且对未登记的会话会话层只有 `session_project_dir` 缓存、算不出真实位置。因此：

- `Layout::find_session_dir(session_id)` 在 `projects/*` 下按目录名定位会话数据目录，多个命中取
  mtime 最新者（与 `find_session_file` 同口径）。
- `JsonlStore::plan_deletion` 在定位不到主转录文件时回退到 `find_session_dir`：目录在就给出
  「只清目录」的计划，目录也不在才是真的没有东西可删（保持返回 `None`）。
- `finish_deletion` 的主文件变成可选：没有主文件时跳过 unlink（`DeleteReport::file_removed` 报
  `Some(false)`），照常 `remove_dir_all`。栅栏与迁移锁的语义不变。
- `delete` 的文档补一句：删除成功后该会话的数据目录（`get_session_data_dir`）一并清除。管线顺序、
  元数据删除与 `session/next/deleted` 事件都不动。

删除只清该会话自己的目录：`find_session_dir` 按 `{sid}` 精确匹配目录名，同项目目录下其他会话的
目录、同名的 `.jsonl` 文件都不在删除范围内。

## Test Design

| 场景 | 输入及字面量期望 | 测试 |
|---|---|---|
| 后序闭包 | 登记 parent、child、grandchild 与一个无关会话；`descendants(parent)` 返回 `[grandchild, child]`（深层在前） | unit/codeagent/session/registry::descendants_are_collected_deepest_first |
| 自指与环 | 会话的 `parent_session_id` 指向自己、两个会话互指；`descendants` 不含根、不重复、不死循环 | unit/codeagent/session/registry::descendants_ignore_self_reference_and_cycles |
| 连带关闭 | 父会话挂 child、child 挂 grandchild，另有无关会话；关闭父会话后注册表只剩无关会话（`active_session_count() == 1`），`closed` 事件顺序为 grandchild → child → parent | codeagent_session::closing_a_session_also_closes_its_descendants |
| 关闭原因 | 以 `Switch` 关闭父会话，三条 `session/next/closed` 的 `reason` 都是 `Switch` | codeagent_session::descendants_close_with_the_parents_reason |
| 重复关闭 | 父会话连带关闭后再关闭一次：按未登记返回 `NotFound`，`closed` 事件条数不变，flush 次数不增 | codeagent_session::closing_twice_does_not_redeliver_child_closes |
| 切换场景 | `create_session` 的 `dispose_session_id` 指向挂着子会话的旧会话：旧会话与子会话都撤出注册表 | codeagent_session::switching_away_closes_the_previous_session_and_its_children |
| 分支会话幸存 | 父会话挂着 `ForkRoot` 分支与派发子代理会话，删除父会话后分支仍能 `open_session` 并读出自己的增量 | codeagent_session_fork::branch_child_survives_a_deleted_parent_with_its_own_records |
| 无主转录的删除 | 会话只建出 `{projects}/<dir>/<sid>/media/images/a.bin`（无 `.jsonl`）；`delete_transcript(.., true)` 的 `file_removed == Some(false)`，会话目录不再存在，另一会话目录仍在 | unit/codeagent/transcript_jsonl/store::deletion_removes_the_session_dir_without_a_transcript_file |
| 真实栈删除 | 真实插件栈创建会话、等转录落盘，`delete_session` 返回后 `get_session_data_dir` 的目录与 `{sid}.jsonl` 都不存在 | plugin::session_data_dir::deleting_a_session_removes_its_data_dir |
| 黑盒删除 | 回环 HTTP 建父会话、子代理会话（`parentId`）、孙会话、无关会话与 fork 分支；`DELETE /session/{父}` 后关闭事件为 grandchild → child → parent（原因 `user_request`），父会话的数据目录与主转录消失，无关会话目录与 fork 分支仍在（仍可 `GET` 会话与消息） | bootstrap::session_close_delete_cleanup::sdv_deleting_a_session_closes_subagent_children_and_removes_its_data_dir |

## Validation

`openspec validate session-close-delete-cleanup-quick --strict`；`cargo fmt -p codeagent-plugin-session-management --check`；
`cargo clippy -p codeagent-plugin-session-management --all-targets --no-deps -- -D warnings`；
`cargo check -p codeagent-plugin-session-management --all-targets --locked`；
`cargo test -p codeagent-plugin-session-management`。

工作区全量 `cargo check --workspace --all-targets --locked` 依赖被忽略的生成物
`clients/agent-client-sdk/rust/src/gen/`，本轮以目标 crate 覆盖；`python -B scripts/check_test_layout.py`
检查测试文件布局。运行记录只写忽略的 `target/`。
