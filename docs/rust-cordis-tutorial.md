# Rust Cordis Tutorial

从一个打印启动消息的函数插件开始，逐步给它加入会话资源、共享服务、事件和配置，最后接到 CodeAgent 的工具目录。每一章都给出代码、命令和预期输出，可以先运行，再修改代码观察变化。

章节推进参考 [DSH Cordis Tutorial](https://deepseek-harness.github.io/deepseek-harness/develop/cordis-tutorial/)。下面的代码使用本仓库的 Rust API；TS 的写法和运行行为只在相关步骤中对照说明。查某个方法时，可以切回顶部的 Overview。

前六章按 TS Cordis 的原语和作者模型组织 Rust 用法。第七章展示一个宿主的适配例子；宿主的现有结构不决定框架 API。完整签名与主动语义差异继续从统一 API 页面查阅。

## 准备工作

在 CodeAgentCore 仓库根目录打开终端，先按仓库的 [工具链配置](../rust-toolchain.toml)准备 Rust 工具链。Windows PowerShell 中执行：

```powershell
. ./scripts/enter-dev-env.ps1
cargo run --locked -p cordis-rs --example cordis_tutorial -- 1
```

看到 `agent ready` 和 `chapter 1: passed` 就准备好了。首次运行需要编译依赖；后续各章复用构建结果。Linux 或 macOS 使用已配置的 Rust 工具链，直接执行 `cargo` 命令。

前六章的完整代码在 [cordis_tutorial.rs](../crates/cordis/cordis-rs/examples/cordis_tutorial.rs)。命令最后的数字选择章节，改成 `all` 可以一次运行全部检查点。第七章使用 `agent-plugins-tool` 中的 [独立示例](../crates/core/plugins/tools-and-extensions/tool-execution/examples/cordis_tutorial.rs)。这些命令不调用模型，也不需要 API Key。

页面里的 Rust 片段直接从可编译示例提取。后续章节只展示这一步新增的部分；重复的 `Plugin` 声明和示例启动代码可以在完整源码中查看。

## 1. 第一个 Plugin

先让 Agent 启动时打印一行消息。`agent_banner()` 返回一个 `FunctionPlugin`，Cordis 加载它时执行传入的函数。以后要增加服务、监听或后台任务，也从这个函数开始。

### 1.1 写下插件入口

<!-- tutorial:snippet core:first-plugin -->

函数拿到本次运行的 `ctx` 和共享的配置，完成初始化后返回 `Ok(())`。函数返回表示初始化结束；插件仍然处于运行状态，直到被停用、重启或卸载。这里的配置类型是 `()`，表示没有配置项；`Arc<()>` 是框架传来的共享配置值。

`FunctionPlugin::new` 接收名字和初始化函数，默认没有服务依赖。需要服务时用 `.inject(spec)` 声明，需要检查配置时用 `.validate(check)`。这些操作复用同一个插件运行模型；不需要先编写四个关联类型和空的准备、依赖方法。第五章再介绍需要分别处理原始配置和准备后输入时使用的 `Plugin` trait。

Rust 中 `Result<T, E>` 表示成功时得到 `T`、失败时得到 `E`；后面代码里的 `?` 会把当前错误交给调用方处理。`async fn` 内可以用 `.await` 等待异步操作完成。

### 1.2 交给运行时加载

启动器创建 `Runtime`，通过 `plugin` 传入插件与原始配置；配置准备由框架完成。下面这段是示例启动器做的事。业务插件只需要提供上面的插件工厂。

<!-- tutorial:snippet core:first-run -->

`plugin` 返回的 `fiber` 是这次挂载的控制句柄。`ready()` 等到本轮启动判断完成，再检查状态是否为 `Active`；`dispose()` 等待卸载和清理完成。本例最后主动卸载，方便命令执行完退出。

```powershell
cargo run --locked -p cordis-rs --example cordis_tutorial -- 1
```

预期输出（省略 Cargo 的编译信息）：

```text
agent ready
chapter 1: passed
```

可以试一试：修改 `agent_banner` 中初始化函数打印的文字，再执行同一命令。修改返回值为 `Err(io::Error::other("startup failed"))` 时，启动会返回错误，提醒你插件没有启动成功。

继续查阅：[FunctionPlugin](rust-cordis-api/index.html#api-sdk-functionplugin)、[PluginRunContext](rust-cordis-api/index.html#api-pluginruncontext)、[FiberHandle](rust-cordis-api/index.html#api-fiberhandle)。TS 中对应的是函数插件与挂载返回的 fiber；Rust 在函数签名中显式声明配置和返回错误的类型。

## 2. Lifecycle & Effect

Agent 打开会话监听后，配置更新或插件退出时也要关闭它。如果只写“启动监听”，下一次加载就可能又多出一份。资源建立时登记清理动作，Cordis 才知道插件停止时该做什么。

### 2.1 用 effect 一起建立资源和清理

`SessionWatch` 用一个共享的 `AtomicBool` 表示会话监听是否打开，先观察最小的打开、关闭过程。换成真实连接时，关闭连接的代码就放在同一个清理回调里。

<!-- tutorial:snippet core:cleanup -->

`ctx.effect` 立即执行初始化，并收集返回的关闭动作。插件结束时，框架调用关闭动作并等待完成；需要提前结束时，可以关闭返回的资源组。丢弃控制值不会撤销清理责任。

`Arc` 让插件和清理回调持有同一份状态；`AtomicBool` 让它们可以安全地读写这个布尔值。它们是 Rust 的共享状态工具，具体清理时机仍由 Cordis 管理。

常用操作：

- 用 `ctx.effect(setup)` 初始化资源并返回关闭动作；异步初始化使用 `ctx.effect_async(setup).await`。
- 对已经取得的资源补充关闭动作时，使用 `defer` 或 `defer_sync`，并处理登记失败时的资源释放。
- 用 `fiber.dispose().await` 主动结束整次挂载，并检查 `cleanup_failures`。
- 服务发布、事件监听和 `ctx.plugin` 创建的子插件已经登记到本轮运行中，跟随所属插件清理。

### 2.2 观察卸载完成的时刻

<!-- tutorial:snippet core:dispose -->

`active()` 是示例里的辅助函数：等待 `ready()` 并断言状态为 `Active`。最后一个断言发生在 `dispose().await` 返回之后，因此此时监听必须已经关闭。

```powershell
cargo run --locked -p cordis-rs --example cordis_tutorial -- 2
```

```text
session watch opened
session watch closed
cleanup complete
chapter 2: passed
```

可以试一试：删掉清理回调里的 `open.store(false, ...)`，命令会在卸载后的断言处失败。这个检查能够发现“插件停了，资源还活着”的问题。

继续查阅：[effect](rust-cordis-api/index.html#api-pluginruncontext-effect)、[effect_async](rust-cordis-api/index.html#api-pluginruncontext-effect-async)。只登记结束动作的 `defer` 与初始化并收集清理的 `effect` 有不同的资源归属和取消规则。

迭代式资源初始化也可以使用同一个 `ctx.effect`：用 `sdk::Effect::iter` 或 `try_iter` 返回同步清理序列，异步产出用 `stream` 或 `try_stream`。框架逐项收集并逆序清理；异步流关闭时等待已经开始的产出，再停止推进。完整的可运行用法见 [作者示例](../crates/cordis/cordis-rs/examples/plugin_author.rs)，包括监听登记接管和 `InternalGet/InternalSet` 控制钩子。


## 3. Service & inject

现在让两个插件协作：一个保存会话笔记，另一个在 Agent 读取文件前记录待办。调用方需要“保存笔记”这项能力，不需要知道提供方以后会改用内存还是数据库。

### 3.1 定义共享能力

先定义 `SessionNotes`，它有两个普通 Rust 方法：往指定会话追加一条笔记，以及读取该会话的笔记数量。实现 `Service` 后，Cordis 就可以按这个类型发布和查找它。

<!-- tutorial:snippet core:service-contract -->

`Mutex` 保护共享的笔记表。这里是一份服务实例，里面按 `session` 保存多份数据。`session-a` 的笔记不会进入 `session-b`；隔离规则写在服务业务方法里。调用者也必须传入经过应用确认的会话身份。

正式拆成不同 crate 时，共享的 Service 类型和调用约定应放在双方都依赖的契约 crate。提供方可以更换实现，调用方继续使用同一个契约。

### 3.2 提供方发布，调用方声明依赖

`NotesProvider::apply` 创建服务并发布：

<!-- tutorial:snippet core:publish -->

`NotesClient` 声明需要 `SessionNotes`，随后在 `apply` 里读取并使用它：

<!-- tutorial:snippet core:inject -->

`ctx.get::<SessionNotes>()` 得到绑定到本轮运行的服务引用；通过 `call` 调用业务方法，框架在调用期间保留提供方资源。`inject` 告诉 Cordis：只有这项服务就绪，才启动这个调用方。依赖消失时，调用方也会退出；依赖恢复后，框架可以再次启动它。

常用操作：

- 提供方用 `ctx.provide(Arc::new(service))` 发布本轮拥有的服务。
- 调用方用 `InjectSpec::none().require::<S>()` 声明必需服务。
- 在初始化函数或 `apply` 中用 `ctx.get::<S>()` 获取已绑定的服务，通过 `call` 或 `call_async` 调用。
- 只想保留数据快照而不保留提供方运行资源时，阅读高级接口 `service_snapshot`；它不代替受生命周期保护的服务调用。

### 3.3 先加载调用方会怎样

示例故意先挂载 `NotesClient`，再挂载提供方：

<!-- tutorial:snippet core:dependencies -->

`Pending` 表示当前缺少依赖。`ready()` 也可能返回这个状态；它并不承诺插件一定会变成 `Active`。检查 `missing_dependencies` 可以知道正在等什么。

```powershell
cargo run --locked -p cordis-rs --example cordis_tutorial -- 3
```

```text
waiting for: tutorial.session-notes
session-a notes: 1
session-b notes: 0
chapter 3: passed
```

可以试一试：把调用方中的 `session-a` 改成 `session-b`，同时调整数量断言，就能观察另一份会话状态。这里的笔记保存在内存中，`NotesProvider` 每次 `apply` 都创建新表；要在重启后保留笔记，需要接入持久化实现。

继续查阅：[provide](rust-cordis-api/index.html#api-pluginruncontext-provide)、[get](rust-cordis-api/index.html#api-pluginruncontext-get)、[InjectSpec](rust-cordis-api/index.html#api-injectspec)。TS 对应的是发布服务、`inject` 声明和 `ctx` 上的服务访问。

## 4. Event

工具运行结束后，日志插件、统计插件都可能想知道结果。发出通知的一方可以只描述“发生了什么”，由当前装配的监听插件自行响应。需要找一个答案，或者让多个插件共同修改提示词时，也可以用事件，但要选择相应的分发操作。

### 4.1 先写清消息类型

<!-- tutorial:snippet core:event-types -->

`Args` 是发送的数据，`Output` 是返回结果的类型。三个事件分别表达“工具结束通知”“查找工具提供方”“构建提示词”。它们的名字使用 `tutorial/` 前缀，避免与应用已有事件混淆。

### 4.2 on 与 parallel：通知工具已结束

普通 `plugin()` 安装的监听在 `on` 调用时公开，异步初始化仍在等待时也能接收事件；初始化失败或插件退出会撤销。普通插件无需调用额外的公开时机控制方法。

<!-- tutorial:snippet core:notification -->

`ctx.on` 登记并自动移除监听，`Listener::sync/new` 分别表达同步与异步回调。普通监听只传回调，不必填写默认选项；需要头插等设置时，在监听上调用 `.options(...)`。`parallel(args).await` 默认广播并等待所有选中的监听完成；增加第二个监听，就会有两个插件收到同一条通知。

监听和派发沿用 TS 的原语名。`emit()` 立即执行同步前沿，并由框架继续推进挂起的异步回调；`parallel().await` 等待全部结束后聚合错误。普通插件无需另选 observe/around 注册入口。

### 4.3 serial：找一个能处理的提供方

<!-- tutorial:snippet core:query -->

回应方返回 `None` 表示自己不处理，返回 `Some(value)` 表示已经给出答案。`serial` 按顺序等待第一个终止值。None、false 和 unit 继续，0 和空字符串终止；这里以 Option 表达是否命中。原生 `query` 接受 Some(false) 的规则保留为明确的高级扩展。

### 4.4 waterfall 与 next：共同构建提示词

第一个监听在问题前加上规则，并在返回后追加追踪信息。第二个监听检查输入；包含 `secret` 时直接返回拒绝结果，其余情况继续向后传。

<!-- tutorial:snippet core:waterfall -->

`next.run(text)` 把输入交给后面的监听；最后没人再处理时，调用传给 `waterfall` 的默认函数。先进入的监听可以在 `.await` 返回后继续修改最终结果。

next 拥有续链，run 调用即开始执行，返回 Future 不借用 next。可以保存或 clone；丢弃等待不会取消下游。重复调用共享剩余监听游标，监听用尽后可再次执行默认函数，因此默认函数使用 Fn + Sync。保存续链期间不要同时等待它保留的监听 owner 退出。

<!-- tutorial:snippet core:waterfall-run -->

第二个问题被直接回答，所以默认函数总共只执行一次。这个 `denied` 分支用来展示短路；真实权限检查需要使用应用的权限服务和可信身份。

常用操作：

- 通知一件已经发生的事：`on/once` 登记监听，再用 `emit` 或 `parallel`。
- 需要一个处理结果：使用普通监听和 `serial/bail`。
- 需要包装、修改或提前回答一条处理链：使用环绕监听和 `waterfall`。
- 只想观察 waterfall 时，记得调用 `next.run(...)`；直接返回会让后续监听和默认函数都跳过。

```powershell
cargo run --locked -p cordis-rs --example cordis_tutorial -- 4
```

```text
finished: read_file
provider: builtin/read_file
prompt: rules | explain src/main.rs | trace
prompt: denied | trace
chapter 4: passed
```

可以试一试：去掉第二个监听的 `secret` 判断，两次调用都会进入默认函数，最后的次数断言就会失败。把第一层 `.await` 之后追加的 `trace` 改掉，可以观察返回途中处理结果的顺序。

继续查阅：[on](rust-cordis-api/index.html#api-pluginruncontext-on)、[emit](rust-cordis-api/index.html#api-context-emit)、[serial](rust-cordis-api/index.html#api-context-serial)、[waterfall](rust-cordis-api/index.html#api-context-waterfall)。TS 中对应的监听和分发接口可以在各 API 的固定版本链接中查看。

## 5. Config

Agent 每轮最多执行多少步，应该由配置决定。`max_steps = 0` 是无效输入，加载前就应该报错，避免启动后才在某次执行中发现问题。

### 5.1 在 prepare 中检查输入

<!-- tutorial:snippet core:config -->

`Config` 是外部输入，`Input` 是检查后交给运行阶段的值。这里两者使用同一个类型；需要把路径、字符串或其他原始值转换成运行数据时，可以让它们使用不同类型。

### 5.2 验证坏配置没有进入 apply

<!-- tutorial:snippet core:config-run -->

`plugin(StepBudget, config)` 内部先调用插件的 `prepare`。无效配置会返回准备错误，不创建实例；准备成功后执行 `apply`，初始化失败通过同一次等待返回启动错误。普通挂载始终使用 `plugin`。

```powershell
cargo run --locked -p cordis-rs --example cordis_tutorial -- 5
```

```text
invalid config: rejected before apply
max steps: 4
chapter 5: passed
```

可以试一试：把有效配置改成 `max_steps: 8`，输出随之变化。业务参数仍可继续在 `prepare` 中校验；统一的字段校验辅助见 `sdk::validation`。

常用操作：

- 在 `prepare` 完成输入校验和转换，在 `apply` 中使用准备后的值。
- 修改已加载插件的配置，用 `fiber.update::<MyPlugin>(config).await`，处理准备错误、提交错误和否决结果。
- 插件想保留当前运行、在每次操作读取新值时，阅读 `ConfigRef` 与 `on_update_decision`；这需要插件明确实现更新策略。

普通更新在调用时开始，丢弃等待不撤销已经开始的操作。Loader 需要先审查候选、保存基准修订或保留失败实例时，才使用显式的 `prepare_update + update_prepared` 或 `PreparedPlugin + mount/spawn`。这类候选仍可能在提交时因修订变化被拒绝。

插件需要配置中间件、投影或 schema 元数据时，在 `Plugin::config_protocol` 返回相应声明，随后继续通过 `plugin(plugin, config)` 安装。

继续查阅：[Plugin::prepare](rust-cordis-api/index.html#api-plugin-prepare)、[ConfigRef](rust-cordis-api/index.html#api-configref)、[on_update_decision](rust-cordis-api/index.html#api-pluginruncontext-on-update-decision)。TS 教程中的 schema 和 volatile 字段属于它的配置方案，Rust 在这里通过 `prepare` 和显式更新策略表达。

## 6. Composition & HMR

一个 Agent 可以把启动提示和会话监听组合成一组插件。希望它们整体退出时，用父插件管理子插件；开发中保存代码就想看到新版效果时，再让 Loader 负责重新编译和替换。

### 6.1 用 plugin 建立父子关系

`AgentApp::apply` 调用下面的函数，挂载第一章 `agent_banner()` 返回的函数插件和第二章的 `SessionWatch`：

<!-- tutorial:snippet core:composition -->

`ctx.plugin` 把子插件归到当前插件名下。这里还主动重启了一次监听：旧一轮先关闭，新一轮再打开。Fiber 仍是这一项挂载的控制句柄，`generation_id` 用于区分前后两轮运行。

示例最后只卸载父插件：

<!-- tutorial:snippet core:composition-run -->

`clean()` 是检查卸载结果的辅助函数。它返回时，父插件的子插件也已经清理。运行：

```powershell
cargo run --locked -p cordis-rs --example cordis_tutorial -- 6
```

```text
agent ready
session watch opened
session watch closed
session watch opened
child restarted: new generation
parent active
session watch closed
children cleaned: true
chapter 6: passed
```

### 6.2 把同一个 Plugin 放进可编辑目录

上面的 `restart()` 再次执行当前已编译的实现。现在让 Loader 监听源文件，编译你保存的新实现。插件继续使用第一章的函数工厂。

在仓库根目录创建练习目录：

```powershell
New-Item -ItemType Directory -Force tmp/cordis-tutorial/banner/src
```

创建 `tmp/cordis-tutorial/banner/Cargo.toml`：

```toml
[workspace]

[package]
name = "tutorial-banner"
version = "0.1.0"
edition = "2024"

[dependencies]
cordis-rs = { path = "../../../crates/cordis/cordis-rs" }
```

把第 1.1 节的完整代码放进 `banner/src/plugin.rs`，然后创建 `banner/src/lib.rs`：

```rust
mod plugin;

pub fn plugin() -> cordis_rs::sdk::FunctionPlugin<()> {
    plugin::agent_banner() // 工厂返回同一个普通插件入口
}
```

创建 `tmp/cordis-tutorial/cordis-plugins.json`：

```json
[
  {
    "id": "agent-banner",
    "manifest": "./banner/Cargo.toml",
    "factory": "plugin",
    "config": null
  }
]
```

这里 `config: null` 对应 Rust 的 `()`。`factory` 指向普通的插件工厂；Loader 生成动态加载所需的入口，作者继续维护原来的插件源码。

### 6.3 保存源码，观察替换

从仓库根目录启动教程配套的最小开发宿主：

```powershell
python -B scripts/run_cordis_dev.py --package cordis-loader --example tutorial_host --target-dir target/cordis-tutorial -- tmp/cordis-tutorial
```

它打印进程 PID，随后编译并加载目录中的插件。等待看到：

```text
tutorial host pid=<本次进程的 PID>; press Enter to stop
agent ready
```

保持终端打开，把 `banner/src/plugin.rs` 中的消息改成 `agent ready: new prompt rules` 并保存。等待编译完成，同一个宿主终端会出现：

```text
agent ready: new prompt rules
```

还可以在源码中临时写一个编译错误，观察终端中的 `loader:` 错误，再修正并保存。编译或配置准备失败会保留旧实例；进入新版 `apply` 后失败则走恢复流程，结果会明确报告。练习结束时，在宿主终端按回车，宿主停止监听并卸载插件。

常用操作：

- 父插件需要同时管理一组能力时，用 `ctx.plugin`。
- 同一份已编译代码需要重新初始化时，用 Fiber 的 `restart`。
- 开发时修改源码，由开发宿主的 Loader 完成编译、替换和监听停止。
- 插件没有输出时，先看加载错误，再看 Fiber 是否为 `Pending`、缺少哪个依赖。

这个开发入口运行受信任本机代码，使用同一 Rust 工具链和宿主构建产物。保留 `target/cordis-tutorial` 目录供 Loader 复用。替换会先清理旧实例再启动新版，期间可能没有服务；旧模块代码保留到进程退出，当前上限为 64 个模块。累计达到上限会拒绝继续加载，这项限制仍在 [CORDIS-FU-006](cordis-followups.md) 中跟进。共享契约发生变化时，需要同时考虑调用方的版本和迁移。

开发宿主源码见 [tutorial_host.rs](../crates/cordis/cordis-loader/examples/tutorial_host.rs)，Loader 的实现边界见 [README](../crates/cordis/cordis-loader/README.md)。继续查阅：[plugin](rust-cordis-api/index.html#api-pluginruncontext-plugin)、[restart](rust-cordis-api/index.html#api-fiberhandle-restart)。

## 7. 接入 CodeAgent

把前面的服务调用方式用于 CodeAgent 已有的 `ToolCatalog`：注册一个 `plan_file_review` 工具，输入文件路径，返回一条检查计划。用直接调用验证目录发布、参数处理和卸载，接着再把这些职责放回应用装配中。

### 7.1 注册工具描述和处理函数

下面使用的是 `agent-plugins-tool` 已有的类型：

<!-- tutorial:snippet tools:tool-catalog -->

`ToolDescriptor` 保存名称、版本和参数描述；处理函数接收 JSON 文本并生成检查计划。当前 `ToolCatalog` 会保存 schema 字符串，处理函数仍负责实际解析和校验参数，所以这里明确拒绝缺少 `path` 的输入。

### 7.2 从另一个 Plugin 调用

`ToolClient` 声明依赖工具目录，使用同一个已公开的 `ToolCatalog` 类型获取服务：

<!-- tutorial:snippet tools:tool-client -->

这与第三章的 `SessionNotes` 使用方法相同。业务接口换成了 CodeAgent 的工具目录，Cordis 仍负责等待依赖和管理这次插件运行。

### 7.3 组合并检查清理

<!-- tutorial:snippet tools:tool-run -->

`ToolCatalogPlugin` 发布启动时装配好的目录。调用方结束后，再卸载提供方，最后确认发布目录中已经找不到该服务。

```powershell
cargo run --locked -p codeagent-plugin-tool-execution --example cordis_tutorial
```

```text
tool result: review plan: inspect src/main.rs
invalid arguments: rejected
tool catalog removed
chapter 7: passed
```

可以试一试：给 `tool_catalog()` 再加入一个只生成计划的工具，然后在 `ToolClient` 中按名称调用它。工具处理函数可以继续单独验证，Cordis 入口只负责把装配好的能力发布出来。

接入完整应用时，工具向模型暴露的目录、会话权限和实际执行路由还需要由应用连接。当前示例验证了 `ToolCatalog` 的直接调用；任意新插件工具自动进入模型目录的进度见 [CORDIS-FU-003](cordis-followups.md)。真正执行文件或其他副作用前，应接入应用已有的 Gateway 和审批流程。

项目内的业务入口放在 `src/plugin.rs`，通过 crate 根重新导出公共类型；生命周期回归放在 `tests/plugin.rs`。可以从 [ToolCatalogPlugin](../crates/core/plugins/tools-and-extensions/tool-execution/src/plugin.rs)、[ToolGatewayPlugin](../crates/core/plugins/tools-and-extensions/tool-execution/src/plugin/gateway.rs) 和 [目录与依赖边界](plugin-boundaries.md) 继续看实际装配。

现在可以按任务回到 API 参考：共享能力看 Service，通知和处理链看 Event，资源关闭看 Effect，父子插件和重启看 Plugin，随调用传递的上下文看 Context。
