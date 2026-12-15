## Context

就绪行契约见 CodeAgentDesign《详细设计-内核-服务与编排-01-SDK接入与服务编排》§3.4：`type` 固定为 `codeagent.server.ready`，`base_url` 为下划线命名，令牌嵌套在 `auth.token`。现有实现在 `bootstrap::cli::run_service` 中按 `sdk_mode` 启动 `LocalService` 并写出该行。CLI 框架的命令在 `CliPlugin` 的上下文中执行，该上下文只能解析自己声明过的依赖。

## Goals / Non-Goals

目标：`codeagent-core serve` 与 `--version` 一样由注册表决定是否存在，启动行为和就绪行与旧入口一致。

不做：修改就绪行格式、把其他服务启动参数或运维子命令迁入框架、在框架内实现优雅停机协议。

## Decisions

- **契约随插件放置。** `ServerLaunch`、`ServerLaunchService`、`ServerLaunchPlugin` 属于 serve 插件自身的扩展点，不进入共享契约 crate。bootstrap 作为该插件的直接消费方依赖它。
- **参数校验只有一处。** `ServerLaunch::new` 校验数据目录、回环地址、端口和 profile 路径；旧入口的参数解析和 `serve` 命令都调用它。
- **启动实现留在 bootstrap。** `ServerLaunchBackend` 由 bootstrap 实现，把请求转换成启动选项后调用 `run_service(options, sdk_mode = true, resident = false)`。插件 crate 不依赖 bootstrap。
- **就绪行由服务写出。** 命令结果在服务停止后才呈现，因此文本模式下服务停止后 stdout 多一个空行，JSON 模式下多一个结果对象。客户端按 `type` 过滤就绪行，不受影响。
- **命令用可见目录解析启动服务。** 执行上下文绑定 CLI 编排器声明的依赖，命令通过 `lease_visible` 取得 `ServerLaunchService`，不改动编排器的依赖声明。
- **Ctrl+C 两段处理。** 第一次按下时宿主继续等待命令提交退出码，服务通过既有的平台停止信号排空并以 0 退出；第二次按下以 2 强制退出。

## Risks / Trade-offs

- 服务运行期间进程内同时存在 CLI 运行时和 `LocalService` 的运行时，与旧入口在同一进程内启动服务一致，未引入新的生命周期归属。
- `serve` 会经过 `CommandBeforeExecuteEvent`。当前 Core 没有订阅者；后续加入登录类检查的监听器需要考虑 SDK 拉起的子进程没有标准输入。

## Migration Plan

`codeagent-core serve` 的参数和就绪行不变，SDK 启动器无需修改。`codeagent-server serve` 继续走旧入口。

## Validation

- `cargo test -p codeagent-plugin-cli-serve-commands`
- `cargo test -p codeagent-core --test integration product_cli::`
- `cargo test -p core-bootstrap --lib command_host`
- `python -B scripts/generate_core_plugin_catalog.py --check`
- `python -B scripts/check_ssot_layout.py`
- `python -B scripts/check_plugin_boundaries.py`
- `python -B scripts/check_test_layout.py`
- 手动运行 `codeagent-core serve --config-dir <临时目录> --port 0`，确认首行就绪信息的地址、端口和令牌可用。
