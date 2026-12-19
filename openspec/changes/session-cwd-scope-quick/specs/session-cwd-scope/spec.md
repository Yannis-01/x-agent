## Purpose

规定会话真实工作目录（`SessionContext::session_cwd`）的来源与维护时机，以及会话事件作用域在
`cd` 之后的改绑语义；worktree 的临时切换只改当前工作目录，不影响真实目录与作用域。

## ADDED Requirements

### Requirement: Session context carries the real working directory

`SessionContext` SHALL 携带 `session_cwd`（会话真实工作目录）：新建时等于创建目录；恢复时取
打开覆写、最后一次 `cd` 的目录或转录 init 记录的目录；工作区只有 `id` 时为空路径。

#### Scenario: New session
- **WHEN** 以目录 A 创建会话
- **THEN** `session_cwd` 与 `original_cwd` 都是 A

#### Scenario: Restore after a directory switch
- **WHEN** 会话创建于 A、`cd` 到 B 后关闭，再以 `cwd=None` 打开
- **THEN** `session_cwd` 为 B；`original_cwd` 仍为 A

#### Scenario: Restore with an explicit override
- **WHEN** 打开会话时传入 `cwd=Some(C)`
- **THEN** `session_cwd` 与当前工作目录都是 C；`session_project_dir` 不变

### Requirement: Only cd changes the real working directory

运行期 SHALL 只有 `change_cwd`（`cd`）更新 `session_cwd`；worktree 的临时切换
（`change_worktree_cwd`）SHALL 只更新 `workspace.cwd`。

#### Scenario: Worktree switch
- **WHEN** 会话真实目录为 A，进入 worktree W（当前目录变成 W）
- **THEN** `session_cwd` 仍是 A；`get_cwd` 返回 W

#### Scenario: Directory switch while inside a worktree
- **WHEN** 会话在 worktree 中 `cd` 到 B
- **THEN** `session_cwd` 变成 B；`workspace.cwd` 也是 B

### Requirement: Session event scope binds to the real working directory

会话事件作用域 SHALL 绑定在 `session_cwd` 上（旧数据为空路径时回退当前工作目录）；`cd` 成功后
SHALL 把作用域改绑到新目录，且保持同一代次。

#### Scenario: Register with an active worktree
- **WHEN** 恢复一个真实目录为 A、当前目录为 worktree W 的会话
- **THEN** 作用域绑定到 A，不是 W

#### Scenario: Rebind after cd
- **WHEN** 会话作用域绑定在 A，`cd` 到 B 成功
- **THEN** 作用域绑定变为 B；随后的公开事件归属 B

#### Scenario: Idempotent cd
- **WHEN** `cd` 的目标就是当前目录
- **THEN** 不改绑作用域

### Requirement: Failed scope rebinding never drops the binding

作用域改绑 SHALL 在 `cd` 成功之后进行；改绑失败 SHALL 回退到原工作区并记录 warn，
SHALL NOT 让 `cd` 失败。

#### Scenario: New workspace rejected by the registry
- **WHEN** 以新目录 `bind_session` 失败
- **THEN** 用原工作区重新绑定；`cd` 仍返回成功

#### Scenario: Failed cd
- **WHEN** `cd` 因未受信任、迁移失败或 session-meta 写入失败而未完成
- **THEN** 不改绑作用域
