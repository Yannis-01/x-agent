# Rust Cordis：设计、用法和热插拔

一方和三方使用同一个 `cordis-rs::Plugin` 契约；普通函数用已有 `FunctionPlugin` 表达，Loader/HMR 负责独立编译和热更新。原单独 Worker 作者接口已撤除。用法与限制见 [插件开发指南](cordis-plugin-guide.md#同一套插件写法与源码热更新)。WASI 暂缓。

普通 Rust 插件通过通用 Loader 独立编译和加载，开发入口及限制见 [Loader README](../crates/cordis/cordis-loader/README.md)。受信任开发入口尚未连接正式签名包与沙箱流程。

我们的目标是让插件在服务运行时加入、退出和换版，同时保证正在执行的调用有明确结果、旧资源会清理、失败不会偷偷改掉当前版本。TS Cordis 已有的功能需要在 Rust 中提供；写法可以符合 Rust 习惯，但不能把缺少功能解释成“换了设计”。

当前版本是 `cordis-rs 0.2.0`，还没有承诺 1.0 接口稳定。核心由本项目实现，默认生产依赖是 Tokio、futures-util 和 thiserror；可选 environment SDK 增加 regex。没有套用其他 Rust Cordis 框架。参考过上游的日志、列表及配置错误显示规则，环境解析也有上游规则来源，许可见 [第三方说明](../crates/cordis/cordis-rs/THIRD_PARTY_NOTICES.md)。

## 先看哪些文档

| 需要知道什么 | 看哪里 |
|---|---|
| 准备写插件，从哪里开始 | [插件开发入门](cordis-plugin-guide.md) |

具体签名和行为以 [统一 API 文档](rust-cordis-api/index.html) 为准，问题和临时方案记录在 [工程跟进](cordis-followups.md)。本文解释设计与用法。

## 一次插件运行由谁负责

`Runtime` 管理插件，由宿主传入 Tokio 执行器。`Plugin` 描述配置准备和启动过程。一次插件可以因为配置变化或依赖变化而多次启动；每次启动都有自己的资源，不能让上一次的句柄改动下一次的资源。

普通函数插件使用 `FunctionPlugin::new(name, callback)`，按需追加 inject/validate。完整 trait 的 inject 默认无依赖；分阶段准备和按输入声明依赖仍可显式实现。

`Context` 用来读服务、发送事件、选择隔离范围和装配插件。`PluginRunContext` 管理本次运行创建的资源。普通 `Context` 不能重新取得 `PluginRunContext`，避免不清楚资源应该由谁清理。它们不是安全沙箱；进程内 Rust 插件仍然是受信代码。

框架捕获 panic 的处理依赖 Rust 的 unwind（展开）模式。本项目使用该模式；若宿主编译时选择 `panic=abort`，Rust 会直接结束进程，无法继续执行框架清理。

- `scope.plugin(plugin, config)` 启动附属插件并内部完成配置准备。父插件结束时会等待它停止和清理。
- 根 `Context::plugin(plugin, config)` 启动独立插件；运行上下文的同名入口启动附属插件。显式候选宿主保留 `spawn/mount`。
- 丢弃 `FiberHandle` 不等于卸载插件；需要显式请求停止并等待完成。

业务插件放在 `crates/core/plugins/<业务域>/<L2>/` 时，Cordis 适配代码统一写在 `src/plugin.rs`。工具、模型、存储的业务代码继续放在自己的模块。

## 查找插件和按定义分组

需要运行中管理有稳定 key 的加载项时，使用可选 loader 中的 `LiveLoader`。它组合现有的父子插件、配置更新和清理机制，支持增删、启停、重启、嵌套分组和同一加载器内的移动；操作修订与原生 Fiber 配置修订都会检查。普通 `LoadPlan` 仍然用于执行一次装配计划。用法和失败处理见[运行中加载说明](cordis-plugin-guide.md#在运行中管理加载项)及[分组说明](cordis-plugin-guide.md#在运行中管理分组)。

`context.registry().fibers()` 列出运行实例；`plugin_groups()` 列出插件定义身份及各自实例。因此 `registry.len()` 是实例数，`registry.plugin_groups().len()` 是定义数。两个函数插件即使名称相同，也可以是不同定义；同一个函数插件的克隆共享定义身份，结构体插件默认按 Rust 类型归为同一定义。

每次查询按各组仍在注册表中的最小实例编号排序，组内也按实例编号排列。最早的实例退出后，这一组在下次查询时的位置可能变化；管理界面需要稳定顺序时，应按包 ID 或名称明确排序。这与 JS Map 按定义首次插入顺序迭代不同。

返回的 `PluginGroupSnapshot` 成员列表不会自动变化，但句柄的状态可以继续变化；等待依赖、失败和正在退出的实例都可能在列表中。快照保留控制句柄和状态信息，不会阻止已登记的资源清理；这不等于立即释放所有 Rust 值的内存。`FiberHandle::plugin_identity()` 在实例退出后仍能读取原定义身份；这个身份只用于当前进程，不能拿来持久化包 ID。

枚举后可以用 `delete_plugin(identity)` 卸载同一定义的实例，或用 `remove_plugins::<P>()` 按 Rust 插件类型批量卸载。它们先通知全部选中实例停止，再逐个等待，避免先等提供方、依赖方却还没收到停止通知的情况。

## 服务怎么发布，谁可以修改

`scope.provide(Arc<S>)` 发布一个服务，返回 `ServicePublication<S>`。这个句柄不能 Clone，只有持有它的代码可以修改、刷新或移除这次发布的服务。以后再次发布同类型服务，旧句柄也不能改动新服务。

丢弃这个修改句柄不会停止服务；服务仍由本次插件运行负责清理。以后需要修改或提前移除时，应保存句柄。

同一运行时中，已经提交过的服务名称会绑定到一个 Rust 类型；移除发布后，也不会自动允许另一个类型复用这个名称。在线换版的 v1、v2 应发布同一个服务类型 S，把不同实现放在这个类型的枚举、配置或业务 trait 对象中。只把两个不同结构体的 NAME 写成相同字符串，不能完成类型安全的替换。

服务在启动时暂存，`apply` 成功且依赖仍有效后提交。普通 `plugin()` 的监听、监听注册检查和发送检查在登记时即时公开，外部可能在初始化完成前回调；插件应在注册前准备好回调需要的状态。显式 `PreparedPlugin + spawn/mount` 默认暂存事件入口，提交时才公开。启动失败会撤回已登记资源，但不能撤销此前已发生的回调副作用。插件开始结束后不再接收新资源。

显式候选装配时，本次运行自己的 Context 可以使用刚登记的候选监听和发送、注册检查，供初始化时内部协作；其他插件及根 Context 在提交前仍看不到这些候选。派生 Context 保留本次运行的身份。启动失败会关闭这些候选，保存的旧快照不能重新执行；启动期间已经执行过的 once 也不会在提交后再次生效。

`service_snapshot` 和宿主目录查询 `lookup_service/peek_service` 返回的 `Arc<S>` 只能保证值的内存还在，不能保证数据库连接、后台进程等外部资源还可用。跨异步调用使用 `ServiceLease<S>`，它保证这次调用结束前不会清理对应服务。多个 clone 共享同一次保留，最后一个释放后才能继续清理。

`get::<S>()` 返回的 `ServiceRef` 保存本次调用方，每次调用时临时取得这个保证，空闲的引用不会一直阻止插件退出。`call/call_async` 的回调同时取得服务与调用方 Context，并记录调用关系，方便发现循环等待。

插件应通过 PluginRunContext 读取本次运行声明的依赖。`Context::lookup_service/peek_service` 是按服务位置读取目录的反射查询，不检查插件的依赖声明，也不是权限隔离。保存的旧 Context 不会恢复已结束的依赖绑定和 ServiceRef 调用权限，但反射入口仍然独立存在。

不要一边长期持有无关的 ServiceLease，一边等待对应插件完全停止；先释放它，或在 `call` 中执行需要等待的操作。

## 停止、换版和旧调用

`retire()` 表示正常退出：先拒绝新调用，等待已经进入的服务调用和事件回调结束，再取消后台任务、停止附属插件并清理资源。`dispose()` 表示立即取消。正常退出期间可以升级为立即取消，已经取消后不能恢复成正常运行。

带 `request_` 的方法只发出请求，不表示清理已经完成。需要知道最终结果时必须 await。调用者取消等待，也不会取消框架已经接管的清理。

`sdk::ServiceSlot<S>` 把在线换版的步骤组合好：

1. 在隔离位置启动新插件，旧版本继续服务。
2. 确认新插件已运行并发布了所需服务；失败则清理新插件，保留旧版本。
3. 检查调用方提供的版本修订号，防止两个升级互相覆盖，然后一次切换服务路由。
4. 新调用使用新版本；旧调用保留原版本，直到执行结束。
5. 旧版本没有调用后再清理。可以禁用后重新启用，也可以关闭整个 ServiceSlot。

它一次切换一个服务，不提供多个服务一起提交的事务，也不提供 Rust 动态库 ABI。原生新代码需要重新编译宿主；签名 Worker/WASI 包使用应用层插件管理器。

## 自定义资源可以换一个插件负责清理

`scope.owned_cleanup(label, cleanup)` 登记一个可移交的自定义清理。调用 `detach()` 后，原插件不再负责这项清理；用另一个 scope 的 `adopt_cleanup()` 接收它。接收失败时，错误对象里的 `cleanup` 会把句柄还给调用者，可以重试或主动清理。

这些句柄不能 Clone，同一 Runtime 中始终只有一个清理所有者。已经开始执行的清理不能再移动；反复移动不会增加包装层。丢弃独立的 DetachedCleanup 会请求异步清理并报告错误，想确认完成仍需 `dispose().await`。

如果需要保留整组服务、监听和任务，可以把它们放在一个附属插件中，通过 `scope.mount_transferable(prepared)` 启动，取得 `OwnedPlugin`。它的 `detach()` 返回独立的 `DetachedPlugin`，再用新 scope 的 `adopt_plugin()` 接收。原父插件结束时不再停止已移交的子插件，新父插件负责等待它退出。

这不会重启子插件：实例编号、当前运行、服务、监听和任务保持原样。定义位置、配置、事件范围和服务依赖也保持原样，不会自动获得新父插件的权限。接收失败时，错误对象里的 `plugin` 归还完整句柄；不同 Runtime、已关闭的接收方、自我管理或父子环都会被拒绝。反复移交不会积累清理包装层。

丢弃 `OwnedPlugin` 不会卸载子插件，父插件仍负责清理。丢弃 `DetachedPlugin` 会请求清理，确认完成要等待 `dispose()`。普通 `mount` 不保留移交权，需要该功能时应在创建时选择 `mount_transferable`。

这些方式提供了 TS `Fiber.leak` 的部分用途。Rust 不允许从任意旧服务、监听或任务句柄中单独取出清理责任，避免破坏它们与原运行的关系；需要一起移交的资源应放入独立子插件。

## 加载插件与安装业务包

通用 Loader 可以在运行中编译、装配、替换和卸载普通 Rust 插件，教程宿主与原生 HMR 示例验证这条路径。插件的类型化契约、资源和旧调用保留仍由同一个 Cordis Runtime 管理。

Core 的签名包在线安装、首次角色绑定和管理界面属于应用工作，本 MR 不提交这些增量；不能把 Loader 的装配能力等同于产品安装流程。现有 Core MVP 仅按新框架接口做配套修改。

## 事件、依赖和后台任务

事件使用类型声明参数和输出。`on(listener)` 与 `once(listener)` 默认登记普通监听；定制选项写在 `listener.options(options)`。`emit/parallel/serial/bail(args)` 和 `waterfall(args, terminal)` 默认 Broadcast，定向发送使用 `ctx.with_event_routing(routing)`，派生保留当前 owner。公共入口沿用 on/once/emit/parallel/serial/bail/waterfall；普通回调参与不同派发方式，middleware 也通过 on 注册。serial 及 bail 的同步扫描跳过 false、None 和 unit，0、空字符串终止。bail 遇到异步监听立即返回已启动的 BailResult::Promise，即使它最终解析为 false/None 也不再扫描后续监听；同步值由 Value 表达，两种分支均可 await。原生 query 的 Some(false) 规则仅作为高级扩展保留。

waterfall 的 EventNext 拥有续链，run 调用即启动，返回 Future 不借用 next；保存、clone 与放弃等待都可继续。重复 run 共享剩余游标，监听用尽后可再次运行 terminal，因此默认 terminal 为 Fn + Sync。保存续链也保留未调用监听的 owner，不能同时等待这些 owner 退出；用完后释放续链。

框架回调自动经 Runtime 的 FIFO 反应队列继续，框架 await 对已就绪结果也保留反应边界。宿主需要纳入同一队列的入口可用 Runtime::run；普通插件不需手动调度。用户 Future 内部的 Ready await 不会自动暂停，需要对应 JS 时序时在该源码位置使用 `sdk::await_future(future).await`；空边界用 `sdk::yield_now().await`，具体归因见 [API 行为说明](rust-cordis-api/index.html)。外部 Tokio 任务和完整 JS 宏任务调度不在此保证内。

| 派发方式 | 哪些监听会收到 |
|---|---|
| `Broadcast` | 全部范围及全局监听 |
| `GlobalOnly` | 只有明确声明为全局的监听 |
| `TargetAndAncestors(范围)` | 目标范围及其父级的监听，加上全局监听 |
| `Subtree(范围)` | 目标范围及其后代的监听，加上全局监听 |

带范围的两种方式都会检查范围来自同一个运行时；发送前检查也按对应范围筛选。选择器和退出、once、初始化期间的公开时点继续使用同一套机制。

`Dispatch::filter` 可以根据插件、作用范围、监听类型和优先级筛选已捕获调用，也可以通过 `ListenerInfo::context()` 读取每个注册位置自己的扩展值和服务位置。筛选函数在释放内部锁后运行，不扩充已捕获列表；once 在实际开始调用时消费。快照捕获之后的撤销不跳过已经保留的调用，普通元数据查询本身不取得执行权。

回调收到的 `ListenerContext` 可以分别读取 `caller_context()` 和 `registration_context()`，明确区分本次发送方和监听注册方。保存这些信息不代表仍有回调执行权，也不会恢复已停止插件的依赖绑定和受保护调用权限；目录反射查询另按上文说明。注册元数据使用弱引用，不让运行时因保存自己的 Context 而无法释放。

`scope.on_dispatch::<事件类型, _>(options, check)` 在发送前检查参数。检查可以读取调用方 Context、发送方式和路由，也可以用 `with_args` 替换参数；错误或 panic 会拒绝本次发送。检查函数在释放内部锁后运行，卸载时等待已经开始的检查结束。

正常 `Context` 调用先执行检查，再选择监听，所以检查里新注册的监听可以参加本次发送。`dispatch(routing, args, mode)` 在检查后捕获回调；之后撤销不会跳过已经捕获的项，不重复检查。低级 select/EventDispatch 保留创建时再检查活性的旧规则，只用于明确的原生扩展。

`on_any_dispatch` 可以用一个函数检查所有事件，按明确的 Rust 类型读取和替换参数；参数类型不能改变。`on_any_listen` 统一检查所有普通监听的注册，可以拒绝注册、修改选项或替换类型正确的回调。两者与指定事件的检查一起排序，也遵守一次执行和退出等待。检查不能把上一次保存的请求交给另一次调用，也不能改掉调用者身份。

`emit` 中的异步回调在调用中首次轮询，遇到 Pending 后由框架继续。后台回调有自己的等待记录，不能继续把已经返回的发送方记成“正在等待它”。同步回调仍属于发送方等待的调用链；两种情况分别检查循环等待。

异步事件回调需要及时返回，或等待 ListenerContext 的取消信号后收尾。取消请求会等待已有回调结束，不会安全地强杀任意不返回的 Future。这同样适用于初始化期间启动的私有事件回调。

插件用 `InjectSpec` 声明服务依赖。服务隔离、事件范围和父子插件关系分别设置，不会因父子关系而自动继承服务权限。

`provide_for(value, check)` 可以为每个使用服务的插件分别检查。检查函数收到服务值和该插件启动前的 Context，可以读取插件身份、扩展值及依赖配置。检查在释放框架锁后运行；返回 false 或发生 panic 时，该插件不能获得这项依赖。可选依赖被拒绝时，插件仍可启动，但不会获得服务。

用 `ServicePublication::refresh()` 通知框架重新检查外部条件。检查结果未变时，不会因此重启原有插件；检查期间服务值或通知版本变化时，原检查结果不能用来提交插件启动。检查函数应及时返回。宿主的反射查询不受此条件限制，因此它不能替代 Worker 等安全隔离。

`spawn_task` 创建的任务在开始执行前就登记了清理。受框架管理的任务等待、插件停止等待和服务调用共享循环等待检查。外部锁、任意 Future 和不配合取消的代码仍可能卡住；框架不能安全地强杀进程内 Rust 代码，强制终止需要 Worker 等进程隔离。

## 配置、错误和兼容性

加载计划可以分组：用 `add_group_with(parent, GroupSpec::new())` 设置整组是否禁用、事件作用范围和共享的服务位置。组内各项共享这份位置，子组和单项可以明确覆盖。禁用的组不会调用配置转换函数或插件解析函数。

`GroupSpec::map_config` 按外层到内层的顺序转换每项配置，配置值不必实现 Clone。转换只影响本次执行，原计划保留原值；转换失败会报告出错的组，并继续处理其他项。

`builder.include(parent, other_builder)` 消耗另一份尚未 build 的计划，把完整分组和顺序加入指定位置。返回的 `IncludedPlan` 可以把原来的条目、组编号换成新编号。它组合 Rust 类型化计划；运行中的分组修改使用 `LiveLoader`，配置文件读取和动态模块导入仍需继续补充。

`plan.execute_owned(&scope, resolver)` 把启用项作为本次运行的附属插件加载。即使丢弃返回的控制句柄，父插件结束时也会清理它们。父插件启动失败、加载中取消和子插件启动时停止父插件，都有对应测试；单项解析失败不会撤销其他已交付的子插件。原 `execute(&context, executor, resolver)` 仍创建独立插件，需要调用方明确结束。两种方式都要检查 Mounted 句柄的实际状态，取得句柄不代表一定 Active。

配置先 prepare，再交给运行中的插件。配置输入不必强行满足 Send/Sync；真正跨任务传递的值才需要这些约束。

`sdk::validation::ConfigSchema` 为配置校验提供明确的适配入口。`new(check)` 接收 Rust 校验和转换函数，通常在 `Plugin::prepare` 中调用 `validate(raw)`；外部继续使用 `plugin(plugin, config)` 与 `fiber.update::<P>(config)`。需要审查独立候选的宿主可使用 `schema.prepare`、`schema.prepare_update`，并通过 `update_prepared` 提交。它不包装成另一个插件，也不改变原插件身份。

`ValidationError` 保存有顺序的 `ValidationIssue`；每项有说明文字和由字段、数组下标组成的路径。可用于面板展示多个错误，也可以通过 Error 来源读取。校验失败或 panic 不会进入后续准备；提交前失败的配置更新不改动当前配置。提交后失败或结果未知时，应查询实际配置修订和运行状态再决定后续操作。不同 Rust 校验库可把自己的错误转换到这里，不需要成为核心依赖。

这里通过 Rust 回调校验配置；JSON Schema 等校验库需要接入适配器。固定的 TS 4.0.5 和当前接口均只支持同步校验。字段路径直接用 Rust 类型表示；空路径表示根位置，与 TS 4.0.5 在显式空路径后显示空括号的细节不同。点分隔路径只用于显示，程序查找字段应使用结构化路径。两边已对照检查转换、多个错误、数字下标、中文、重复错误及空错误列表。

启用 `environment` feature 后，可以用 `sdk::environment::Environment::capture()` 读取一次进程环境，再交给 `EnvironmentBuilder` 读取四层环境文件。文件优先级从低到高是 `.env`、`.env.local`、`.env.{mode}`、`.env.{mode}.local`；原进程变量最后优先，包括空字符串。

得到的 `Environment` 是只读服务，可以正常发布、隔离和卸载。变量展开只读取传入的快照，限制输入、输出和工作量，错误信息不打印变量内容。对齐 dotenv 17.4.2 和 dotenv-expand 13 的所列场景；替换值作为字面字符串处理，不复制 JS 字符串替换中的特殊标记。

快照里的变量名按字符串精确匹配，区分大小写，保留输入的拼写，不把 Path 和 PATH 自动合并。它是普通的 Rust 键值快照，不是操作系统环境访问接口的替身。

本框架不提供热插拔期间改写整个进程环境的 `populate`。各插件取得自己的快照，需要启动子进程时用 `Command::envs(environment.iter())` 明确传入。它不会自动清空子进程继承的其他变量，是否使用 `env_clear` 由宿主决定。同步读取环境文件应放在启动阶段或 `spawn_blocking` 中；文件变化后显式重建并更新服务。

选择这种实现，是因为常见的 dotenvy 0.15 解析器会在展开时读取进程全局环境，无法保证只使用调用方的快照；其他纯解析库也有空值、换行等差异。这里将上游解析和展开规则改写成明确输入的 Rust SDK，并用两边实际输出检查。全局环境修改还存在跨平台并发限制，见 [Rust 标准库说明](https://doc.rust-lang.org/std/env/fn.set_var.html)。

更新结果明确区分 `Committed` 和 `Vetoed`。错误也区分发生在提交前、提交后，还是结果未知。收到结果未知时先查询实际修订，再决定是否重试，不能当作“没有改动”。

TS 的语法机制不原样复制到 Rust：用明确的类型、参数和组合实现同样的功能。每一项都要说明替代写法，并用场景测试检查结果。需要跟随上游时，先固定源码版本、写出新旧行为，再决定改核心、SDK 还是适配模块。

固定 TS 4.0.5 的规则由统一的 on/emit/serial/bail 等原语直接提供；旧 compat::v4 包装层已删除。Rust 不执行 TS 插件，也不能称为完整 TS 兼容。双端测试覆盖明确列出的核心场景，以及环境解析展开、配置转换和错误显示，不能据此声称整个扩展或第三方 Schema 库都已兼容。实际数量和通过情况见验证记录。Rust 测试、双端行为测试、并发模型测试和性能测试分别报告，不能用 API 行数代替功能通过率。

## 可以运行的热插拔示例

```powershell
. ./scripts/enter-dev-env.ps1
cargo run --locked -p cordis-hotplug -- 18888
```

打开 `http://127.0.0.1:18888`，依次启用 v1、开始慢调用、切换 v2、发起新调用、尝试失败升级、禁用。页面显示同一进程中的新旧调用和资源数量。这个示例只运行编译进宿主的插件，不上传外部包。详细步骤见 [示例说明](../examples/plugins/cordis-hotplug/README.md)。

普通作者的 setup/cleanup 使用 `ctx.effect(setup)` 或 `ctx.effect_async(setup)`；标签默认 anonymous，具名诊断使用 effect_named/effect_async_named，框架内部选择稳定 Fiber 所有权。固定 TS 只采集返回或产出的 disposer；setup 内其他登记保持独立。迭代/异步流使用 `sdk::Effect::iter/try_iter/stream/try_stream` 接入同一个收集和回滚执行器，具体映射与 workaround 见 [API 行为说明](rust-cordis-api/index.html)。


加载计划在取消交付时按逆序向全部已挂载项发出停止请求，再按逆序等待报告；不承诺各项异步清理串行完成。这样动态持有服务 lease 的消费者也能释放资源，避免提供者等待尚未收到停止通知的消费者。需要跨插件保护外部资源时使用服务 lease，不能靠计划条目的先后顺序代替调用期间保留。
