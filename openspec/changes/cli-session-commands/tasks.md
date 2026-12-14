## 1. sessions / log 命令

- [x] 1.1 新增 `cli-session-commands` crate，定义 `SessionBackend` 端口和 `SessionLease` guard。
- [x] 1.2 注册 `sessions list [--all]`、`sessions delete <id>`、`log <session-id>`。
- [x] 1.3 命令通过端口调用会话服务与转录接口。

## 2. 宿主按需挂载

- [x] 2.1 bootstrap 提供 `SessionBackend` 实现，按需挂载 `Transcript` → `TranscriptJsonl` → `SessionMetaPlugin` → `SessionPlugin`，结束时逆序 `retire`。
- [x] 2.2 执行前 `lock_data_dir` 占锁，目录被占用时报告明确错误。

## 3. 测试与文档

- [x] 3.1 命令组测试：命令注册、参数校验、服务调用与输出、端口缺失错误、租约退役。
- [x] 3.2 更新 `docs/cli-framework.md` 和 `cli-command-list` 暂不适配表。
