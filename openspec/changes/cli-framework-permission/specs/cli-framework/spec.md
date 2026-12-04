## ADDED Requirements

### Requirement: Permission modes and rules are available from the command line

CLI 框架 SHALL 提供列出权限模式、列出权限规则、新增规则和删除规则的命令，并通过宿主提供的数据端口访问权限数据。

#### Scenario: The commands appear in help

- WHEN 用户运行 codeagent-core --help
- THEN 帮助列出 permission modes、permission rules、permission add-rule 和 permission delete-rule

#### Scenario: Arguments are checked before permission data is touched

- WHEN 新增或删除规则时缺少 --tool 或 --behavior，或者 --behavior、--source 的取值无效
- THEN 命令以参数错误结束，退出码为 1，不读写配置文件

#### Scenario: A rule is added to the configuration file

- WHEN 用户运行 permission add-rule，指定工具名、行为和可编辑的配置来源
- THEN 规则写入对应的配置文件，随后 permission rules 能列出这条规则

#### Scenario: A rule is removed from the configuration file

- WHEN 用户运行 permission delete-rule，规则与配置文件里的写法一致
- THEN 规则从配置文件删除；规则不存在时命令以运行故障结束

#### Scenario: Modes are listed

- WHEN 用户运行 permission modes 且不带会话和工作目录
- THEN 命令列出 default 模式
