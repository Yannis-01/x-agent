## Purpose

规定会话重新打开与会话查询时的当前工作目录来源：以转录里的 cwd 元数据事实为准，init 条目只
表示创建时目录；没有事实的旧转录保持既有回退。

## ADDED Requirements

### Requirement: Reopening a session restores its last working directory

`SessionApi::open_session` SHALL 把转录里最后一次 cwd 元数据事实
（`type=system`、`subtype=metadata_changed`、`plugin_name=session-meta-cwd`、`name=cwd`、
非删除的字符串值）作为恢复后的当前工作目录。`get_create_cwd` 与 `original_cwd` SHALL 始终取
init 条目的目录，不随 `cd` 改变。

#### Scenario: Reopen after a directory switch
- **WHEN** 会话先创建于目录 A，`cd` 到 B 后关闭，再以 `cwd=None` 打开
- **THEN** 恢复后的 `get_cwd` 为 B；`get_create_cwd` 仍为 A

#### Scenario: Explicit cwd override wins
- **WHEN** 会话最后目录为 B，打开时传入 `cwd=Some(C)`
- **THEN** 当前目录为 C；创建时目录仍为 A；数据目录仍按磁盘事实（B）推导

#### Scenario: No cwd fact
- **WHEN** 转录只有 init 条目（旧数据），目录为 A
- **THEN** 当前目录回退为 A；行为与变更前一致

#### Scenario: cwd fact removed
- **WHEN** 最后一条 cwd 事实是删除（`deleted=true`）
- **THEN** 当前目录回退到 init 条目记录的目录

### Requirement: Restored data directory follows the on-disk location

恢复后的 `session_project_dir`（`get_session_data_dir` 的推导基础）SHALL 按最后一次 cwd 事实
推导；没有 cwd 事实时取 init 记录目录。显式 `cwd` 覆写 SHALL NOT 改变数据目录。

#### Scenario: Data directory after reopen
- **WHEN** 会话 `cd` 到 B 后关闭并重新打开
- **THEN** `get_session_data_dir` 指向 B 对应项目目录下的会话目录

### Requirement: Unregistered session queries use the same directory source

未登记会话的 `list_sessions`、`get_session`、`get_sub_session` SHALL 以 session-meta 投影里的
非空 `cwd` 字符串作为会话 `directory`；没有该字段时回退 init 条目目录。已登记会话继续使用注册表
的当前目录。

#### Scenario: Detail of an unregistered switched session
- **WHEN** 会话已 `cd` 到 B 且未在本进程登记，查询详情
- **THEN** 响应里的 `directory` 为 B

#### Scenario: Legacy metadata without cwd
- **WHEN** 会话元数据里没有 `cwd` 字段
- **THEN** `directory` 取 init 条目目录
