## Why

会话的真实工作目录在上下文里没有独立字段：`workspace.cwd` 是工作区当前的目录，`original_cwd`
是创建目录，`session_project_dir` 是数据目录。worktree 进入/退出走 `change_worktree_cwd`
（只改 `workspace.cwd`），所以进入 worktree 之后，会话事件作用域绑定的目录随之变成 worktree
路径，公开事件（SSE）被投到临时工作区；`cd` 之后作用域又完全不改绑，仍停在登记时的目录。两处
叠加的结果是「会话归属哪个 workspace」与实际工作目录长期不一致，客户端在正确的 workspace 下
收不到属于自己的事件。

## What Changes

- 契约 `SessionContext` 新增 `session_cwd`（会话真实工作目录）：
  - 新建取创建目录；恢复取打开覆写、最后一次 `cd` 的目录或转录 init 记录的目录；
  - 运行期只有 `change_cwd`（`cd`）改它，`change_worktree_cwd`（worktree 进出）只改
    `workspace.cwd`；
  - 工作区只有 `id` 时为空路径，与既有 `TODO(workspace-table)` 口径一致。
- 事件作用域绑定改用 `session_cwd`：登记（create / open / 内存登记）时的 `bind_scope` 不再随
  worktree 漂移。
- `session-meta-cwd` 的 `cd` 成功后新增一次作用域改绑：业务层声明
  `CwdScopeSwitch::switch_workspace(session, directory)`，生产实现读宿主
  `EventScopeRegistry`，先 `release_session` 再以同代次 `bind_session` 到新目录（注册表拒绝
  同代次隐式改绑），失败时回退原工作区并记 warn。
- 契约仓（CodeAgentContracts）同步新增字段与文档，Core 刷新锁定提交。

## Capabilities

### New Capabilities

- `session-cwd-scope`：会话真实工作目录的来源、维护时机，以及事件作用域在 `cd` 后的改绑语义。

### Modified Capabilities

无已发布的 openspec 条目（`openspec/specs/` 尚未初始化）。

## Impact

- 契约仓 `context-management-contracts`：`SessionContext` 新增字段（`session/session/types.rs`），
  `change_cwd` / `get_create_cwd` 文档更新（`session/session/api.rs`）。
- `crates/core/plugins/context-management/session-management`：
  - `codeagent/session/{registry,lifecycle}.rs`：新增 `scope_cwd`，create / restore / `cd` 维护
    `session_cwd`，三处 `bind_scope` 改用真实目录；
  - `codeagent/session_meta_cwd/**`：新增 `CwdScopeSwitch` 端口与 `cd` 成功后的改绑调用；
  - `plugin/codeagent/session_meta_cwd.rs`：可选依赖 `EventScopesService`，实现改绑与失败回退；
  - `tests/**`：会话上下文构造点补字段，新增作用域改绑与真实目录维护的用例。
- 不使用新字段的既有行为不变：查询返回的当前目录仍是 `workspace.cwd`，数据目录仍按
  `session_project_dir` 推导，wire DTO / OpenAPI / HTTP 路由不动。
