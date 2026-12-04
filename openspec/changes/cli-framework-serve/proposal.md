## Why

`codeagent-core serve` 已能启动服务并向 stdout 写出就绪行，但它是 bootstrap 里靠首参数名单分流到旧流程的入口，没有注册到 CLI 命令框架，`--help` 中看不到，也无法复用框架的参数声明和执行链。SDK 启动器依赖这一入口启动服务并取得地址和令牌。

## What Changes

- 新增 L2 插件 `cli_serve_commands`，注册 `serve` 命令，声明 `--config-dir`、`--host`、`--port`、`--settings`、`--skip-safe-check`、`--token`。
- 启动请求 `ServerLaunch`、Service 槽 `ServerLaunchService` 及发布它的 `ServerLaunchPlugin` 定义在该插件 crate 内；bootstrap 提供启动实现，调用与旧入口相同的 `run_service`。
- `codeagent-core serve` 改由 CLI 框架分发；`codeagent-server serve` 保留旧入口。
- CLI 宿主收到第一次 Ctrl+C 后等待运行中的命令结束，再次按下才强制退出，使服务可以排空。

## Capabilities

### Modified Capabilities

- `cli-framework`: 增加由命令组注册、通过宿主启动端口运行的服务命令，以及运行中命令的优雅中断。

## Impact

- 新 crate `crates/core/plugins/interfaces-and-services/cli-serve-commands`，逻辑 ID `cli_serve_commands`，加入 Core 插件清单和工作区。
- `crates/core/bootstrap/src/cli/{command_host.rs,sdk_serve.rs,cli.rs}` 挂载新插件并提供启动实现。
- 就绪行格式不变：`{"type":"codeagent.server.ready","base_url":...,"auth":{"scheme":"bearer","token":...},"pid":...,"version":...}`。
