## 1. agents 命令

- [x] 1.1 新增 `cli-agent-commands` crate，定义 `AgentBackend` 端口和 `AgentLease` guard。
- [x] 1.2 注册 `agents list/show/add/delete`，解析 `--scope`、`--description`、`--system-prompt`、`--tools`、`--model`、`--color`。
- [x] 1.3 命令通过端口取得 `SubagentCatalogService` 并调用对应方法。

## 2. 宿主按需挂载

- [x] 2.1 bootstrap 提供 `AgentBackend` 实现，按需挂载 `SubagentManagementPlugin` 并在结束时 `retire`。
- [x] 2.2 执行前 `lock_data_dir` 占锁，目录被占用时报告明确错误。

## 3. 测试与文档

- [x] 3.1 命令组测试：命令注册、参数校验、服务调用与输出、端口缺失错误、租约退役。
- [x] 3.2 更新 `docs/cli-framework.md` 和 `cli-command-list` 暂不适配表。
