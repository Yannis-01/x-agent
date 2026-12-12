## Purpose

规定会话的三个工作目录（创建目录、数据所在的项目目录、当前目录）各自的接口与边界，以及会话数据目录的推导与绝对路径约定。

## ADDED Requirements

### Requirement: 会话数据目录可查询且指向磁盘上的实际位置

`SessionApi` SHALL 提供 `get_session_data_dir(session_id)`，返回 `SessionContext::session_project_dir` 下的 `<session_id>` 子目录（即 `<data-dir>/projects/<sanitize(工作目录)>/<session_id>/`）的绝对路径；紧邻该目录的 `<session_id>.jsonl` 是同一个会话的转录。方法 SHALL 只做路径运算：不创建目录、不校验目录是否存在。

#### Scenario: 新建会话
- **WHEN** 会话以工作目录 `/work/a` 创建后调用 `get_session_data_dir`
- **THEN** 返回 `<data-dir>/projects/<sanitize(/work/a)>/<session_id>`，且该目录的父目录下存在 `<session_id>.jsonl`

#### Scenario: 未登记会话
- **WHEN** 对一个没有登记在注册表里的会话调用 `get_session_data_dir`
- **THEN** 返回 `Err(NotFound)`

#### Scenario: 工作区只有标识
- **WHEN** 会话的工作区只有 `id`、`session_project_dir` 未知（工作区表尚未落地）
- **THEN** 返回 `Err(Internal)`，与 `get_cwd` / `get_create_cwd` 的既有降级一致

### Requirement: 数据目录跟随 `cd`，但不跟随 worktree 的临时切换

`cd` SHALL 在转录迁移成功后经 `change_cwd` 同时更新当前工作目录与 `session_project_dir`，因此 `get_session_data_dir` 返回新位置；worktree 的临时切换 SHALL 只改变当前工作目录，`session_project_dir` 与数据目录保持不变。

#### Scenario: cd 之后
- **WHEN** 会话从 `/work/a` 切到 `/work/b` 且转录已迁移成功
- **THEN** `get_cwd` 返回 `/work/b`，`get_session_data_dir` 返回 `<data-dir>/projects/<sanitize(/work/b)>/<session_id>`，旧项目目录下不再留该会话的转录

#### Scenario: 当前目录被临时切走
- **WHEN** 会话的当前工作目录被切到别处而 `session_project_dir` 未变（worktree 形态）
- **THEN** `get_session_data_dir` 仍返回原数据目录

### Requirement: 三个工作目录的读取接口互不替代

`get_create_cwd` SHALL 返回创建会话时的工作目录且不随 `cd`、worktree 切换改变；`get_cwd` SHALL 返回当前工作目录；`get_session_data_dir` SHALL 是三者中唯一返回存储路径的方法。

#### Scenario: 三者取值
- **WHEN** 会话在 `/work/a` 创建、`cd` 到 `/work/b` 后依次调用三个接口
- **THEN** `get_create_cwd` 返回 `/work/a`，`get_cwd` 返回 `/work/b`，`get_session_data_dir` 返回 `/work/b` 对应的数据目录

### Requirement: 契约新增方法带缺省实现

`get_session_data_dir` SHALL 带缺省实现返回 `Err(Internal)`，使契约先合入时既有实现方与 Core 仓仍可构建。

#### Scenario: 未跟进实现
- **WHEN** 实现方没有覆盖 `get_session_data_dir`
- **THEN** 调用它返回 `Err(Internal)`，不出现编译错误
