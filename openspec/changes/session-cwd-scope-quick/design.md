## Context

会话上下文（`SessionContext`）现有三个工作目录：

- `original_cwd`：创建目录，不可变（`get_create_cwd`）；
- `workspace.cwd`：当前工作目录，`cd` 与 worktree 临时切换都改它（`get_cwd`）；
- `session_project_dir`：会话数据所在的项目目录，只有 `cd`（转录迁移成功后）改它。

`session` 插件有两条写路径，语义已经在代码里分开：

| 入口 | 改 `workspace.cwd` | 改 `session_project_dir` |
|---|---|---|
| `change_cwd`（`cd`，session-meta-cwd 调用） | 是 | 是 |
| `change_worktree_cwd`（worktree 进出，session_worktree 调用） | 是 | 否 |

事件作用域（`EventScopeRegistry`）在会话登记时建立：`bind_scope(session, workspace, generation)`
把会话绑到某个 workspace 命名空间，公开事件（SSE）按这个绑定投递。现状缺陷：

1. `bind_scope` 用的是 `workspace_cwd()`（即 `workspace.cwd`）：恢复一个带活动 worktree 的会话，
   作用域绑到 worktree 路径，客户端在真实项目 workspace 下收不到该会话的事件；
2. `cd` 之后从不改绑：目录切到新项目，作用域仍停在登记目录，事件继续投到旧 workspace；
3. `EventScopeRegistry::bind_session` 对同代次内的 workspace 变更直接报错
   （`session workspace binding cannot change implicitly`），所以改绑必须显式先释放再绑定。

约束：

- `SessionContext` 属于契约仓 CodeAgentContracts，改动需跨仓 PR + Core 刷新锁文件；
- 作用域归会话所有者（`session` 插件）在登记时建立，`cd` 由 `session-meta-cwd` 负责，改绑动作
  由这个插件声明、宿主落地；
- worktree 是临时工作区：进入/退出不改真实工作目录，也不改作用域；
- 日志不写本机绝对路径。

## Goals / Non-Goals

**Goals:**

- `SessionContext` 有一个只在 `cd` 时改变的真实工作目录，worktree 进出后仍可读到。
- 会话事件作用域绑定在真实工作目录上，`cd` 成功后改绑到新目录。
- 改绑失败不影响 `cd` 结果，且不会让会话丢掉作用域。

**Non-Goals:**

- 不改查询口径：`get_cwd` / `SessionInfo.directory` 仍是当前工作目录（含 worktree）。
- 不改数据目录推导、不改转录迁移时机、不新增 wire DTO / OpenAPI / HTTP 路由。
- 不改 worktree 进出的 cwd 行为（继续走 `change_worktree_cwd`）。
- 不新增公开的“读取真实工作目录”HTTP 接口。

## Decisions

### 真实工作目录的数据来源

恢复时 `session_cwd` 与 `workspace.cwd` 同源起算：打开覆写 → 最后一次 `cd` 的
`MetadataChanged` cwd 事实 → 转录 init 记录的目录 → 当前进程目录；工作区只有 `id` 时为空路径。
新建时两者都等于创建目录。运行期只有 `change_cwd` 更新 `session_cwd`；`change_worktree_cwd`
刻意不动它，这正是 worktree 进出后仍能读到真实目录的原因。

### 作用域绑定的目录

新增 `registry::scope_cwd(context)`：优先 `session_cwd`，旧数据（空路径）回退 `workspace_cwd`。
`register_created` / `register_in_memory` / `open` 三处 `bind_scope` 都改用它。待落盘 init 的落点
（`PendingInits::defer`）仍用 `workspace_cwd`：那是登记瞬间的当前目录，与作用域无关。

### `cd` 后的改绑方式

复用现有 `EventScopeRegistry` 接口，不新增契约方法：

1. `scopes.session(session)` 加载当前绑定（“加载 session scope”）；
2. 取 `origin().session_generation` 作为代次，记住 `origin().workspace` 作为回退目标；
3. `release_session(session, generation)`；
4. `bind_session(session, new_directory, generation)` —— 同代次、新目录；
5. 第 4 步失败时用第 2 步记住的旧工作区重新 `bind_session`，并记 warn。

代次不能变：它标识“这一代会话”，改代次会让作用域的退役保护失效。`release + bind` 之间没有其他
按会话的并发写（`cd` 已按会话串行），窗口期只影响事件投递的瞬间。

### 端口与装配

业务层 `SessionMetaCwd` 新增可选端口 `CwdScopeSwitch`（`switch_workspace(session_id, directory)`），
默认不注入＝不改绑；`cd` 成功（`change_cwd` 与 session-meta 记录都完成）后、发布
`cwd_change` 之前调用它，所以目录变更事件本身已经归属新工作区。生产装配在
`plugin/codeagent/session_meta_cwd.rs`：可选依赖 `EventScopesService`，缺席（没有传输适配器）时
不改绑。测试用记录型假件，与 `RecordingEvents` 同一风格。

### 契约仓改动

`SessionContext` 追加 `pub session_cwd: PathBuf`，并更新 `change_cwd` 与 `get_create_cwd` 的文档
（“会话的四个工作目录”）。Core 侧所有 `SessionContext` 构造点（生产两处 + 测试替身若干）补字段。

## Risks / Trade-offs

- 跨仓依赖：Core 必须等契约仓变更进入默认分支后才能刷新锁文件与开 PR；本地联调用 path patch
  验证，提交前移除。
- 回退语义：作用域改绑失败时回到旧工作区，事件归属短暂落后，但会话不会失去投递通道。
- `cd` 后立刻按新目录绑定：旧 workspace 的订阅端不再收到该会话后续事件，这是期望行为（会话已经
  不属于那里）。
- 恢复时 `session_cwd` 跟随打开覆写（覆写只改当前目录时两者一致）：覆写是调用方对“会话在哪工作”
  的声明，作用域跟着它比停在旧目录更安全。

## Migration Plan

1. 契约仓 PR 合入默认分支；
2. Core 刷新 `Cargo.lock`（锁定到该提交）；
3. 部署时无需数据迁移：新字段由 create/restore 计算，旧会话恢复走回退链；作用域在下次
   `open` 或 `cd` 时自然对齐。

## Open Questions

无。
