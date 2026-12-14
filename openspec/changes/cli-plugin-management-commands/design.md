## Context

`PluginManagementService` 由 `plugin-management` 插件发布，服务端在 `runtime_plugins.rs` 里挂载。它的全部依赖（配置模块、技能/命令/子代理目录、MCP 客户端）都是可选的，因此可以在 CLI 进程内独立挂载。CLI 的 `plugin` 命令组目前只注册 `validate`，通过 `PluginCheckService` 端口校验包。

## Decisions

- **按需挂载由宿主完成，命令组只认端口。** `cli-plugin-commands` crate 定义 `PluginManagementHost` trait：`open(data_dir)` 返回 `PluginManagementLease`（服务 + 关闭句柄）。bootstrap 的实现用 `BuiltinPluginHost::install` 挂载 `PluginManagementPlugin`，结束时 `retire`。
- **数据目录锁在挂载前获取。** 沿用 `platform_login` 的做法：执行前 `lock_data_dir`，失败时报告 "plugin management data directory is already in use"。
- **`--scope` 解析到 `PluginScope`。** `user`、`project`、`local` 三个可安装范围；`managed` 只出现在列表里。
- **列表过滤映射。** `plugin list` 接受 `--scope`、`--builtin`、`--enabled`、`--disabled`、`--search <text>`，全部映射到 `PluginListFilter`。
- **不注册没有后端的命令。** `plugin update` 和 `plugin add` 没有对应的 Service 方法，不注册。

## Risks / Trade-offs

- 没有挂载配置模块时，`enable`/`disable` 会被服务拒绝（"settings are not available"）。这是服务的正确行为；错误原样呈现给用户。
- CLI 进程内挂载插件管理时，`reconcile` 会读取安装记录并登记已启用插件的组件。因为三个目录都没有挂载，这一步没有副作用。

## Validation

- `cargo test -p codeagent-plugin-cli-plugin-commands`
- `cargo test -p codeagent-core --test product_cli`
- `python -B scripts/check_plugin_boundaries.py`
- `python -B scripts/check_ssot_layout.py`
- `python -B scripts/generate_core_plugin_catalog.py --check`
