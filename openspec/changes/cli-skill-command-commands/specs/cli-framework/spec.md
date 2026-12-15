## ADDED Requirements

### Requirement: Skill and command management commands call the catalogs in process

CLI 框架 SHALL 通过 `skills` 和 `command` 命令组提供扩展资产管理命令，命令在执行时按需挂载对应目录服务并通过进程内调用完成，不走 HTTP。

#### Scenario: Skills are listed

- **WHEN** 用户运行 `codeagent skills list`
- **THEN** 命令按需挂载技能目录、列出全部技能及来源，退出码为 0

#### Scenario: A skill is shown

- **WHEN** 用户运行 `codeagent skills show <name>`
- **THEN** 命令输出技能的定义和正文，退出码为 0

#### Scenario: A skill is deleted in a scope

- **WHEN** 用户运行 `codeagent skills delete <name> --scope project`
- **THEN** 命令从项目级目录删除技能并输出结果，退出码为 0

#### Scenario: Commands are listed through an alias

- **WHEN** 用户运行 `codeagent cmd list`
- **THEN** 命令列出全部命令定义，退出码为 0

#### Scenario: A command is deleted

- **WHEN** 用户运行 `codeagent commands delete <name>`
- **THEN** 命令删除命令定义并输出结果，退出码为 0

#### Scenario: The host has not provided the port

- **WHEN** 宿主没有发布技能或命令目录端口
- **THEN** 命令报告目录不可用，退出码为 2
