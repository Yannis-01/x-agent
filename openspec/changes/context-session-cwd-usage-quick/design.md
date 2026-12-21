## Context

会话上下文有三类工作目录语义：

- `original_cwd`（创建目录，`get_create_cwd`）：创建时确定，不可变；
- `workspace.cwd`（当前工作目录，`get_cwd`）：`cd` 与 worktree 临时切换都改它；
- `session_cwd`（真实工作目录，`get_session_cwd`）：只有 `change_cwd`（`cd`）改它。

上游主线已通过 `get_session_cwd` 修正 `session-meta-cwd` 的持久 `cwd` 事实，并用
`SessionCwdChangePayload.kind` 区分 `SessionDirectory` 与 `RuntimeDirectory`，Workspace 关联
只跟随真实会话目录。本次只修正仍存在的取值混用。

## Goals / Non-Goals

**Goals:**

- 关闭事件带出关闭时的当前工作目录。
- 目录型会话的模型路由兜底跟随当前工作目录。
- 分叉继承来源会话真实工作目录，而不是创建目录或 worktree 临时目录。
- hook 会话 cwd 缓存跟随 `cwd_change` 更新。

**Non-Goals:**

- 不改 `SessionApi` 契约与 wire DTO。
- 不改 `ecosystem-compatibility` 的当前目录跟踪口径（插件扩展工具目录与项目可见性应使用当前目录）。
- 不新增跨插件真实目录服务（主线已提供 `SessionApi::get_session_cwd`）。

## Decisions

### 关闭事件 cwd 读取时机

`finish_dispose` 在 `remove_disposed_entry` 之前用 `with_entry` 读取 `workspace.cwd`，之后
仍按原流程移除条目并发布 `closed`。

### 模型路由目录兜底

`session_model_route` 在无 workspace 标识时用 `get_cwd`（当前工作目录）匹配工作区表；
工作区标识存在时仍以标识为准。会话 `cd` 后工作区关联按真实目录已切到新目录，模型路由跟随
当前目录，避免继续命中创建目录对应的旧工作区。

### 分叉继承真实工作目录

`fork_source_cwd` 优先取已登记源会话的 `get_session_cwd`；未登记源会话按转录最后一条 `cwd`
元数据事实取值，没有事实时取 init 记录目录。fork 的 `fork_in_memory` / `fork_persisted` /
`register_forked_session` 与 `created.cwd` 统一使用该目录；cd 会迁移来源转录，worktree 不
迁移转录，因此沿用真实目录时目标转录落点与 `session_project_dir` 始终一致，无需额外搬运转录。

### hook-management 缓存

`hook-management` 在注册会话生命周期监听时新增 `SessionCwdChangeEvent` 监听，把
`session/cwd_change` 的 `directory` 写入会话 cwd 缓存；`cd` 与 worktree 切换后压缩等读缓存
的路径取到当前目录。

## Test Design

| 用例 | 验证点 |
| --- | --- |
| `closed_payload_carries_the_current_working_directory` | 关闭事件 `cwd` 为会话当前目录 |
| `model_routes_match_the_current_directory_after_cd` | 无 workspace 标识的会话 `cd` 后模型路由命中新目录对应工作区 |
| `fork_inherits_the_source_real_directory_after_cd` | 来源会话 `cd` 后落盘与内存分叉的新会话 cwd、创建目录、`created.cwd` 与转录落点均为新目录 |
| `cd_then_fork_inherits_real_directory_and_close_reports_cwd`（黑盒） | 真实服务 + HTTP：`cd` 后 fork 目录与转录落点在 B，关闭事件 `cwd` 为 B |

验证命令：`cargo test -p codeagent-plugin-session-management`、`cargo test -p core-bootstrap --test integration -- session_cwd_blackbox`、
`cargo check --workspace --all-targets --locked`、`cargo fmt --check`、
`cargo clippy -p codeagent-plugin-session-management --all-targets`、
`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`。
