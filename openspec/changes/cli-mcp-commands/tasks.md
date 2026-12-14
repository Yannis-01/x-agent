## 1. MCP 命令

- [x] 1.1 新增 `cli-mcp-commands` crate，定义 `McpBackend` 端口和 `McpLease` guard。
- [x] 1.2 注册 `mcp list/get/add/remove/add-json/refresh`，解析 `--scope`、`--version`。
- [x] 1.3 命令通过端口取得 `McpService` 并调用对应方法，结果用 `CommandResult` 输出。

## 2. 宿主按需挂载

- [x] 2.1 bootstrap 提供 `McpBackend` 实现，按需挂载工具运行时、子进程执行器和 `McpPlugin`，结束时按相反顺序 `retire`。
- [x] 2.2 执行前 `lock_data_dir` 占锁，目录被占用时报告明确错误；子进程宿主在租约期间保持存活。

## 3. 测试与文档

- [x] 3.1 命令组测试：命令注册、参数校验、服务调用与输出、端口缺失错误、租约退役。
- [x] 3.2 更新 `docs/cli-framework.md` 和 `cli-command-list` 暂不适配表。
