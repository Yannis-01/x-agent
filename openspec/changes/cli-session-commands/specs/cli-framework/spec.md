## ADDED Requirements

### Requirement: Session commands call the session runtime in process

CLI 框架 SHALL 通过 `sessions` 命令组和 `log` 命令提供会话管理命令，命令在执行时按需挂载会话运行时并通过进程内调用完成，不走 HTTP。

#### Scenario: Sessions are listed for the current project

- **WHEN** 用户运行 `codeagent sessions list`
- **THEN** 命令按需挂载会话运行时、以当前工作目录为过滤条件列出会话，退出码为 0

#### Scenario: All sessions are listed

- **WHEN** 用户运行 `codeagent sessions list --all`
- **THEN** 命令列出所有项目的会话，退出码为 0

#### Scenario: A session is deleted

- **WHEN** 用户运行 `codeagent sessions delete <session-id>`
- **THEN** 命令删除会话并输出结果，退出码为 0

#### Scenario: A session log is packaged

- **WHEN** 用户运行 `codeagent log <session-id>`
- **THEN** 命令读取该会话的转录并以 JSON 行输出，退出码为 0

#### Scenario: The session does not exist

- **WHEN** `log` 指向的会话不存在
- **THEN** 命令报告会话不存在，退出码为 2

#### Scenario: The host has not provided the port

- **WHEN** 宿主没有发布会话运行时端口
- **THEN** 命令报告运行时不可用，退出码为 2
