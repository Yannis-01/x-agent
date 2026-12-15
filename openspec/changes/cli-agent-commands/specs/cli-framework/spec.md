## ADDED Requirements

### Requirement: Agent management commands call the agent catalog in process

CLI 框架 SHALL 通过 `agents` 命令组提供子代理管理命令，命令在执行时按需挂载 `SubagentCatalogService` 并通过进程内调用完成，不走 HTTP。

#### Scenario: Agents are listed

- **WHEN** 用户运行 `codeagent agents list`
- **THEN** 命令按需挂载目录、列出全部定义及来源，退出码为 0

#### Scenario: The market command is not registered

- **WHEN** 用户运行 `codeagent agents add <name>`
- **THEN** 命令报告无法识别的子命令，退出码为 1，不写入任何定义文件

#### Scenario: An agent is deleted

- **WHEN** 用户运行 `codeagent agents delete <name> --scope project`
- **THEN** 命令从项目级目录删除定义并输出结果，退出码为 0

#### Scenario: The data directory is busy

- **WHEN** 数据目录已被另一个进程占用
- **THEN** 命令报告目录被占用，退出码为 2

#### Scenario: The host has not provided the port

- **WHEN** 宿主没有发布 agent 目录端口
- **THEN** 命令报告目录不可用，退出码为 2
