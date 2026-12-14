## ADDED Requirements

### Requirement: Model and update commands call the catalog and update facade in process

CLI 框架 SHALL 通过 `models` 和 `update` 命令提供模型列表与版本升级，命令在执行时按需挂载对应服务并通过进程内调用完成，不走 HTTP。

#### Scenario: Configured models are listed

- **WHEN** 用户运行 `codeagent models`
- **THEN** 命令列出已配置的 provider 及其模型，退出码为 0

#### Scenario: An update is checked and installed

- **WHEN** 用户运行 `codeagent update` 且发布端点提供了新版本
- **THEN** 命令下载并安装更新，输出已安装版本，退出码为 0

#### Scenario: The build is current

- **WHEN** 用户运行 `codeagent update` 且没有可用更新
- **THEN** 命令报告已是最新，退出码为 0

#### Scenario: No update source is configured

- **WHEN** 构建没有配置发布端点
- **THEN** 命令报告没有配置更新源，退出码为 0

#### Scenario: The flag aliases run the same command

- **WHEN** 用户运行 `codeagent --update` 或 `codeagent --upgrade`
- **THEN** 命令执行与 `codeagent update` 相同的更新流程

#### Scenario: The host has not provided the port

- **WHEN** 宿主没有发布模型目录或更新 facade 端口
- **THEN** 命令报告服务不可用，退出码为 2
