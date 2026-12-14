## Context

`SubagentCatalogService` 由 `subagent-management` 插件发布，配置只需要用户级目录和项目级目录（`SubagentConfig::for_cwd`）。它的操作是同步的，不依赖工具运行时或模型。

## Decisions

- **按需挂载由宿主完成。** `cli-agent-commands` 定义 `AgentBackend` trait；bootstrap 用 `BuiltinPluginHost::install` 挂载 `SubagentManagementPlugin`，结束时通过 `loader.retire` 注销。
- **数据目录锁。** 与其他业务命令组一致，执行前 `lock_data_dir`。
- **`agents add` 不注册。** 设计把它定义为"从 AI Marketplace 添加"，Core 未对接 AI Market；不用服务的 `create` 改写成"创建本地定义"，避免偏离命令含义。
- **`--scope` 只接受 project 和 user。** 内置和插件来源只读，不能写入。

## Validation

- `cargo test -p codeagent-plugin-cli-agent-commands`
- `cargo test -p codeagent-core --test product_cli`
- `python -B scripts/check_ssot_layout.py`
- `python -B scripts/generate_core_plugin_catalog.py --check`
