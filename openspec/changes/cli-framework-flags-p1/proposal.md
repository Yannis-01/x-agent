## Why

现有 CLI 接入只对首参数做固定分类，无法验证设计要求的命令组动态注册、帮助生成和可扩展执行链。本次先完成 CLI 框架，用 `FlagCommandGroupPlugin` 的版本和帮助命令打通真实闭环，再逐组讨论业务命令。

## What Changes

- 分别实现 L0 通用插件 `CmdlineHostPlugin` 和 `CliPlugin`，各自拥有独立的 Rust crate。
- 在独立的 L2 crate 实现 `FlagCommandGroupPlugin`，通过注册表注入版本和帮助命令。
- 提供参数快照、受控退出和应用就绪契约；由 `CliPlugin` 发布命令注册表。
- 命令注册时声明用法、参数、别名和说明；同一声明用于解析及动态帮助。
- 实现参数规范化、执行前检查和执行包装的 Cordis waterfall 扩展链。分发使用已检查的目标与参数。
- 复用 `codeagent-core` 入口，以 `--version` 和 `--help` 验证命令组注入、结构化结果及受控关停。
- 接通 `cargo dev <参数>` 开发入口。薄开发启动器调用现有 dev 脚本，脚本构建并报告可执行文件路径，启动器用原始参数运行 `codeagent-core`。
- 用真实测试命令组证明命令可以注入，动态帮助及执行无需修改分发器。插件退出时的注册清理复用 Cordis，不实现主动删除、替换命令的管理 API。
- 保留未来 `-p` 的已确认要求：支持命令行 prompt、标准输入以及两者合并；本次不注册尚未接通的执行命令。

## Capabilities

### New Capabilities

- `cli-framework`: 宿主能力、命令注册、声明式解析与帮助、扩展执行链、输出和首次命令组闭环。

### Modified Capabilities

无。当前没有已存在的 OpenSpec 能力基线；旧 `codeagent-core` / `codeagent-server` 入口及管理命令继续兼容。

## Impact

- L0 插件 crate 为 `crates/common/cmdline-host` 和 `crates/common/cli-framework`。两者复用 `crates/core/contracts/cmdline-contracts` 中的共享类型和 Service 接口。
- L2 插件 crate 为 `crates/core/plugins/interfaces-and-services/cli-flag-commands`，逻辑 ID 为 `cli_flag_commands`。Core 插件清单新增这一项，现有 `cli_integration` 继续承载旧入口的命令分类。
- 现有入口在 `apps/server/src/main.rs`，CLI 宿主接线在 `crates/core/bootstrap/src/cli/command_host.rs`。三个 CLI 插件走 Core 现有的 `BuiltinRuntime` 挂载路径。
- 开发入口：新增 apps/dev 的薄开发启动器，根 Cargo.toml 选择该默认包；scripts/dev.ps1 增加新 CLI 构建启动路径及参数透传，docs/local-development.md 说明用法。原服务程序 main 不增加 dev 分支。
- 使用现有 Tokio、Cordis、serde_json，并计划在 CLI 实现层使用 clap 4 的动态 Builder；不把 clap 类型泄漏到业务公共契约。
- 外部设计依据为 CodeAgentDesign 的 CLI 详细设计和架构三视图。本期按已确认的独立 crate 边界实施，清单及布局校验随 L2 新增项同步。
- 当前仅形成设计产物，用户审阅后进入实现流程。

## 完整目标与本次范围的关系

原有 CLI 三份详细设计继续承载完整目标与所有命令，不能用本 change 覆盖或删减。本文与配套 design/spec/tasks 是新增的实施切片：本次接通框架及版本、帮助命令，其余命令保留在完整目标中，后续逐组确定实施范围。通用框架的 L0 定位与仓库 `plugins/<领域>/<子模块>` 的目录层级是不同概念，禁止混用。
