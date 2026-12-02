## 1. CLI 框架与 Flag 命令组闭环

文件: `Cargo.toml`、`Cargo.lock`，`crates/core/contracts/cmdline-contracts/{Cargo.toml,src/lib.rs,src/args.rs,src/host.rs,src/command.rs,src/registry.rs,src/events.rs}`，`crates/common/cmdline-host/{Cargo.toml,src/lib.rs,src/plugin.rs,tests/plugin.rs}`，`crates/common/cli-framework/{Cargo.toml,src/lib.rs,src/plugin.rs,src/parser.rs,src/output.rs,tests/plugin.rs,tests/registry.rs,tests/dispatch.rs,tests/output.rs,tests/support/mod.rs}`，`crates/core/plugins/interfaces-and-services/cli-flag-commands/{Cargo.toml,src/lib.rs,src/plugin.rs,src/descriptor.rs,src/plugin/factory.rs,tests/plugin.rs,tests/contract.rs}`，`contracts/core-plugins.json`，`crates/core/contracts/core-contracts/src/plugin_descriptor.rs`，`scripts/{check_ssot_layout.py,tests/test_ssot_layout.py,check_plugin_boundaries.py,tests/test_plugin_boundaries.py}`，`crates/core/bootstrap/{Cargo.toml,src/cli.rs,src/cli/command_host.rs}`，`apps/server/{src/main.rs,tests/product_cli.rs}`，`apps/dev/{Cargo.toml,src/main.rs}`，`scripts/dev.ps1`，`docs/{cli-framework.md,README.md,plugin-boundaries.md,local-development.md}`。

本组按以下顺序实施。测试任务先记录能区分行为缺失的 RED，代码任务完成后对同一组测试验证 GREEN。表中方案和预期输出以 [design.md](design.md) 与 [CLI 规格](specs/cli-framework/spec.md) 的相应章节为依据。关联的 CodeAgentDesign 逻辑、代码、进程及 CLI 详细设计在原设计仓同步，涉及插件位置、Ready 与 AppExit 示例。

### 仓库边界与通用宿主

- [x] 1.1 写 L0 插件目录规则测试并记录 RED。
  - 用最小 Rust fixture 在两个 L0 crate 的 `src/plugin.rs` 实现 Cordis `Plugin`。现有检查器应报告位置错误。再覆盖缺入口、实现放在普通模块和普通 common crate 误用 Plugin。
  - anchor: `scripts/tests/test_plugin_boundaries.py`。依据 design D1-1。
- [x] 1.2 修改边界检查器并验证 GREEN。为已确定的两个通用插件增加 L0 位置规则，继续检查业务目录、命名及依赖方向。运行该检查器及其单元测试。
  - anchor: `scripts/check_plugin_boundaries.py::adapter_problems`。依据 design D1-1。
- [x] 1.3 建立共享契约和两个通用插件的 crate 骨架，登记 workspace 路径依赖。通用 crate 不引入 Core 业务依赖。clap 仅由编排 crate 依赖。
  - anchor: `Cargo.toml`、`crates/core/contracts/cmdline-contracts/Cargo.toml`、`crates/common/cmdline-host/Cargo.toml`、`crates/common/cli-framework/Cargo.toml`。依据 design D1-1。
- [x] 1.4 写宿主集成测试并记录 RED。真实挂载宿主并读取三个 Service。断言 argv 保留原值与顺序、连续请求退出只保留首个退出码，停用后旧 ServiceRef 调用失败。测试名为 `sdv_host_arguments` 和 `sdv_controlled_exit`。
  - anchor: `crates/common/cmdline-host/tests/plugin.rs`。依据 spec 的 Host capabilities 及 design D1-2。
- [x] 1.5 实现宿主插件和控制类型。prepare 固定参数，inject 无依赖，apply 发布参数、就绪和退出 Service 后即返回。用 watch 承载就绪状态，oneshot 交付首次退出请求。测试通过后运行 `cargo test -p cmdline-host`。
  - anchor: `crates/common/cmdline-host/src/plugin.rs::CmdlineHostPlugin`、`crates/core/contracts/cmdline-contracts/src/args.rs::CmdlineArgs`、`crates/core/contracts/cmdline-contracts/src/host.rs`。依据 design D1-2。

### 动态注册、参数解析与执行

- [x] 1.6 写注册与解析测试并记录 RED。注册 `inspect show <item>` 及 `look`，验证 `inspect --help` 范围、参数透传、未知子命令及 `--` 后的 -h。冲突试验先注册 A，再用 B 占用同一别名。停用试验同时检查注册表和旧调用入口。
  - 测试名为 `sdv_dynamic_help_and_parse`、`sdv_registered_routes_and_aliases`、`sdv_unknown_child`、`sdv_registry_conflict`、`sdv_group_revocation`。
  - anchor: `crates/common/cli-framework/tests/registry.rs`、`crates/common/cli-framework/tests/support/mod.rs`。依据 spec 的注册、帮助与解析场景及 design D1-3、D1-4。
- [x] 1.7 实现注册表和组端口。按一组声明原子检测 ID、路由和别名冲突。通过命令组代次的资源作用域登记和撤回，`find` 返回绑定原 Realm 的调用入口。用 Cordis ServiceRef 保护校验和异步调用。
  - anchor: `crates/core/contracts/cmdline-contracts/src/registry.rs::CommandRegistry`、`crates/core/contracts/cmdline-contracts/src/command.rs::CommandGroupService`。依据 design D1-4。
- [x] 1.8 实现 clap 解析及帮助意图。把注册声明转换为动态 Builder，生成命令 ID、位置参数、选项及输出格式。帮助意图携带当前作用范围和同批声明。完成后运行 1.6 的注册解析套件。
  - anchor: `crates/common/cli-framework/src/parser.rs::InvocationParser`。依据 design D1-3。
- [x] 1.9 写装配、分发和输出测试并记录 RED。组在登记后失败时检查无命令副作用、等待结束和清理。正常路径记录规范化、授权、执行的先后顺序。拒绝授权或替换已授权的调用时断言后端零调用。输出用例覆盖 JSON 对象、数组、错误及 writer 在 write / flush 失败。
  - 测试名为 `sdv_ready_gates_execution`、`sdv_failed_startup`、`sdv_normalize_then_authorize`、`sdv_authorization_abort`、`sdv_dispatch_wrapper`、`sdv_json_results`、`sdv_invalid_arguments`、`sdv_output_failures`。
  - anchor: `crates/common/cli-framework/tests/plugin.rs`、`crates/common/cli-framework/tests/dispatch.rs`、`crates/common/cli-framework/tests/output.rs`。依据 design D1-2、D1-5、D1-6。
- [x] 1.10 实现编排与输出。apply 发布注册表并托管任务。就绪后执行解析、规范化、重新校验、授权和分发。终端闭包绑定已授权的入口及意图。输出对象按格式写入并刷新，再提交退出请求。执行错误码以 D1-6 为准。完成后运行 1.9 的测试并验证 GREEN。
  - anchor: `crates/common/cli-framework/src/plugin.rs::CliPlugin`、`crates/core/contracts/cmdline-contracts/src/events.rs`、`crates/common/cli-framework/src/output.rs::Output`、`crates/core/contracts/cmdline-contracts/src/command.rs::CommandResult`。依据 design D1-5、D1-6。

### Flag 命令组及产品装配

- [x] 1.11 建立 Flag crate 的最小清单和测试编译入口，写 Flag 注入与 L2 契约测试并记录 RED。比较挂载前后的注册记录，逐个执行版本和帮助别名，验证文本及 JSON 字段。核对 L2 插件身份、工厂归属与停用。
  - 测试名为 `sdv_flag_group_injection`、`sdv_version_aliases`、`sdv_help_aliases`。
  - anchor: `crates/core/plugins/interfaces-and-services/cli-flag-commands/tests/plugin.rs`、`crates/core/plugins/interfaces-and-services/cli-flag-commands/tests/contract.rs`。依据 design D1-1、D1-7。
- [x] 1.12 实现独立 Flag crate、后端与 L2 工厂。注册两条声明。用同一次调用带来的声明与范围生成帮助。追加 `cli_flag_commands` 到 Core 清单，重新生成 Rust 目录，更新布局数量及测试。运行 1.11 的测试、layout 检查，以及旧 `cli-integration` 回归。
  - anchor: `crates/core/plugins/interfaces-and-services/cli-flag-commands/src/plugin.rs::FlagCommandGroupPlugin`、`contracts/core-plugins.json`、`crates/core/contracts/core-contracts/src/plugin_descriptor.rs`、`scripts/check_ssot_layout.py`。依据 design D1-1、D1-7。
- [x] 1.13 通过现有 `codeagent-core` 验证版本、帮助、JSON 和无效选项，核对 stdout、stderr 和退出码。覆盖旧服务启动参数、运维命令和 `codeagent-server` 的兼容行为。
  - anchor: `apps/server/tests/product_cli.rs::sdv_product_cli_process`。依据 spec 的 The Core executable runs registered commands 场景及 design D1-8。
- [x] 1.14 接通 Core 的参数、就绪和关停。复用 `BuiltinRuntime` 启动 `LoaderPlugin`，由 `LoaderPlugin` 按清单加载直属 CLI 插件。确认已启用插件进入 Active 后发 Ready，结束后通过 `BuiltinRuntime` 关闭加载器。
  - anchor: `apps/server/src/main.rs::main`、`crates/core/bootstrap/src/cli/command_host.rs`。依据 design D1-8。

### 开发脚本与交付检查

- [x] 1.15 实现 `cargo run dev`。workspace 默认运行 `apps/dev`，消费 dev 标记并调用现有 `dev.ps1` 的 cli 模式。按 D1-8 编码和解码逐项参数，启动现有 `codeagent-core`。验收版本、帮助、JSON、参数透传及退出码。
  - anchor: `Cargo.toml`、`Cargo.lock`、`apps/dev/Cargo.toml`、`apps/dev/src/main.rs::main`、`scripts/dev.ps1`。依据 design D1-8。
- [x] 1.16 更新 Core 使用说明。标出三个插件、共享契约、CodeAgent L2 的新归属，补上 `cargo run dev`、现有脚本入口和根目录默认成员对 Cargo 的影响。
  - anchor: `docs/cli-framework.md`、`docs/README.md`、`docs/plugin-boundaries.md`、`docs/local-development.md`。依据 design D1-1、D1-8。
- [x] 1.17 完成验证和清理。运行设计中 Validation 的布局、生成目录、依赖边界、测试、格式和 clippy 检查。核对全部 Spec→Test 映射，复查本次测试临时文件或输出，并按仓库规则报告清理结果。
  - anchor: `openspec/changes/cli-framework-flags-p1/design.md::Validation`。
