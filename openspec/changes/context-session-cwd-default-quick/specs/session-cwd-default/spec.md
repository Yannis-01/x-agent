## Purpose

规定会话工作目录的唯一来源：`cwd`。`directory` 缺省时回退 `process.cwd()`；工作区标识是契约保留
字段，只记录与回显，不参与目录定位。

## ADDED Requirements

### Requirement: cwd is the only directory source

会话当前工作目录 SHALL 只由 `cwd` 表达：创建取 `directory`，缺省回退 `process.cwd()`；恢复取
转录 init 记录或 cwd 元数据事实，都没有时回退 `process.cwd()`。系统 SHALL NOT 依据工作区标识
反查目录。

#### Scenario: Create without directory

- **WHEN** 调用 `sessions.create` 不传 `directory`
- **THEN** 会话目录是服务进程的当前目录
- **AND** 创建时的工作目录与数据所在项目目录由该目录推导

#### Scenario: Create with only a workspace id

- **WHEN** 调用 `sessions.create` 只传 `workspace`、不传 `directory`
- **THEN** 创建成功，会话目录是服务进程的当前目录
- **AND** 响应与转录 init 条目记录该工作区标识，但它不改变目录

#### Scenario: Restore a transcript with only a workspace id

- **WHEN** 打开一个转录 init 条目只有 `workspaceId`、没有任何目录的会话
- **THEN** 恢复出的当前目录与创建时的工作目录都是服务进程的当前目录
- **AND** `session_project_dir` 由它推导，不为空
- **AND** `StateRestored` 事件的 `cwd` 是同一个目录

### Requirement: Missing registered cwd falls back to the process cwd

登记值缺席时（更早版本或手工登记的条目），读取链路 SHALL 回退 `process.cwd()`，SHALL NOT 返回
空路径，也 SHALL NOT 断言「工作区表尚未落地」。

#### Scenario: Read a session whose registered cwd is absent

- **WHEN** 已登记会话的 `workspace.cwd` 为空
- **THEN** `get_cwd` / `get_create_cwd` / `get_session_data_dir` / `change_cwd` 的旧值都回退
  服务进程的当前目录
- **AND** `get_workspace` 如实返回 `cwd` 为空，不合成目录

## REMOVED Requirements

### Requirement: Workspace table lookup fills the session cwd

**Reason**：设计中没有工作区表，也没有 `root_path` 与会话主工作目录的映射；`workspace` 是契约保留
字段、「当前不参与定位」。原行为（只给工作区标识时创建失败、恢复得到空目录、读取报
`workspace table lookup is not implemented`）属照 TODO 推测出来的实现，予以删除。

**Migration**：需要指定目录的调用方显式传 `directory`；只传工作区标识时按 `process.cwd()` 处理。
