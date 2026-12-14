## ADDED Requirements

### Requirement: A host-provided health check is available as a root flag

CLI 框架 SHALL 允许 Flag 命令组注册由宿主端口执行的健康检查 flag，该 flag 跳过执行前事件。

#### Scenario: The health check flag is listed

- **WHEN** Flag 命令组已激活，用户运行 `codeagent --help`
- **THEN** 帮助列出 `--health-check`

#### Scenario: The health check passes

- **WHEN** 宿主发布了健康检查端口，用户运行 `codeagent --health-check`
- **THEN** 命令在一次性目录里启动服务、确认健康端点就绪后停止服务，退出码为 0

#### Scenario: The health check reports an unhealthy service

- **WHEN** 健康探测失败
- **THEN** 原因写到 stderr，退出码为 2

#### Scenario: The health check is unavailable without the host port

- **WHEN** 宿主没有发布健康检查端口，用户运行 `codeagent --health-check`
- **THEN** 命令报告健康检查不可用，退出码为 2

### Requirement: The OpenAPI specification can be generated from the command line

CLI 框架 SHALL 提供 `generate` 命令，输出当前构建的 OpenAPI 规格。

#### Scenario: The specification is written to standard output

- **WHEN** 用户运行 `codeagent generate`
- **THEN** stdout 的命令结果包含完整 OpenAPI 规格 JSON，退出码为 0

#### Scenario: The specification is written to a file

- **WHEN** 用户运行 `codeagent generate --output <path>`
- **THEN** 规格写入该文件，命令结果报告文件路径，退出码为 0

#### Scenario: An unwritable target fails

- **WHEN** `--output` 指向的路径无法写入
- **THEN** 原因写到 stderr，退出码为 2
