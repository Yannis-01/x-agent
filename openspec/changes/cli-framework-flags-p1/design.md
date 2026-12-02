## Context

本文件是新增的本次实施设计，动机及范围见 [proposal.md](proposal.md)。现有完整 CLI 设计继续保留全部命令；本文件不替换它们，也不把本期未交付的命令从目标中移除。

当前 `codeagent-plugin-cli-integration::classify` 是固定首参数分类器；`CmdlineHostPlugin`、通用 `CliPlugin` 和命令注册框架尚不存在。仓库已经具备 Cordis Service、waterfall、受插件管理的任务、追踪对象、调用期间的资源保留和卸载机制，本次复用这些机制。

### 横切约定

策略: 自主设计（原设计作为架构和需求输入，不逐行移植其示例伪代码；实际契约按本会话确认及现行 Cordis API 设计）。
参考源: 无逐行为移植的实现源；以下是架构依据及 API 查证位置。

- `D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/服务与编排/详细设计/cli/cli-plugin-framework-design.md`：`CmdlineHostPlugin`、`CmdlineArgs`、`AppExit`、`AppReady`。
- 同目录 `cli-command-registry-design.md`：`Command`、`CommandRegistry`、`CommandAuthorizeEvent`、`CommandDispatchEvent`、`FlagCommandGroupPlugin`。
- 同目录 `cli-commands-appendix.md`：版本、帮助及输入输出控制清单。
- `docs/rust-cordis-api/index.html`：本仓 Cordis API 的统一阅读入口。
- 独立 CodeAgent-Cordis 工程的 `Context::plugin`、`PluginRunContext::new_resource_group`、`PluginRunContext::spawn_task`：原语的实际签名和边界。
- 本会话的用户确认：通用框架定位、动态注册与帮助、统一装配后执行、受控退出、统一参数声明、授权前改写、结构化 JSON、独立 TUI、标准输入与 prompt 合并，以及先以 Flag 命令组验证框架。

约束:

- 通用框架作为 L0 基础能力独立复用，不能依赖 CodeAgent Session、模型、SDK、配置业务或 bootstrap。目录中的 L1/L2 子模块编号不代表通用能力的技术层级。
- 本期三个 Cordis 插件各自对应一个实现 crate，每个 crate 的 `src/plugin.rs` 定义该插件的 Cordis 适配入口。
- CLI 共享契约继续作为通用 L0 库复用。产品装配通过 Cordis 向三个插件传递依赖，Flag 命令组通过共享注册表接口接入。
- 测试位于 crate 根目录的 `tests/`；不新增内联测试或 `src/tests/`。
- 不修改 Cordis 底座；不用单纯 `Arc<dyn Command>` 代替调用期间的生命周期保护。
- 生产代码不直接 `process::exit`，不以 `unwrap_or(1)` 吞掉业务错误，不忽略输出 I/O 错误。
- 实施前先阅读对应原语及锁定依赖版本。外部输入设置可诊断上界，分配及索引遵循 RustBot 编码契约；本次没有 FFI 或另一套 async runtime。

### 知识路由

tags: [async]
routed_skills: [rust-async]

已读取 async-constraints 与 async-concurrency，保持当前 Tokio 执行器。PB-A unavailable：本机没有 DeepRust 参考图谱与可用 bot-brain 命令；PB-C unavailable：本仓无源仓图谱。依赖判断和 API 查证使用本地源码与官方 crate 文档，不伪称已完成图谱核验。

## Goals / Non-Goals

本期验收目标是：一个不认识具体命令的通用编排器，能接收真实命令组注册，执行版本和帮助命令，并通过独立测试插件证明扩展、撤回及执行钩子有效。

本期不接通会话、模型、认证、MCP、TUI、ACP、Gateway 或升级业务；不提供未实现命令的占位注册。本期也不实现主动删除/替换命令的管理 API、命令热替换、多实例发现、远程访问、manifest 包安装、全套 profile 加载或原有服务器命令迁移。`-p` 与标准输入属于保留的下一批目标，不因本期未注册而从完整设计删除。

## Decisions

### 本期开发的三个插件

| Cordis 插件 | 独立 Cargo package | 职责 | 详细章节 |
|---|---|---|---|
| `CmdlineHostPlugin` | `cmdline-host` | L0 宿主插件，发布参数、受控退出、就绪三个 Service | D1-2 |
| `CliPlugin` | `cli-framework` | L0 编排插件，发布注册表，解析和分发命令，处理输出与退出请求 | D1-3 至 D1-6 |
| `FlagCommandGroupPlugin` | `codeagent-plugin-cli-flag-commands` | L2 命令组插件，注册和执行版本、帮助命令 | D1-7 |

宿主 Service 的共享类型定义在 `cmdline-contracts`，由 `CmdlineHostPlugin` 启动时发布。

### 类型关系和设计模式

在 Rust 里，下面的虚线箭头表示 `impl Trait for Type`，实线表示持有数据、使用接口或通过 Cordis 提供服务。三个插件平级，各自实现 Cordis 的生命周期接口。

```mermaid
classDiagram
    class Plugin {
        <<interface>>
        prepare(config)
        inject(input)
        apply(ctx, input)
    }
    class Service {
        <<interface>>
    }
    class CommandGroupBackend {
        <<trait>>
        validate(intent)
        execute(ctx, intent)
    }
    class CommandRegistry {
        register_group(scope, specs, realm)
        list()
        find(id)
    }
    CmdlineHostPlugin ..|> Plugin
    CliPlugin ..|> Plugin
    FlagCommandGroupPlugin ..|> Plugin
    CommandRegistry ..|> Service
    CommandGroupService ..|> Service
    FlagCommands ..|> CommandGroupBackend
    FlagCommandGroupPlugin --> CommandRegistry : 注册声明
    FlagCommandGroupPlugin --> CommandGroupService : 发布
    CommandGroupService *-- CommandGroupBackend : 持有实现
    CmdlineHostPlugin --> CliPlugin : CmdlineArgs / AppReady / AppExit
    CliPlugin --> CommandRegistry : 创建、发布并查询
    CliPlugin --> InvocationParser : 解析
    CliPlugin --> Output : 输出
    CommandRegistry --> RegisteredCommand : 返回受控入口
    RegisteredCommand --> CommandGroupService : 经 Cordis 调用
```

| 类型 | 持有的数据和职责 |
|---|---|
| `CmdlineHostPlugin` | 准备 `CmdlineHostConfig` 中的参数和宿主通道，然后发布三个 Service。宿主保留退出接收端、`ReadyController` 和插件句柄。 |
| `CliPlugin` | 使用 `CliConfig` 提供的解析与输出设置。每次激活创建一张 `CommandRegistry` 和一个受控执行任务。 |
| `FlagCommandGroupPlugin` | 从 `FlagGroupConfig` 取得产品名与版本，发布持有 `FlagCommands` 的 `CommandGroupService`，并登记两个命令。 |
| `CommandRegistry` | 持有命令声明和每条命令的服务 Realm。登记和清理时整体增删一组记录。 |
| `InvocationParser` 和 `Output` | 解析器根据本次声明构建规则并返回意图。输出对象持有 stdout 与 stderr 写入端口并呈现结果。 |

| 模式 | 本期用在哪里 |
|---|---|
| 依赖注入 | bootstrap 登记内置模块并挂载 `cordis_loader::LoaderPlugin`。`LoaderPlugin` 按 CLI 清单加载直属子插件。宿主、注册表和执行端口由 Cordis 提供给调用方。 |
| 注册表与命令模式 | 每组登记 `CommandSpec` 和组执行端口。解析结果中的 ID 用于查找目标，版本与帮助共享一个组端口。 |
| 适配器 | `InvocationParser` 把项目的声明转换成 clap Builder，并把解析结果还原为 `CommandIntent`。 |
| 责任链 | 规范化、授权和执行包装复用 Cordis waterfall。命令的最终执行由分发器绑定到已授权的入口和输入。 |

`CliPlugin::apply` 负责发布服务和启动受 Cordis 管理的任务。解析放在 `parser.rs`，格式化及写入放在 `output.rs`，版本和帮助的处理放在 Flag 命令组。通用声明与接口放在 `cmdline-contracts`。各模块按这张文件表实现。

### 文件结构

以下是本 change 实施写集；组号均为唯一 phase 1，任务按语义顺序细分。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `Cargo.toml`、`Cargo.lock` | 登记各新 crate 和开发启动器，锁定依赖并选择 cargo run 默认包 | 本文件 D1-1、D1-8 | 1 |
| `crates/core/contracts/cmdline-contracts/{Cargo.toml,src/lib.rs,src/args.rs,src/host.rs}` | 共享契约出口、启动参数及宿主控制类型 | `specs/cli-framework/spec.md:7-25`，本文件 D1-1、D1-2 | 1 |
| `crates/core/contracts/cmdline-contracts/{src/command.rs,src/registry.rs,src/events.rs}` | 命令声明、意图、结果、组执行端口、注册表与事件契约 | `specs/cli-framework/spec.md:27-73、87-101`，本文件 D1-3 至 D1-6 | 1 |
| `crates/common/cmdline-host/{Cargo.toml,src/lib.rs,src/plugin.rs,tests/plugin.rs}` | 宿主插件适配和独立生命周期验证 | `specs/cli-framework/spec.md:7-25`，本文件 D1-2 | 1 |
| `crates/common/cli-framework/{Cargo.toml,src/lib.rs,src/plugin.rs,src/parser.rs,src/output.rs}` | 编排插件适配、参数解析和结果呈现 | `specs/cli-framework/spec.md:39-73、87-101`，本文件 D1-3 至 D1-6 | 1 |
| `crates/common/cli-framework/{tests/plugin.rs,tests/registry.rs,tests/dispatch.rs,tests/output.rs,tests/support/mod.rs}` | 框架真实生命周期、命令注册、分发和输出验证 | `specs/cli-framework/spec.md:19-73、87-101`，本文件 Test Design | 1 |
| `crates/core/plugins/interfaces-and-services/cli-flag-commands/{Cargo.toml,src/lib.rs,src/plugin.rs,src/descriptor.rs,src/plugin/factory.rs,tests/plugin.rs,tests/contract.rs}` | 独立 Flag 插件、L2 入口和集成测试 | `specs/cli-framework/spec.md:27-37、75-85`，本文件 D1-1、D1-7 | 1 |
| `contracts/core-plugins.json`、`crates/core/contracts/core-contracts/src/plugin_descriptor.rs` | 登记新 L2 并通过现有脚本生成 Rust 目录 | 本文件 D1-1 | 1 |
| `scripts/check_plugin_boundaries.py`、`scripts/tests/test_plugin_boundaries.py` | 允许两个 L0 crate 在各自插件模块使用 Cordis Plugin，并保留其他位置检查 | 本文件 D1-1 | 1 |
| `scripts/check_ssot_layout.py`、`scripts/tests/test_ssot_layout.py` | 校验更新后的 L2 数量、交付清单与唯一性 | 本文件 D1-1 | 1 |
| `crates/core/bootstrap/{Cargo.toml,src/cli.rs,src/cli/command_host.rs}`、`profiles/product-cli.json` | 在 Core 现有宿主中配置和启动 CLI 插件 | `specs/cli-framework/spec.md:19-25、103-109`，本文件 D1-8 | 1 |
| `apps/server/{src/main.rs,tests/product_cli.rs}` | 现有 Core 入口及进程级验收 | `specs/cli-framework/spec.md:103-109`，本文件 D1-8 | 1 |
| `apps/dev/{Cargo.toml,src/main.rs}` | 仅负责把 cargo run dev 转交现有开发脚本 | `specs/cli-framework/spec.md:111-113`，本文件 D1-8 | 1 |
| `scripts/dev.ps1` | 构建并启动现有 Core 程序，透传参数，保留既有服务模式 | `specs/cli-framework/spec.md:111-113`，本文件 D1-8 | 1 |
| `docs/cli-framework.md`、`docs/README.md`、`docs/plugin-boundaries.md` | 使用方法及通用/业务边界导读 | 本文件 D1-1、D1-8 | 1 |
| `docs/local-development.md` | cargo run dev 的使用方法和旧服务脚本的区别 | 本文件 D1-8 | 1 |

### D1-1. 插件 crate 与共享契约

- `crates/common/cmdline-host` 实现 `CmdlineHostPlugin`。依赖 `cmdline-contracts` 与 Cordis SDK，通过 Cordis 发布三个宿主 Service。
- `crates/common/cli-framework` 实现 `CliPlugin`。依赖 `cmdline-contracts` 与 Cordis SDK，通过 Service 使用宿主能力。clap 4 动态 Builder 位于此 crate 的解析器中。
- `crates/core/plugins/interfaces-and-services/cli-flag-commands` 实现 `FlagCommandGroupPlugin`。通过 `cmdline-contracts` 和 Cordis SDK 使用注册表及组执行端口。通过 `core-contracts` 取得 CodeAgent 的 L2 描述符。
- `crates/core/contracts/cmdline-contracts` 提供通用宿主 Service 类型、命令声明、注册表 API 与共享状态、命令组执行接口、结果及事件类型。登记动作由命令组发起，注册表的创建与发布由 `CliPlugin` 负责。该库没有 Cordis 插件入口，保持独立于 CodeAgent 业务类型与 clap。
- `core-bootstrap` 登记内置模块的构造方法，用已有 `BuiltinRuntime` 挂载 `LoaderPlugin`。现有 `codeagent-core` 调用 bootstrap。宿主能力、命令注册和执行通过共享类型及 Cordis Service 接入。框架和 Flag 插件的集成测试通过 dev-dependencies 装配所需插件。

`cli_flag_commands` 是新增的 `interfaces-and-services` 领域 L2。独立插件身份按现有约定登记 `domain = "interfaces-and-services"`、`plugin_id = "cli_flag_commands"`、`logical_plugins = ["cli_flag_commands"]`。同步 CodeAgentDesign 的逻辑、代码和进程视图，以及 CLI 详细设计中与本期结论冲突的插件划分、Ready 及 AppExit 示例。源设计仓的修订独立审查，Core 的实施写集以本表为准。Core 侧将新条目追加到 `contracts/core-plugins.json`，保留现有描述符索引，由现有生成脚本更新 Rust 目录。将布局基线更新为 29 个逻辑位置（23 个平台、6 个企业）、22 个已交付 crate、7 个预留位置。原 `cli_integration` 的 ID、工厂、分类器继续服务现有入口，其测试作为只读回归。本期版本和帮助由独立的 Flag 命令组接入。

L0 与 L2 的布局检查均复用 `check_plugin_boundaries.py`。只为 `crates/common/cmdline-host` 和 `crates/common/cli-framework` 增加 L0 适配器位置规则。两者必须有 `src/plugin.rs`，允许实现位于该文件或 `src/plugin/` 内，其它 `common` crate 的限制继续生效。测试分别覆盖这两个位置的允许结果、缺少适配入口和非授权目录的拒绝结果。完整命令列表以原有规格为依据。

### D1-2. CmdlineHostPlugin：参数、退出与就绪能力

#### 插件职责与代码位置

`CmdlineHostPlugin` 是产品 CLI 清单中的第一项。Loader 加载它后，它通过 Cordis 发布宿主创建的能力，让同一 Runtime 中的插件读取参数、请求退出和等待应用就绪。实现位于 `crates/common/cmdline-host/src/plugin.rs`，经 crate 根导出。共享类型在 `cmdline-contracts`。

三项宿主类型均实现 Cordis `Service`，归 `cmdline-contracts` 所有。它们由宿主插件发布。

| 类型 | 字段或主要方法 | 使用方 |
|---|---|---|
| `CmdlineArgs` | 私有 `Arc<[OsString]>`，通过 `as_slice(&self) -> &[OsString]` 读取 | `CliPlugin` |
| `AppExit` | 共享首次退出请求，`request(&self, code: u8) -> bool` | `CliPlugin` 请求，bootstrap 等待接收 |
| `AppReady` | 只读就绪状态，`status(&self) -> ReadyStatus` 及 `wait(&self)`，等待返回 Ready、Failed 或 Closing 的结果 | `CliPlugin` 等待 |
| `ReadyController` | 同一个状态通道的写端，提交 Ready、Failed、Closing | bootstrap |

#### 配置、准备与依赖声明

`CmdlineHostConfig` 包含 `args`、`exit: Arc<AppExit>` 和 `ready: Arc<AppReady>`。退出请求接收端与 `ReadyController` 由启动器保留，不作为插件可修改的服务发布。

| 生命周期入口 | 本期需要实现的动作 |
|---|---|
| `prepare(config)` | 将参数整理为不可变快照，保留宿主传入的退出及就绪服务；不做 I/O、命令解析或业务初始化 |
| `inject(input)` | 返回 `InjectSpec::none()`；此插件是这三个能力的提供方，不反向依赖命令组或业务 Service |
| `apply(ctx, input)` | 依次登记 `CmdlineArgs`、`AppExit`、`AppReady` 的 Service 发布，成功后立即返回 |
| 停用/启动失败 | 交由 Cordis 撤回本代次的服务发布；宿主向仍在等待的调用方发送失败或关闭状态并继续收尾 |

三个发布均使用当前 `PluginRunContext::provide`。任一登记失败时传播 `ResourceError`，不忽略错误，不执行用户命令；成功启动前的候选与失败清理沿用 Cordis 的发布机制，不自建补偿卸载器。

#### CmdlineArgs：只读启动参数

保存去除可执行文件名后的 `Arc<[OsString]>`，提供只读访问，保留原次序和操作系统参数。参数类型整理不进行有损转换；需要文本的基础解析在后续解析阶段返回可读错误。未来只在启动器确实支持某个宿主参数时才移除它，不能扫描或删除业务参数值中的字符串。

#### AppExit：受控退出请求

`AppExit::request(code)` 向宿主发送一次退出请求，返回是否为首次请求；本期先接受第一个请求，重复请求不覆盖退出码。宿主用 Tokio oneshot 接收退出码。`AppExit` 内部用互斥锁保护可取走的发送端，第一次请求消耗发送端，之后的请求返回 false。编排任务写入并刷新后发出退出请求。bootstrap 接收请求并完成 Cordis 清理，再返回 `ExitCode`；清理失败可以把原成功码提升为运行错误，不能把已有失败降成成功。

#### AppReady：应用装配就绪信号

`AppReady` 只提供只读等待/状态查询；`ReadyController` 留在宿主手中。初始状态为 Starting，由 Tokio watch 通道保存最新状态。等待者先检查当前值，再等待变化，Ready 时返回成功，Failed 或 Closing 时结束等待。只有 Starting 能成功提交 Ready，重复提交不产生新状态。安装成功仍需核实目标实例为 Active，Pending/Failed 不能作为就绪。失败先发 Failed，唤醒等待方，再清理；关闭时唤醒尚未完成的等待，不能永远悬挂。

服务实例通过 Cordis 发布和调用；不保存脱离插件作用域的裸回调。后续 `CliPlugin` 通过 `spawn_task` 托管命令执行，等待 Ready 后才开始。`CmdlineHostPlugin.apply` 和 `CliPlugin.apply` 均不等待用户命令结束，也不等待自己之后才可能收到的 Ready。

#### 本插件的验收

宿主 crate 的真实 Runtime 测试验证三个 Service 的发布、参数只读、退出请求及退役保护。跨插件的 Ready 门控和失败关停由 `cli-framework` 集成测试验证。测试映射见 Test Design。

### D1-3. 一份声明驱动语法与帮助

`CommandSpec` 提供 `id`、命令路径/触发选项、别名、说明，以及本次解析需要的位置参数和选项声明。本期只实现 Flag 根选项与测试命令组用到的基础语法，不预留交互 fallback、多层命令树管理、重复参数或复杂默认值规则。新增业务命令确实需要这些语法时再扩充。

`CommandIntent` 保存解析后的 command_id、位置参数、布尔/单值选项和原始参数。框架按声明校验语法。需要业务校验的命令组通过 `CommandGroupBackend::validate` 检查规范化后的意图。后续如接入可重复的 --add-dir，应在那次设计中补齐多值契约；本期不注册该选项。

`InvocationParser` 调用注册表的 `list()` 取得当前命令列表，据此构建 clap 解析声明，禁用 clap 自带进程退出和默认版本输出。根选项的声明可标明普通命令、帮助或版本。解析器依照声明选择实际注册的 ID。帮助意图携带 `HelpRequest`，其中包含根或命令组路径、用于本次解析的同一批声明及共享输出选项。根帮助将范围设为根，`inspect --help` 将范围设为 `inspect`。Flag 组用这份数据生成文本和 JSON，按命令路径及 ID 排序。`--` 之后的文字只作为位置数据。不额外提供 snapshot 或快照版本管理 API。

根帮助请求优先于版本请求；除此之外一次只能选择一个主执行命令，多个主触发器报参数错误。共享呈现参数 `--output-format <text|json>` 属于框架语法设置，不是业务主命令，由 CliConfig 提供声明和默认值；解析、帮助及实际呈现的枚举值保持一致。注册命令不能静默覆盖该已声明选项。

已有父命令下的未知子命令返回参数错误并输出该组用法。无参数调用 `codeagent-core` 进入原服务入口并检查必需的 `--data-dir`。显式传入 `--help` 或 `-h` 时展示动态帮助。未知选项和未知命令返回参数错误。

### D1-4. 注册表：注册、列出与查找

`CliPlugin.apply` 创建并发布 `CommandRegistry` Service，自身不 require 这份尚未发布的 Service。本期只提供三个操作：

```rust
// 公开接口草图，类型位于 cmdline-contracts。
impl CommandRegistry {
    pub fn register_group(
        &self,
        scope: &ResourceGroup,
        commands: Vec<CommandSpec>,
        realm: ServiceRealm,
    ) -> Result<(), RegistryError>;

    pub fn list(&self) -> Vec<CommandSpec>;

    pub fn find(&self, id: &str) -> Option<RegisteredCommand>;
}
```

`FlagCommandGroupPlugin` 在自己的 `apply` 内调用 `PluginRunContext::new_resource_group` 创建归本代次所有的作用域，通过 `ctx.get::<CommandRegistry>()?.call(...)` 将该作用域、声明和 Realm 传给注册表。例如，它传入 `flag.version` 和 `flag.help` 的两条声明，以及该组发布 `CommandGroupService` 的 Realm。两条记录共用这一个端口。之后 `list()` 供解析器读取两条声明，`find("flag.version")` 返回绑定该命令及 Realm 的入口。

注册时先检查 id、路由、别名冲突，再一次提交该组的记录。失败不留下半注册内容，原有命令保持可用。没有公开的 remove、replace 或快照管理方法。

命令组在每次激活时创建专用 `ServiceRealm` 并在其中发布 `CommandGroupService`。内部注册记录持有声明及这次激活的 Realm。跨插件调用时，`RegisteredCommand` 使用调用方的 Cordis Context 派生该 Realm 的视图，然后通过 `Context::get::<CommandGroupService>()` 取得 ServiceRef 后，通过其 `call` 和 `call_async` 执行受保护的校验与异步调用。旧入口保留原 Realm，停用后通过原 Realm 查找或调用会失败。注册使用该作用域的 `ResourceGroupExt::acquire`。setup 在同一次加锁内检查冲突和写入整组记录，cleanup 按原 Realm 清理该组记录。组启动失败或停用时由 Cordis 执行 cleanup。候选端口在发布前不可分发。

### D1-5. CliPlugin 编排与扩展链

`crates/common/cli-framework/src/plugin.rs` 中的 `CliPlugin` 初始化时发布注册表、建立受控任务并返回。宿主完成已选插件集合的装配，确认就绪后提交 Ready。任务读取参数，调用 `list()` 取得当前命令声明，按以下顺序运行一次调用：

1. 解析原始参数，产生 `CommandIntent` 和本次输出格式。帮助意图使用同一次解析读取的声明。
2. `CommandNormalizeEvent` waterfall 产出规范化意图。框架用最终的命令 ID 查找登记项，对目标声明重新校验，并调用该组的业务校验。失败走参数错误处理，授权尚未开始。
3. 将登记项与规范化意图绑定，构造只读调用交给 `CommandAuthorizeEvent`。无额外闸门时默认 Proceed。Abort 结束本次执行。业务 Service 仍处理自身的授权。
4. Proceed 后，分发器将同一个只读调用作为 `CommandDispatchEvent` 的入参，并在 terminal 闭包内捕获它及其已绑定的执行入口。Cordis 允许监听器通过 `EventNext::run(args)` 传入新值，terminal 必须检查收到的是同一个调用（共享 `Arc` 的指针身份）。不同则返回执行错误，业务端口调用次数为零。校验通过时使用捕获的入口及意图执行。监听器可以审计、计时、包装结果或短路。
5. 把 `CommandResult` 交给输出层，刷新后请求退出。执行异常、waterfall 异常、writer 错误均须转为有上下文的诊断，不能通过 `unwrap_or(1)` 丢失原错误。

事件使用 Cordis `Event`/`Listener::around`/waterfall，参数满足 Clone + Send + Sync；命令端口使用可对象化的 boxed Send Future，不对 `async fn` trait object 做无法编译的类型擦除。撤回组或监听器由 Cordis 资源作用域负责。

#### 执行端口和事件接口

```rust
pub trait CommandGroupBackend: Send + Sync + 'static {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError>;

    fn execute<'a>(
        &'a self,
        caller: &'a Context,
        intent: &'a CommandIntent,
    ) -> Pin<Box<dyn Future<Output = Result<CommandResult, CommandError>> + Send + 'a>>;
}
```

`CommandGroupService` 持有私有的 `Arc<dyn CommandGroupBackend>`，通过 Cordis 暴露端口。Flag crate 中的私有 `FlagCommands` 实现该 trait 并持有产品名和版本。框架通过 `RegisteredCommand` 的受控入口调用它。具体命令组可以在组内按 ID 选择处理函数。

| 类型 | 核心输入与输出 | 所在位置 |
|---|---|---|
| `CommandSpec` | ID、触发方式、别名、说明、位置参数和选项定义 | 共享契约 `command.rs` |
| `CommandIntent` | 命令 ID、已解析的位置参数与选项、原始参数、可选 `HelpRequest` | 共享契约 `command.rs` |
| `InvocationParser::parse` | 参数、命令声明、输出设置 → 意图与格式，或带有效输出格式的参数错误 | 编排 crate `parser.rs` |
| `CommandNormalizeEvent` | `CommandIntent` → `Result<CommandIntent, ArgumentError>` | 共享契约 `events.rs` |
| `CommandAuthorizeEvent` | `Arc<AuthorizedInvocation>` → 授权决定 Proceed 或 Abort | 共享契约 `events.rs` |
| `CommandDispatchEvent` | 同一 `Arc<AuthorizedInvocation>` → `Result<CommandResult, CommandError>` | 共享契约 `events.rs` |
| `Output` | `write_result`、`write_error`、`flush` 接收选定的格式或诊断，分别返回 `io::Result<()>` | 编排 crate `output.rs` |

`AuthorizedInvocation` 通过 `new(intent: CommandIntent)` 构造只读视图，并提供 `intent(&self) -> &CommandIntent`。授权由 Cordis 授权链得出。框架持有同一 `Arc` 贯穿授权和执行。执行端口保留在分发器的闭包中，命令组通过上述接口收到只读意图。

**以 `codeagent -v` 为例**，解析器根据声明生成 ID 为 `flag.version` 的意图。注册表返回 Flag 组入口，编排器校验并授权后，从该入口调用 `FlagCommands::execute`。组返回产品名和版本，`Output` 写入并刷新，然后编排器请求受控退出。

### D1-6. 结构化结果、输出及退出码

命令返回 `CommandResult { data: serde_json::Value, display: DisplayResult }`；display 是文本呈现所需的摘要/行，不用于反向解析 JSON。进度走 stderr；业务结果走 stdout。注入的 Output 接口写入及 flush 均返回 `io::Result`，测试用内存 writer，生产 writer 不直接散落在业务命令中。

本期输出格式为 text 和 json，由声明的 `--output-format` 选择，默认 text；其它格式未实现时不得出现在可用值帮助中。JSON 成功信封为 `{"ok":true,"command_id":"flag.version","data":{"version":"1.2.3","product":"CodeAgent"}}`（示例）；失败信封为 `{"ok":false,"error":{"code":"cli.invalid_arguments","message":"..."}}`。字段顺序不作为协议，值/类型作为协议。JSON 格式识别成功后，命令阶段的成功或失败都在 stdout 写一个 JSON 对象，诊断与进度走 stderr。譬如 `--output-format json --unknown` 的 stdout 为失败信封且退出码为 1。输出格式自身无效或缺值时，按默认文本规则将错误写入 stderr，stdout 为空。装配错误发生在参数解析之前，统一写 stderr。解析器在 clap 全量解析前读取 `--` 之前的共享输出选项，按同一份允许值校验，并把已确认的格式随解析错误返回。

退出码固定为 0 成功/帮助、1 参数错误或框架授权闸门拒绝、2 初始化/执行/输出/清理错误。未知命令属于参数错误。重名注册属于初始化错误。stdout 已损坏时只能尽力向 stderr 诊断，仍返回非零，不能伪造完整 JSON。宿主被取消时进入同一受控清理路径；跨平台终端信号处理与长期命令的策略在其实施切片验证，本期不把强杀当作正常清理。

### D1-7. 首个真实命令组

`crates/core/plugins/interfaces-and-services/cli-flag-commands/src/plugin.rs` 中的 `FlagCommandGroupPlugin` 声明依赖 `CommandRegistry`，在 apply 中发布组执行端口并登记两条命令。

| id | 触发与别名 | text 结果 | JSON data |
|---|---|---|---|
| `flag.version` | `--version`、`-v`、`-V` | `<version> (<product>)` 后接换行 | `{version, product}` |
| `flag.help` | `--help`、`-h` 及动态帮助请求 | 当前已注册命令的用法、参数和说明 | `{usage, commands}`，commands 含声明元数据 |

产品名/版本由组合根传入 `FlagGroupConfig`，测试固定为 CodeAgent / 1.2.3；生产版本取产品二进制的 Cargo package version，不读取业务配置或写磁盘。三个版本别名、两个帮助别名均测试。无 Flag 命令组时注册表没有这两条命令；通用分发器不得偷偷补上版本或帮助业务处理。

通用框架套件使用测试组注册 `inspect show <item>` 和别名 `look`，并用测试专用帮助入口读取当次注册的声明。该套件验证解析、帮助请求和待呈现的声明，真实帮助呈现由 Flag 插件测试及产品进程测试验证。组退出的自动清理使用真实 Cordis 插件验证；本期不设计命令替换场景。

### D1-8. 产品入口、装配和现有入口兼容

#### 开发命令与参数透传

本次需要接通真实启动入口，插件内部测试不能代替终端调用验证。开发命令固定为：

```powershell
cargo run dev --version
cargo run dev --help
cargo run dev --output-format json --version
```

这里不增加额外的 `--`。已通过无依赖参数探针验证：上述三种写法分别得到 `["dev","--version"]`、`["dev","--help"]`、`["dev","--output-format","json","--version"]`。dev 是 Cargo run 后的第一个程序参数，后续选项随之传给程序。

Cargo 不能直接运行 ps1 文件，因此新增只有标准库依赖的薄开发启动器 `apps/dev`。根 workspace 将它加入 members，并设置 `default-members = ["apps/dev"]`。Cargo 在仓库根执行未选包的 build、check 和 test 时也会使用这组默认成员。实现验收命令显式使用 `--workspace` 或 `-p`，本机开发文档说明如何检查完整工作区。它只识别 dev 这个脚本选择参数，然后调用现有 `scripts/dev.ps1`，不依赖 CLI 框架、不识别版本/帮助等业务选项。

开发启动器调用现有脚本的 `cli` 模式。Windows PowerShell 5.1 的原生调用会重组参数，新模式使用一个仅含 ASCII 的参数包向 `dev.ps1` 传递 argv。每项以 UTF-16 码元的十六进制形式编码，逗号分隔，参数包使用 `项数:第1项,第2项` 的布局，以区分空列表和空参数。若 Windows 进程启动失败，启动器在 stderr 报告原因并以运行错误退出。脚本校验项数并还原数组，使用 `ProcessStartInfo` 启动 Cargo 报告的 `codeagent-core.exe`。每项按 Windows argv 规则独立引号转义，内部引号前的反斜杠翻倍并转义引号，结束引号前的反斜杠翻倍。子进程继承标准输入、输出和错误流，脚本返回子进程退出码。构建消息写到 stderr。

`scripts/dev.ps1` 的 CLI 路径在准备服务令牌之前转交参数，版本和帮助无需服务端 token 或数据库。脚本默认在 `target/product-cli` 构建现有 Core 目标，避免与 Windows 调试构建争用文件，也接受 `CARGO_TARGET_DIR`。参数包保留原始数组边界，脚本按项还原。原 run/build/prepare/token/online 模式及 dev/dev.cmd 包装脚本保持兼容。

`codeagent-core` 入口将包版本交给 bootstrap。Bootstrap 从 `std::env::args_os().skip(1)` 接收参数。无参数调用、原服务启动选项和运维子命令沿用服务入口。其余参数由 `CmdlineHostPlugin` 发布，`CliPlugin` 按实际注册的声明解析。开发启动器消费 dev，Core 收到它之后的参数。

调用链为 `cargo run dev --version` → 开发启动器 → 现有 dev.ps1 → `codeagent-core --version` → LoaderPlugin 装配插件 → CmdlineHostPlugin 发布 `[--version]` → CliPlugin 分发 → FlagCommandGroupPlugin 执行。

`docs/local-development.md` 说明新开发命令、原服务脚本及产品二进制的关系。不新增 cargo dev 别名，不替换系统 Cargo，也不把开发脚本调度做成注册到 CliPlugin 的业务命令。

#### 插件装配与关停

Core 复用现有 Tokio 启动和 `BuiltinRuntime`，只在 CLI 运行时的根挂载 `LoaderPlugin`。Bootstrap 通过 `LoaderPlugin::with_prelinked_config` 提供内置模块目录和 `profiles/product-cli.json`。`LoaderPlugin` 校验平级清单，按顺序启动启用项，并直接持有这些插件。宿主确认 `LoaderPlugin` 激活后提交 Ready，并等待退出请求。

`--help` 和 `--version` 都使用同一份插件清单。清单决定加载项及顺序，模块目录提供对应的内置插件构造方法。命令依然由实际加载的命令组向 `CommandRegistry` 注册。

本期 CLI 使用随 Core 编译的清单。已有服务配置、运维命令和 `codeagent-server` 兼容入口仍由现有服务流程处理。CLI 命令在宿主拿到服务令牌、打开数据目录或开始 HTTP 监听之前运行，stdout 留给命令结果。

宿主使用 `BuiltinRuntime::shutdown` 停用 `LoaderPlugin` 并处理清理错误。Cordis 回收加载器拥有的子插件。CLI 托管任务提交退出请求，由宿主执行关停。

### D1-9. 保留的后续目标与本次实现的分界

以下是本会话已确认的后续目标，完整命令清单仍以原设计为准，本期不创建空命令实现：

- `codeagent` 交互入口、`sessions list`、`--resume <id>`、`-p <prompt>`、`serve` 是后续基本能力闭环。
- `-p` 支持命令行 prompt、标准管道输入及两者合并；此前“先只支持 argv”的范围已被用户最新确认替代。纯文本合并按“要求 + 输入材料”提交，不因同时存在而报错；准确分隔、输入限制和 stream-json 消息协议在接入该命令的设计中确定，本期不虚构已完成。
- TUI 是独立进程；TuiPlugin 是启动适配器，不把渲染/交互循环迁入 Core。
- 用户可见命令由实际实现并注册的组动态决定。无接口的未来命令不注册，不展示虚假能力，也不删除其目标规格。
- JSON 是结构化业务结果；新增输出格式扩展 Output，不要求改写每个命令。
- 本期后的业务端口、默认工作区、认证主体和共享实例策略，进入具体业务组设计时逐个对齐，不能在版本命令切片中默认决定。

## Risks / Trade-offs

- Flag 命令组拥有独立 L2 身份。源架构视图、Core 清单、生成目录及布局基线应使用同一个新增 ID。
- 原详细设计包含旧 API、直接退出和运行时内部对象裸引用 → 以当前公共 API 组合实现，生命周期用真实插件验证。
- Core 同时接收现有服务启动参数和已注册 CLI 命令。进程测试覆盖两种调用及原兼容入口。
- 动态声明可能在注册时冲突 → 一次原子校验/提交，失败保留既有可用记录，并报告冲突来源。
- 首次闭环无法证明模型/会话业务正确 → 验收只声明框架已验证，业务命令继续留在完整设计中。

## Migration Plan

先建立共享契约及两个独立通用插件 crate，再登记并接入独立 Flag 插件，把现有 Core 入口接到框架，最后更新导读并运行对应门禁。

## Validation

当前设计产物检查：`openspec validate cli-framework-flags-p1 --strict`；逐项检查 spec 场景与 Test Design 同名行、测试名与 tasks 的归属、表内职责与文件写集一致。设计阶段不把尚未运行的 Rust 测试宣称为通过。

实施后的最小验收命令：

```powershell
python -B scripts/check_ssot_layout.py
python -B scripts/generate_core_plugin_catalog.py --check
python -B scripts/check_plugin_boundaries.py
python -B scripts/check_test_layout.py
python -B -m unittest discover -s scripts/tests -p test_ssot_layout.py
cargo test -p cmdline-host --all-targets --locked
cargo test -p cli-framework --all-targets --locked
cargo test -p codeagent-plugin-cli-flag-commands --all-targets --locked
cargo test -p codeagent-plugin-cli-integration --all-targets --locked
cargo test -p codeagent-core --test product_cli --locked
cargo run -p codeagent-core --bin codeagent-core -- --version
cargo run -p codeagent-core --bin codeagent-core -- --help
cargo run -p codeagent-core --bin codeagent-core -- --output-format json --version
cargo run dev --version
cargo run dev --help
cargo run dev --output-format json --version
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo test --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked --no-deps -- -D warnings
```

新增依赖后由实施任务更新 Cargo.lock 再使用 locked 检查。无需为了本次设计产物改动生成 Cordis API HTML；未来若确实修改 Cordis Rust API/行为，必须按 AGENTS.md 的 AST/行为审查流程更新与生成文档。通用 CLI 的新 API 在自身源码及 `docs/cli-framework.md` 导读，不另建 Cordis 接口清单。

## Test Design

### 测试策略

先锁定本文件契约的字面期望，再写会因真实行为缺陷而失败的集成测试。公开行为通过真实 Runtime、插件发布及调用和可注入 writer 验证。宿主测试在 `cmdline-host`，就绪与失败启动的跨插件测试在 `cli-framework`，真实版本与帮助测试在 `cli-flag-commands`。产品进程测试运行现有 `codeagent-core`。测试夹具只保留有用途的组和 writer，不生成入库快照或性能报告。下表每行同时对应 specs 的同名场景。

### Spec → Test 映射

| 场景/行为 | 具体前置 | Test Function | Type | 期望值及依据 |
|---|---|---|---|---|
| Host publishes immutable arguments | argv 为 `--version`，宿主已挂载 | `sdv_host_arguments` | sdv | 快照只有 `--version`；依据 `design.md:148-193` |
| Exit requests are controlled | 请求 0 后再请求 2，尚未清理 | `sdv_controlled_exit` | sdv | 仅首次接受，已登记清理仍能执行；依据 `design.md:148-193` |
| Ready follows successful assembly | 命令组完成注册前保持 Starting | `sdv_ready_gates_execution` | sdv | 执行次数 0，Ready 后恰为 1；依据 `design.md:148-193`、`design.md:232-273` |
| Startup failure wakes waiters | 组 apply 返回指定错误 | `sdv_failed_startup` | sdv | 无命令副作用，等待结束，清理已挂载组；依据 `design.md:148-193` |
| Groups control available commands | 有/无 Flag 组两个真实运行环境 | `sdv_flag_group_injection` | sdv | 有组时仅 flag.help/flag.version，无组时没有这两个 id；依据 `design.md:282-294` |
| Help and parsing share declarations | 注入 inspect 组，调用 inspect --help 及 inspect show x | `sdv_dynamic_help_and_parse` | sdv | inspect 帮助含 item，并使用解析时取得的声明。执行收到 item 的字面值 x；依据 `design.md:194-205`、`design.md:282-294` |
| Registered routes and aliases work | `inspect show x` 与 `look show x` | `sdv_registered_routes_and_aliases` | sdv | 两种输入进入相同已注册 id，item=x；依据 `design.md:194-205`、`design.md:282-294` |
| Invalid child commands do not fall back | `inspect shwo x`，inspect 组已注册 | `sdv_unknown_child` | sdv | 码 1、stderr 有 inspect 用法、执行次数 0；依据 `design.md:194-205` |
| Conflicting registration is atomic | 组 B 注册占用组 A 路由的另一 id | `sdv_registry_conflict` | sdv | B 返回冲突，A 可执行，help 中无 B 半注册；依据 `design.md:206-231` |
| Revoked groups disappear | dispose inspect 组，保留其旧执行视图 | `sdv_group_revocation` | sdv | 新帮助无 inspect，旧视图新调用被拒绝；依据 `design.md:206-231` |
| Normalization precedes authorization | 改 item=a 为 b，记录授权与执行输入 | `sdv_normalize_then_authorize` | sdv | 记录顺序 normalize/authorize/execute，后两者均 b；依据 `design.md:232-273` |
| Authorization can abort execution | 授权钩子返回 Abort(1) | `sdv_authorization_abort` | sdv | terminal 次数 0、退出码 1、输出已刷新；依据 `design.md:232-273` |
| Execution wrappers preserve invocation | 执行 Around 记录调用前后并委托 | `sdv_dispatch_wrapper` | sdv | 固定顺序 before/terminal/after，目标及参数一致。另以不同调用对象调用 next，应报错且执行次数为 0；依据 `design.md:232-273` |
| Version aliases produce a real result | 固定 CodeAgent/1.2.3，逐一输入三个别名 | `sdv_version_aliases` | sdv | stdout 精确 `1.2.3 (CodeAgent)\n`，码 0；依据 `design.md:282-294` |
| Help aliases reflect registration | 固定组分别输入 --help/-h | `sdv_help_aliases` | sdv | 可用命令相同，不出现 -p/sessions/acp；依据 `design.md:282-294` |
| JSON results retain structured data | 测试组分别返回版本对象和数组，选择 json 格式 | `sdv_json_results` | sdv | version/product 为字段，数组仍为数组；依据 `design.md:274-281` |
| Invalid formats and options are errors | yaml、空格式值、未知选项逐个输入 | `sdv_invalid_arguments` | sdv | 参数错误码 1，不执行目标。格式为 json 且选项未知时 stdout 有一个失败对象，格式本身无效时 stdout 为空且 stderr 有诊断。依据 `design.md:194-205`、`design.md:274-281` |
| Writer failures cannot report success | writer 在 write/flush 两种位置分别失败 | `sdv_output_failures` | sdv | 非零码 2，清理实际执行；依据 `design.md:274-281` |
| The Core executable runs registered commands | 执行 codeagent-core --version/--help/json/未知项，并验证无参数调用、旧服务和运维参数 | `sdv_product_cli_process` | sdv | 成功码 0，错误码 1，stdout 无启动日志，无参数时提示 --data-dir，原服务和运维帮助可用，见 D1-8 |
| Development command forwards user arguments | 运行 cargo run dev 的版本、帮助、JSON 命令 | `sdv_product_cli_process` + 开发命令验收 | sdv + 手动 | 输出和退出码与直接调用 codeagent-core 相同，dev 之后的参数保留原顺序，见 D1-8 |

表内依据指向本次新设计锁定的行为，不把尚未写出的实现作为 oracle。布尔/别名/格式集合按 D1-3、D1-6、D1-7 逐值测试；不以从实现读取的常量生成 expected。

## Review Focus

1. 一个组注册成功后其后续 apply 失败：命令不得残留，测试 `sdv_failed_startup` 与 `sdv_group_revocation`，归属注册表实现任务。
2. 别名占用同一路由：不能留下半注册内容；测试 `sdv_registry_conflict`，归属注册表实现任务。
3. `inspect --help` 使用该组声明，`inspect show -- -h` 将 -h 作为位置参数。测试 `sdv_dynamic_help_and_parse`，归属解析实现任务。
4. 规范化把合法参数改成无效值时禁止进入授权。执行监听器换掉已授权的调用对象时禁止调用端口。测试 `sdv_normalize_then_authorize` 和 `sdv_dispatch_wrapper`，归属编排实现任务。
5. 输出 flush 失败而命令已返回成功：不能报告成功或跳过清理；测试 `sdv_output_failures`，归属输出与宿主收尾任务。
