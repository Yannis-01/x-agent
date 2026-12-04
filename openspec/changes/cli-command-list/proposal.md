## Why

CLI 只适配其他模块已经发布的服务接口，命令与支持的非交互命令清单保持一致。此前加入的 permission 命令组不在清单里；清单里的 plugin validate 和 -p/--print 已有可适配的接口。

## What Changes

- 移除 cli_permission_commands 插件及其在 bootstrap 中的挂载、目录登记、测试和文档。
- 新增 L2 插件 cli_plugin_commands，注册 plugin validate，命令组别名为 plugins。
- 新增 L2 插件 cli_headless_commands，注册 -p/--print；bootstrap 按服务端的方式启动服务，借用已装配的运行时提交一条提示词并等待结果。
- 命令框架允许顶层标记携带一个值，用于 -p/--print。

## Capabilities

### Modified Capabilities

- cli-framework: 顶层标记可携带一个值；命令与支持清单一致。

## Impact

- 不再提供 permission modes、permission rules、permission add-rule、permission delete-rule。
- 新 crate crates/core/plugins/interfaces-and-services/cli-plugin-commands 和 cli-headless-commands。
