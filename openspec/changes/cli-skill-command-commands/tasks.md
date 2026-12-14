## 1. skills 命令

- [x] 1.1 新增 `cli-skill-commands` crate，定义 `SkillBackend` 端口和 `SkillLease` guard。
- [x] 1.2 注册 `skills list/show/delete`，解析 `--scope`。
- [x] 1.3 命令通过端口取得 `SkillCatalogService` 并调用对应方法。

## 2. command 命令

- [x] 2.1 新增 `cli-command-commands` crate，定义 `CommandBackend` 端口和 `CommandLease` guard。
- [x] 2.2 注册 `command list/show/delete`，父命令别名 `cmd`、`commands`。
- [x] 2.3 偏好 JSON 输出时输出结构化结果，文本模式输出制表文本。

## 3. 宿主按需挂载

- [x] 3.1 bootstrap 提供 `SkillBackend` / `CommandBackend` 实现，按需挂载 `SkillPlugin` / `CommandPlugin` 并在结束时 `retire`。
- [x] 3.2 执行前 `lock_data_dir` 占锁，目录被占用时报告明确错误。

## 4. 测试与文档

- [x] 4.1 两个命令组的测试：命令注册、参数校验、服务调用与输出、端口缺失错误、租约退役。
- [x] 4.2 更新 `docs/cli-framework.md` 和 `cli-command-list` 暂不适配表。
