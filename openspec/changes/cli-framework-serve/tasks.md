## 1. serve 命令接入 CLI 框架

文件: `crates/core/plugins/interfaces-and-services/cli-serve-commands/{Cargo.toml,src/lib.rs,src/descriptor.rs,src/plugin.rs,src/plugin/factory.rs,src/server_launch.rs,tests/plugin.rs,tests/contract.rs}`，`contracts/core-plugins.json`，`crates/core/contracts/core-plugin-catalog/src/lib.rs`，`scripts/check_ssot_layout.py`，`crates/core/bootstrap/{Cargo.toml,src/cli.rs,src/cli/command_host.rs,src/cli/sdk_serve.rs,tests/unit/cli/tests/command_host.rs}`，`apps/server/tests/integration/product_cli.rs`，`docs/{cli-framework.md,plugin-boundaries.md}`。

- [x] 1.1 建立 `cli_serve_commands` crate，登记插件清单并重新生成目录。
- [x] 1.2 实现 `ServerLaunch` 校验、`ServerLaunchService`、`ServerLaunchPlugin` 和 `ServeCommandGroupPlugin`。
- [x] 1.3 写命令组测试：注册与帮助声明、参数校验、经真实编排器分发到宿主启动实现、缺少启动实现时的失败结果。
- [x] 1.4 bootstrap 提供启动实现并挂载插件；旧入口的 `serve` 参数解析复用 `ServerLaunch`。
- [x] 1.5 `codeagent-core serve` 改走 CLI 框架，更新进程级测试。
- [x] 1.6 CLI 宿主对 Ctrl+C 采用两段处理。
- [x] 1.7 更新 `docs/cli-framework.md` 与 `docs/plugin-boundaries.md`。
