## ADDED Requirements

### Requirement: Plugin management commands call the plugin management service in process

CLI 框架 SHALL 通过 `plugin` 命令组提供插件管理命令，命令在执行时按需挂载 `PluginManagementService` 并通过进程内调用完成，不走 HTTP。

#### Scenario: Installed plugins are listed

- **WHEN** 用户运行 `codeagent plugin list`
- **THEN** 命令按需挂载插件管理服务、列出全部范围的已安装插件，退出码为 0

#### Scenario: A plugin is installed from a marketplace

- **WHEN** 用户运行 `codeagent plugin install <plugin>@<marketplace> --scope user`
- **THEN** 命令调用服务的安装方法，输出安装的版本与范围，退出码为 0

#### Scenario: A marketplace is registered

- **WHEN** 用户运行 `codeagent plugin marketplace add <source>`
- **THEN** 命令登记市场并输出市场名，退出码为 0

#### Scenario: The data directory is busy

- **WHEN** 数据目录已被另一个进程占用
- **THEN** 命令报告目录被占用，退出码为 2

#### Scenario: The host has not provided the port

- **WHEN** 宿主没有发布插件管理端口
- **THEN** 命令报告插件管理不可用，退出码为 2
