## Context

`session` 插件用进程级注册表持有每个会话的内存状态：`SessionEntry { context, log, generation, created_at_ms, permission_mode, disable_persistence, init_uuid, disposed, parent_type, write_lock }`。`disable_persistence` 为真时，创建路径不写 init 条目、`message_api::persist` 直接返回、销毁路径跳过 flush——会话确实只存在于内存。

`fork_session_inner`（`session-management/src/codeagent/session/fork.rs`）目前只有一条路径：读源会话可达视图 → 调 transcript 的 `fork_transcript`（clone 复制记录 / branch 写基线指针）→ 补写新会话 init 条目 → `SessionApi::open_session` 按恢复链登记（读盘重建内存视图）→ 发布 `session/created`。整条链路以「目标有转录文件」为前提。

契约层（CodeAgentContracts）的 `ForkOptions` 没有不落盘开关，`ForkOutcome.path` 还是必填 `PathBuf`；本仓因此无法表达「分叉产物只存在于内存」。

### 横切约定

- 契约类型在外部仓，本仓只能消费；本变更先在契约仓提 PR，再由本仓刷新锁文件。本地联调用临时路径依赖绕开未合并的契约分支，提交前必须还原。
- 日志、错误码、事件形状与已持久化转录的序列化结果都不变。

## Goals / Non-Goals

目标：所有创建会话的入口都能请求「只存在于内存」的会话；分叉路径不写任何转录文件，且分叉出来的内存会话能正常读消息、参与父子收尾。

非目标：不把静默 fork / `ephemeral` 派发形态真正接到这个开关上（正文来源仍依赖转录，属 `silent-result-summary` 的后续）；不改会话列表与转录摘要的语义（内存会话本就不在其中）；不改 HTTP 响应形状；不改数据库。

## Decisions

### 契约落点

| 位置 | 变更 | 依据 |
|---|---|---|
| CodeAgentContracts `ForkOptions` | 新增 `disable_persistence: bool`（缺省 `false`） | specs/session-fork/spec.md |
| CodeAgentContracts `ForkOutcome.path` | `PathBuf` → `Option<PathBuf>`：不落盘分叉没有文件可报，用空路径会诱使调用方把它当真实路径 | 同上 |
| CodeAgentContracts `core-wire::SessionForkRequest` | 新增可选 `disablePersistence`（`#[serde(default, skip_serializing_if)]`） | 同上 |

选择改契约而不是在 Core 里另开一条分叉入口：分叉的业务实现只有一份（`SessionApi::fork_session`），多一条入口会让「落盘 / 不落盘」两套语义各自演化。

### 不落盘分叉的复制语义

- **复制对象是模型视图**：`read_source` 读的是可达消息视图（compact 已替换其覆盖区间）。内存会话没有原始文件，`full=true` 的「保留压缩前历史」没有落盘对象可保留，因此忽略；契约注释里写明。
- **`Branch` 被拒绝**：分支形态是「新文件里写一行指向父会话的基线指针」，内存会话没有文件也就没有可共享的基线。返回 `InvalidInput`，不静默降级成 clone。
- **锚点**：沿用`revision <= cut` 的闭区间截断（与 clone 一致）。
- **重放**：新增 `lifecycle::replay_records`，把「按记录逐条重放成消息日志」从 `restored_entry` 抽出来，恢复与内存分叉共用一套规则（消息追加、init 与其他条目不入日志、带消息体却读不出消息的条目计数）。

### 登记与事件顺序

新增 `Session::register_in_memory(entry)`：只做「登记条目 + 绑定事件作用域 + 打开元数据门闩」，不写转录、不发事件；调用方登记成功后再发布 `session/created`，与落盘分叉保持同一顺序（注册表里已有可读会话，再通知订阅方）。

- `generation` / `created_at_ms` / `permission_mode` 由调用方从 `next_generation()`、时钟接缝、源 init 记录取值。
- `parent_type` 沿用分叉规则（给出 `agent_id` 即 `Parent`，否则 `ForkRoot`）：内存会话没有转录落点，父子关系只剩注册表这一份，`Registry::descendants` 靠它做父会话关闭时的连带收尾。
- `init_uuid` 为 `None`：没有落盘 init 条目，首个消息编辑的回退边界无从锚定。

### 文件结构

| 文件 | 职责 |
|---|---|
| `crates/core/plugins/context-management/session-management/src/codeagent/session/fork.rs` | 不落盘分叉主流程与内存条目构造 |
| `crates/core/plugins/context-management/session-management/src/codeagent/session/lifecycle.rs` | 抽出 `replay_records`；新增 `register_in_memory`；开放 `new_context` / `next_generation` |
| `crates/core/contracts/context-management-contracts/src/session/session-fork/api.rs` | 旧端口 `SessionForkApi::fork_session` 增加 `disable_persistence` |
| `crates/core/plugins/context-management/session-management/src/plugin/codeagent/session_fork.rs`、`session_fork_http.rs` | 旧端口转发与 HTTP 请求体映射 |
| `crates/core/plugins/session-controller/src/api/session.rs` | `POST /session` 接受 `disablePersistence` 并透传 |
| `crates/core/bootstrap/src/service/runtime_plugins/extension_sidecar_sdk.rs` | sidecar SDK 的 `create` / `session.fork` 接受 `disablePersistence`，`path` 按可空输出 |
| `crates/core/plugins/context-management/session-management/tests/codeagent_session_fork.rs` | 不落盘分叉的集成用例 |

## Test Design

| 场景 | 输入及字面量期望 | 测试 |
|---|---|---|
| 不落盘分叉 | 源会话 2 条消息 + `disable_persistence=true`：`path` 为 `None`、`copied_records == 2`、项目目录下既无 `{id}.jsonl` 也无 `{id}/`、新会话视图与源一致、`close_session` 后 `get_session` 为 `NotFound` | `an_in_memory_fork_writes_no_transcript_and_copies_the_source_view` |
| 拒绝 branch | `mode=Branch, disable_persistence=true`：`InvalidInput` 且注册表会话数不变 | `an_in_memory_fork_rejects_branch_mode` |
| 锚点截断 | 锚在第一条消息：`copied_records == 1`、视图只剩该消息 | `an_in_memory_fork_truncates_at_the_anchor` |
| 子代理形态收尾 | `agent_id=Some(...), disable_persistence=true`：关闭父会话后内存子会话也被移除 | `an_in_memory_subagent_fork_is_closed_with_its_parent` |

## Validation

契约仓：`cargo fmt --check`、`cargo check -p context-management-contracts -p core-wire --all-targets`、`cargo test -p core-wire -p context-management-contracts`。

本仓：`rustfmt --check`、`cargo clippy -p codeagent-plugin-session-management -p codeagent-plugin-agent-coordination -p codeagent-plugin-session-controller --all-targets`、`cargo test -p codeagent-plugin-session-management`（全量）、`cargo check -p core-bootstrap --all-targets`；契约 PR 合并后刷新 `Cargo.lock` 并复核。工作区全量 `cargo check --workspace --locked` 依赖被忽略的生成物，按本仓惯例交 CI。
