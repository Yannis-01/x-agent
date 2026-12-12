## Purpose

规定 `cd` 目标目录的解析规则，以及解析结果在会话状态、session-meta、转录项目目录、事件与响应里的取值一致性。

## ADDED Requirements

### Requirement: cd resolves the target directory

`cd` SHALL 在校验阶段把合法的绝对目标目录解析成不含 `.` / `..` 的规范写法：按字面消解 `.` 与 `..`（不跟随符号链接、不改盘符与大小写），字面结果不是现存目录时 SHALL 退回真实路径（解析符号链接并去掉 Windows 的 `\\?\` 前缀）。解析结果 SHALL 一致地用于信任判定、会话当前工作目录、session-meta 的 `cwd`、转录项目目录、`session/cwd_change` 事件与响应里的 `directory`。

#### Scenario: Parent directory

- **WHEN** 会话在 `.../parent/child`，调用 `cd` 传 `.../parent/child/..`
- **THEN** 响应的 `directory` 与 `session.directory` 是 `.../parent`
- **AND** session-meta 的 `cwd`、迁移目标与事件 `directory` 同为 `.../parent`

#### Scenario: Same directory written with `..`

- **WHEN** 会话已在 `.../to`，调用 `cd` 传 `.../to/../to`
- **THEN** 幂等成功：不 flush、不迁移、不重复写 session-meta、不发事件
- **AND** 响应的 `directory` 是 `.../to`

#### Scenario: Lexical result is not an existing directory

- **WHEN** 目标写成符号链接目录的上一级，字面结果不是现存目录
- **THEN** 退回真实路径，会话工作目录落在真实父目录上

### Requirement: Relative paths stay rejected

`cd` SHALL 继续把相对路径按 `InvalidDirectory` 拒绝（HTTP 400，`session.invalid_request`），且 SHALL NOT 改变会话工作目录、SHALL NOT 触碰转录。

#### Scenario: Relative path

- **WHEN** 调用 `cd` 传 `../` 或 `relative-dir`
- **THEN** 返回 400 且会话工作目录不变
