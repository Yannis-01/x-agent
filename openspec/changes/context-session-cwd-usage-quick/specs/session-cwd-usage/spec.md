## Purpose

规定会话插件及其适配层使用会话工作目录时的取值边界：创建目录（`original_cwd` /
`get_create_cwd`）不可变；当前工作目录（`workspace.cwd` / `get_cwd`）可被 `cd` 与 worktree
临时切换改变；真实工作目录（`session_cwd` / `get_session_cwd`）只由 `cd` 改变。

## ADDED Requirements

### Requirement: Closed event carries the current working directory

`session-management/session/next/closed` 的载荷 `cwd` SHALL 是关闭时该会话的当前工作目录
（`workspace.cwd`）；会话已登记且工作区有目录时 SHALL 为 `Some`。

#### Scenario: Close a registered session
- **WHEN** 已登记会话的当前工作目录为 A 并执行关闭
- **THEN** 关闭事件载荷的 `cwd` 为 `Some(A)`

### Requirement: Model route directory fallback follows current directory

无 workspace 标识的会话在解析模型路由时 SHALL 按当前工作目录（`get_cwd`）匹配工作区；
有 workspace 标识时 SHALL 仍以标识为准。

#### Scenario: Directory session after cd
- **WHEN** 无 workspace 标识的会话创建于目录 A，随后 `cd` 到目录 B
- **THEN** 模型路由匹配目录 B 对应的工作区

### Requirement: Fork inherits the source real working directory

`fork_session` SHALL 让新会话继承来源会话真实工作目录（`get_session_cwd`）：已登记来源取
上下文，未登记来源取转录最后一条 cwd 元数据事实，没有事实时取 init 记录目录。新会话 init 的
cwd、内存分叉上下文与 `session/created` 载荷的 `cwd` SHALL 使用同一目录；SHALL NOT 使用来源
会话的创建目录或 worktree 临时当前目录。

#### Scenario: Fork after cd
- **WHEN** 来源会话创建于 A、`cd` 到 B 后执行分叉
- **THEN** 新会话的 `get_cwd`、`get_create_cwd` 与 `created.cwd` 都是 B

### Requirement: Hook session cwd cache follows directory changes

`hook-management` 的会话 cwd 缓存 SHALL 在 `session/cwd_change` 后更新为新目录，供压缩等
无法回读会话的场景使用。

#### Scenario: Directory change before compact
- **WHEN** 会话从 A 切换到 B 后触发压缩的 SessionStart
- **THEN** 压缩的 SessionStart hook 使用 B 作为会话 cwd
