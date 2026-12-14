## ADDED Requirements

### Requirement: MCP management commands call the MCP service in process

CLI 框架 SHALL 通过 `mcp` 命令组提供 MCP 管理命令，命令在执行时按需挂起 `McpService` 并通过进程内调用完成，不走 HTTP。

#### Scenario: Configured servers are listed

- **WHEN** 用户运行 `codeagent mcp list`
- **THEN** 命令按需挂载 MCP 客户端、列出每个服务器的状态和作用域，退出码为 0

#### Scenario: The market command is not registered

- **WHEN** 用户运行 `codeagent mcp add <mcp-id>`
- **THEN** 命令报告无法识别的子命令，退出码为 1，不连接任何服务器

#### Scenario: A server is added from JSON

- **WHEN** 用户运行 `codeagent mcp add-json <name> <json> --scope project`
- **THEN** 命令把 JSON 解析为传输定义、调用服务的添加方法并输出状态，退出码为 0

#### Scenario: A server is removed

- **WHEN** 用户运行 `codeagent mcp remove <name> --scope project`
- **THEN** 命令从该作用域移除服务器并输出移除结果，退出码为 0

#### Scenario: Every server is refreshed

- **WHEN** 用户运行 `codeagent mcp refresh`
- **THEN** 命令对每个已配置的服务器重新连接并刷新工具清单，退出码为 0

#### Scenario: The data directory is busy

- **WHEN** 数据目录已被另一个进程占用
- **THEN** 命令报告目录被占用，退出码为 2

#### Scenario: The host has not provided the port

- **WHEN** 宿主没有发布 MCP 端口
- **THEN** 命令报告 MCP 不可用，退出码为 2
