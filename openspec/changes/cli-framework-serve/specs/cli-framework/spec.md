## ADDED Requirements

### Requirement: Service commands run through a host-provided launcher

CLI 框架 SHALL 允许命令组注册在当前进程启动服务的命令，命令通过宿主发布的启动端口运行服务，不直接依赖宿主的启动实现。

#### Scenario: serve is registered and shown in help

- **WHEN** `cli_serve_commands` 命令组已激活，用户运行 `codeagent-core --help` 或 `codeagent-core serve --help`
- **THEN** 帮助列出 `serve` 及其 `--config-dir`、`--host`、`--port`、`--settings`、`--skip-safe-check`、`--token` 选项

#### Scenario: Launcher arguments are validated before the service starts

- **WHEN** 用户省略 `--config-dir`，或给出非回环的 `--host`、超出范围的 `--port`、空白的 `--token`
- **THEN** 命令以参数错误结束，退出码为 1，不启动服务

#### Scenario: serve reports the address and token of the started server

- **WHEN** 用户运行 `codeagent-core serve --config-dir <path>`
- **THEN** 当前进程启动与 `codeagent-server serve` 相同的本机服务，并在监听后向 stdout 写出一行 `codeagent.server.ready`，其中 `base_url` 含地址和端口，`auth.token` 为 Bearer 令牌；给出 `--token` 时该令牌就是 `--token` 的值

#### Scenario: The command result follows the stopped server

- **WHEN** 服务停止
- **THEN** CLI 呈现 `serve` 的命令结果并按该结果退出，就绪行不被改写

### Requirement: Interrupting a running command allows a graceful stop

CLI 宿主 SHALL 在收到第一次中断信号后继续等待运行中的命令提交退出结果。

#### Scenario: First interrupt lets the server drain

- **WHEN** `serve` 正在运行且宿主收到第一次 Ctrl+C
- **THEN** 服务排空并停止，命令以 0 退出

#### Scenario: Repeated interrupt forces exit

- **WHEN** 命令仍未结束且宿主再次收到 Ctrl+C
- **THEN** 宿主以退出码 2 结束进程
