## Why

设计清单的 UC-CLI-01 把 `--health-check` 和 `generate` 列为版本与诊断类、规格生成类的一次性命令。`health_check` 已经在 bootstrap 里实现，供安装器验证候选进程；`core_openapi::export_openapi` 也已经存在。两者都没有注册到 CLI 命令框架，用户只能通过 SDK 启动器或独立二进制使用。

## What Changes

- Flag 命令组注册 `--health-check`，通过新的 `HealthCheckService` 端口由宿主执行探测；bootstrap 把 `product_releases::health_check` 发布到这个端口。
- 新增 L2 插件 `cli_system_commands`，注册 `generate [--output <path>]`，把 OpenAPI 规格写到文件或 stdout。
- `--health-check` 和 `--version`、`--help` 一样跳过执行前事件：它是诊断命令，不触发登录或确认。

## Capabilities

### Modified Capabilities

- `cli-framework`: 增加诊断 flag 和规格生成命令。

## Impact

- 新 crate `crates/core/plugins/interfaces-and-services/cli-system-commands`，逻辑 ID `cli_system_commands`，加入 Core 插件清单和工作区。
- `crates/core/bootstrap/src/cli/command_host.rs` 发布健康检查端口并挂载新命令组。
- `docs/cli-framework.md` 增加两个命令的说明。
