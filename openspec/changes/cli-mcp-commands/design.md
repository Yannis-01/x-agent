## Context

`McpService` 由 `mcp` 插件发布，服务端在 `runtime_plugins.rs` 里挂载在工具运行时和子进程执行器之后。它要求 `ToolRuntimeService` 和 `ToolSessionDiscoveryService`，两者都由 `ToolRuntimeProviderPlugin` 发布；stdio 服务器由宿主的 `LocalStdioLauncher` 启动，它需要 `SubprocessExecutorService`。

## Decisions

- **按需挂载由宿主完成，命令组只认端口。** `cli-mcp-commands` crate 定义 `McpBackend` trait：`open()` 返回 `McpLease`（服务 + 退役句柄）。bootstrap 的实现用 `BuiltinPluginHost::install` 依次挂载工具运行时、子进程执行器和 `McpPlugin`，结束时通过 `loader.retire` 按相反顺序注销。
- **数据目录锁在挂载前获取。** 沿用 `platform_login` 的做法：执行前 `lock_data_dir`，失败时报告 "mcp data directory is already in use"。
- **子进程宿主在租约期间保持存活。** `LocalSubprocessHost` 是子进程执行器的提供者；MCP 退役时它必须仍然存在，否则清理报 "subprocess provider is unavailable"。
- **`mcp add` 不注册。** 设计把它定义为"从 AI Marketplace 添加"，Core 未对接 AI Market（`McpAddSource::Market` 返回不支持）；不把命令改接到别的来源。`mcp add-json` 映射到 `McpAddSource::Config`，JSON 按 `McpTransportConfig` 解析。
- **`mcp refresh` 重新连接并刷新工具。** 对每个已配置的服务器调用 `connect` 和 `refresh_tools`，与设计"刷新所有 MCP 服务器"一致。
- **`--scope` 只接受 local、project、user。** `additional`、`enterprise`、`dynamic` 不是用户可写的范围。

## Risks / Trade-offs

- 按需挂载工具运行时只为满足 MCP 的依赖，不注册任何业务工具；MCP 服务器登记的工具进入这个临时运行时，命令结束后随租约一起退役。
- 没有挂载配置模块时，服务器配置只从项目文件和运行时登记读取，用户级配置的写入行为由 MCP 插件决定。

## Validation

- `cargo test -p codeagent-plugin-cli-mcp-commands`
- `cargo test -p codeagent-core --test product_cli`
- `python -B scripts/check_plugin_boundaries.py`
- `python -B scripts/check_ssot_layout.py`
- `python -B scripts/generate_core_plugin_catalog.py --check`
