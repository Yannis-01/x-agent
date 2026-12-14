## Context

设计仓的 CLI 规格把 `--health-check` 定义为"验证 CLI 二进制可正常启动"，把 `generate` 定义为"生成 OpenAPI 规格文档"。两者都是一次性执行，不依赖用户的会话或数据目录内容。

## Decisions

- **健康检查通过宿主端口执行。** Flag 命令组不认识 `LocalService`。它在 crate 内定义 `HealthCheckService` 和 `HealthCheckBackend`，bootstrap 在挂载命令组前把 `product_releases::health_check` 发布到这个槽。没有发布时命令报告"健康检查不可用"，退出码 2。
- **健康检查使用一次性目录。** 现有实现在临时目录里启动服务并探测 `/health`，不碰用户的常驻目录，也不和运行中的共享宿主争锁。
- **`generate` 默认写到 stdout。** 省略 `--output` 时规格 JSON 直接进入命令结果，`--output-format json` 下它是 stdout 上的结构化结果。给出 `--output` 时写到文件，命令结果只报告路径。
- **规格导出复用 `core_openapi::export_openapi`。** 它已经合并 v1、v2 和内部契约，CLI 不重新拼装。
- **两个命令都不进入执行前事件。** `PUBLIC_COMMAND_IDS` 加入 `flag.health_check`；`generate` 是子命令，正常走执行前事件，但它不依赖登录，监听器不会终止它。

## Risks / Trade-offs

- `--health-check` 要启动一次完整服务，耗时在秒级。设计把它定义为安装器调用的诊断命令，不在交互启动路径上，可以接受。
- `generate` 的 JSON 体积较大。写到 stdout 时和文本模式共用一个通道，JSON 模式下外层再包一层 `CommandResult`；调用方按 `data` 字段取规格。

## Validation

- `cargo test -p codeagent-plugin-cli-flag-commands`
- `cargo test -p codeagent-plugin-cli-system-commands`
- `cargo test -p codeagent-core --test product_cli`
- `python -B scripts/generate_core_plugin_catalog.py --check`
- `python -B scripts/check_ssot_layout.py`
