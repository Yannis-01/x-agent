## Why

权限插件已经提供服务，用于查询可用权限模式和对规则做增删查，但用户只能通过接口调用它们。CLI 需要提供对应的命令，让用户在不启动服务的情况下查看和修改权限规则。

## What Changes

- 新增 L2 插件 cli_permission_commands，注册 permission modes、permission rules、permission add-rule、permission delete-rule 四个命令。
- 命令的请求、回复、数据端口和发布它的 PermissionHostPlugin 定义在该插件 crate 内；bootstrap 在 CLI 运行时里挂载配置插件和权限插件，并提供数据端口的实现。
- 规则的参数校验在命令组里完成，读写配置文件由权限插件完成。

## Capabilities

### Modified Capabilities

- cli-framework: 增加读取和修改权限模式、权限规则配置的命令。

## Impact

- 新 crate crates/core/plugins/interfaces-and-services/cli-permission-commands，逻辑 ID cli_permission_commands。
- crates/core/bootstrap/src/cli/command_host.rs 增加配置插件、权限插件和权限命令的挂载；所有 CLI 命令启动时都会初始化这两个插件。
- 规则默认写入项目本地配置；内置规则和启动参数里的规则不能通过这些命令修改。
