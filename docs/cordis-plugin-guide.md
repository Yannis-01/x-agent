# 在 Rust Cordis 上写插件

## 同一套插件写法与源码热更新

一方和三方插件都实现 `cordis-rs::Plugin`。插件入口接收 `PluginRunContext`，通过它声明清理、发布服务、监听事件和启动附属插件。HMR 不增加第二个 Plugin trait，也不要求作者调用 Worker 的 `run()`、手写通信协议或改用 JSON 服务调用。

插件可以通过 `FunctionPlugin::new` 或完整 `Plugin` trait 定义，普通挂载统一使用 `context.plugin(plugin, config)`。配置校验由框架调用插件的 `prepare` 完成；需要单独审查候选的高级宿主才显式使用 `PreparedPlugin::prepare`。需要独立编译和在线换版时，将同一份插件作为普通 Rust library crate，并导出创建插件的函数，例如 `pub fn plugin() -> Greeting`。默认配置由 Serde 转换为插件原有的 `Config`，随后调用原来的 `Plugin::prepare`；高级宿主也可配置一个返回原 `PreparedPlugin<P>` 的工厂，不改变 Plugin 接口。示例在 [cordis-plugin](../examples/plugins/cordis-plugin/src/plugin.rs)，服务和事件类型在独立的 [contracts crate](../examples/plugins/cordis-plugin/contracts/src/lib.rs)。

`crates/cordis/cordis-loader` 提供 `LoaderPlugin` 和 `PluginLoader`。它生成内部模块入口、编译普通插件、复用宿主的 Core 和共享类型，再交给内核 `LiveLoader` 管理。作者不编写动态库入口。HMR 监听源文件和清单，调用这个 Loader。现有应用中的工具/模型 Worker 仍是应用内部的运行方式，不是另一套 Cordis 插件作者接口。原 `cordis-worker-sdk` 已撤除。

### 开发目录

先创建受信任的本机目录，在其中放置普通插件 crate，并写 `cordis-plugins.json`：

```json
[
  {
    "id": "greeting",
    "manifest": "./greeting/Cargo.toml",
    "factory": "plugin",
    "config": { "prefix": "hello" }
  }
]
```

宿主需要使用开发启动命令，不能将任意已发布的静态链接程序当成原生动态宿主。在仓库根目录运行：

```powershell
. ./scripts/enter-dev-env.ps1
python -B scripts/run_cordis_dev.py --package cordis-loader --example tutorial_host -- D:/trusted-plugins
```

此命令启动独立教程宿主，选择实际动态 Core 并设置所需库目录。宿主监听 `cordis-plugins.json`，通过 Loader 加载、更新和卸载普通插件；按 Enter 结束。Core 产品进程中的自动加载、在线安装和管理界面不在本 MR 中接入。

### 替换顺序与限制

编译和 `prepare` 失败时保留旧实例。准备成功后，Loader 停止旧实例并清理资源，再启动新版；新版 apply 失败会尝试重新启动旧代码和旧配置，并明确返回恢复结果。这个顺序可能短暂没有服务，不是无缝切换，也不保证任意副作用能回滚。服务租约和插件声明的资源清理仍由内核负责。插件自己保留的原始 Arc、全局状态和未登记任务不能假定会自动失效。

原生 Rust 没有通用稳定 ABI。本轮只支持同一 Rust 工具链和宿主构建产物：Loader 复用实际 Core 和共享依赖文件，在调用 Rust 工厂前检查构建标识、类型标识和运行时。开发宿主的 Cargo 构建目录需要保留；独立发布包的构建产物清单还未完成。公共 Service/Event 应放在独立、无业务状态的 contracts crate；新插件之间可共享标记为 `[package.metadata.cordis] contract = true` 的契约。运行中修改已经使用的契约需要单独的版本和迁移设计，不能仅重编译一个使用方。

旧插件退出后资源会清理，但模块机器码保留到宿主退出，防止旧 Arc 或错误对象的析构函数指向已卸载的代码。当前每进程最多保留 64 个原生模块，达到限制后拒绝新加载并保留运行中实例；长时间开发需要重启宿主。它不是无限次、可回收机器码的生产 HMR。

当前只监听插件自身目录的 Rust/TOML/lock 文件，外部 path 依赖变化的传递监听、发布包、权限、状态迁移和任意 Agent 工具发现仍需补齐。此入口运行受信任原生代码，不能代替沙箱。WASI 暂缓。剩余边界见 [FU-004/FU-006](cordis-followups.md)；Core 应用接入另行交付。

插件写法统一使用上面的 Plugin 接口。编入宿主或由 Loader 独立编译是宿主的部署选择；既有 Worker/WASI 业务包的内部协议不作为另一套插件开发接口。

## 现在能否开始开发插件

可以使用统一 Plugin 接口、类型化 Service/Event、资源所有权和通用 Loader 开发并验证插件。可运行的教程与独立宿主示例随框架交付；Core 的在线安装、首次业务绑定和管理页面另行交付。

公开接口、行为边界和固定版本 TS 对应从 [API 参考与 Tutorial](rust-cordis-api/index.html) 统一阅读；未完成事项见 [工程跟进](cordis-followups.md)。正常回归和明确列出的对照场景不代表任意第三方插件或完整产品接入均已覆盖。

当前版本为 0.2.0。原生模块仍要求可信代码、同一工具链和宿主构建产物；代码保留上限、发布制品与状态迁移边界见 [FU-006](cordis-followups.md#cordis-fu-006-原生热加载的构建兼容与代码保留限制)。

## 从最小插件开始

完整可编译入口见 [hello/main.rs](../examples/plugins/lifecycle/hello/main.rs)，插件工厂见 [hello/plugin.rs](../examples/plugins/lifecycle/hello/plugin.rs)。它使用现有 FunctionPlugin，无需先编写完整 trait 模板。在仓库根目录运行：

```powershell
. ./scripts/enter-dev-env.ps1
cargo run --locked -p codeagent-plugin-tutorial --example hello
```

宿主创建 `Runtime`，通过 `context.plugin(plugin, config)` 启动插件并由框架准备配置。普通作者可用 `FunctionPlugin::new` 编写初始化函数；需要分阶段准备时才实现完整 `Plugin` trait，入口都接收同一 `PluginRunContext`。资源登记都通过这个 scope 完成，结束时显式等待 `fiber.dispose()`。

有两个名字很像，但作用不同：`PluginRunContext` 负责这一次插件运行的资源；`EventScope` 用来选择事件的作用范围。`with_child_event_scope()` 不会自动创建另一份服务，也不会替你建立父子清理关系。

同一种服务需要多份独立实例时，用 `ServiceRealm` 选择位置。例如两个会话都使用相同的数据库服务类型，但各自选择不同位置。调用方和提供方必须选择相同位置才能找到彼此；这些位置是组织服务的方式，不是进程内安全边界。

业务插件放在 `crates/core/plugins/<业务域>/<L2>/` 下时，Cordis 入口统一写在 `src/plugin.rs`，较大的适配拆进 `src/plugin/`。模型、工具和存储的业务代码保留自己的模块，公共类型由 crate 根导出。生命周期测试放在 `tests/plugin.rs`，不要把测试写进 `src/`。

需要一次加载多项插件时，启用 loader，用 `plan.execute_owned(&scope, resolver)` 明确让当前插件负责清理。已有分组、服务位置和配置转换仍然生效。普通 `plan.execute` 创建独立插件，调用方需要保存句柄并明确结束它们。

完整示例见 [typed_loader.rs](../crates/cordis/cordis-rs/examples/typed_loader.rs)。它把两种 JSON 配置分别转换为字符串和整数，再加载两个不同类型的插件。业务方法放在 services.rs，Cordis 适配放在 plugin.rs；父插件退出时会清理两个插件和服务。运行命令：

```powershell
cargo run --locked -p cordis-rs --features loader --example typed_loader
```

这里的 resolver 只选择已经编入宿主的实现，不会从磁盘导入新的 Rust 代码。

## 在运行中管理加载项

`LoadPlan` 用于执行一次装配计划。需要在运行中添加、启停和修改插件时，用 `loader::LiveLoader::owned(&scope)` 创建一个由父插件负责的集合。集合可以同时保存不同 Rust 类型的插件；父插件结束时清理全部已启用项。

每个加载项有自己的 key 和修订号。下面是调用顺序，`MyPlugin` 和配置值替换成自己的类型：

```rust
let live = LiveLoader::owned(&scope)?;
let entry = live.insert("tool", PreparedPlugin::prepare(MyPlugin, config)?, true).await?;
let updated = live.update::<MyPlugin>("tool", entry.revision, next_config).await?;
let stopped = live.disable("tool", updated.entry.revision).await?;
let enabled = live.enable("tool", stopped.entry.revision).await?;
```

配置准备仍调用原插件的校验，准备失败和插件拒绝更新都不会覆盖原配置。禁用项也能修改保存的配置，重新启用时使用最后提交的值，并保留同一个插件定义身份。修订号必须取自实际结果；不同加载项共用编号来源，不能假定它每次恰好加一。删除再同名创建后，旧请求也会被拒绝。

`get/entries` 返回当前状态，`enabled` 表示加载项自己的启用设置，`blocked_by_group` 表示祖先分组停用，`parent` 是直接父组的 key。具体是否已启动要看 `fiber.state`。等待依赖或启动失败仍可能保留为一个启用项。`update` 在提交前同步完成配置转换，因此原始配置可以包含 Rc 等不能跨线程传递的值。需要审查候选时使用 `prepare_update` 与 `update_prepared`；候选仍绑定准备时的修订。

修改按接收顺序执行。取消调用者的等待不会撤销已接收的操作，之后应重新读取状态。`RequestRejected` 表示递归等待在请求入队前已被拒绝；`OutcomeUnknown` 表示请求已经接收，但等待被中断或回复丢失，不能认为操作没有执行。原生配置更新还有 `UpdateError::NotCommitted/AfterCommit/OutcomeUnknown`，分别说明未提交、已提交后失败、结果未知。

结果未知时，先 `refresh` 等待并确认，再准备新的更新。重启或停用过程中等待中断，会推进加载项修订并设置 `needs_refresh`，防止旧候选继续修改。`refresh` 仍然报错时，不要直接重试可能有副作用的操作；先检查插件状态和错误原因。插件回调中递归等待同一个加载器会返回错误。`disable/remove/close` 请求立即停止；需要先准备新版、切换新调用并等待旧调用结束时，使用后文的 `ServiceSlot`。

实际调用和失败处理见 [运行中加载测试](../crates/cordis/cordis-rs/tests/loader_live.rs)。配置文件热更新和持久化仍需补齐。TS 加载器还能在服务变化后重新判断是否启用并计算配置；Rust 分组转换目前只在装配时执行，这部分仍记在 CK14。

## 在运行中管理分组

用 `insert_group` 创建分组，`insert_at` 把插件放进指定组。分组和加载项在同一加载器中共用 key，不能重名。`LiveLocation::root()` 指向根位置，`in_group(key)` 指向某个组；`.at(位置)` 指定兄弟中的顺序，超出长度时放在末尾。

```rust
live.insert_group(
    LiveLocation::root(), "tools", LiveGroupSpec::new().scoped(),
).await?;
live.insert_at(
    LiveLocation::in_group("tools"), "tool",
    PreparedPlugin::prepare(MyPlugin, config)?, true,
).await?;
let current = live.get_group("tools").unwrap();
let result = live.set_group_enabled("tools", current.revision, false).await?;
```

增删或移动子项也会改变父组的修订号，因此操作前重新读取当前修订。停用父组会停止其后代插件，保留每项自己的启用设置和已准备配置；重新启用父组时，原来单独禁用的项继续保持禁用。分组是配置节点，由创建加载器的 `PluginRunContext` 最终负责全部清理，不为每个组额外创建一个运行实例。

`move_entry` 和 `move_group` 在同一加载器内调整父组与顺序，拒绝移入自身或后代。同一父组内重排不重启插件。跨组移动或 `configure_group` 会重新计算继承的事件范围和服务位置，停止受影响实例，再按新位置启动；定义身份和配置保留，实例编号会改变。普通启停不重新创建服务位置。

批量操作先通知全部受影响成员停止，再逐项等待，避免提供服务的一项等待使用方，而使用方尚未收到停止通知。返回的 `LiveGroupOutcome.entries` 保留每项的实际状态、`error` 和 `cleanup`；三者都要检查，外层返回成功不代表每项已经正常启动。配置修改会先提交，再处理各项，整个批次不是一笔全部成功或全部撤销的事务。结果未知时保留状态，确认后继续；未确认停止时，删除操作保留分组，`removed` 为 false。清理已经结束但报告失败时，可以删除配置，失败仍保存在结果中。

`group_context(key)` 返回该组已发布的 Context，可读取组内服务和选择事件范围。`.scoped()` 为组创建共同的父级事件范围；向整个组及其后代发送事件时使用 `EventRouting::Subtree(group.scope().clone())`，全局监听仍会收到。`EventRouting::Scoped` 则向目标及父级查找监听，方向不同。保存的旧 Context 是旧视图，移动或重新配置后应重新取得；它不能恢复资源登记权。

完整用法见[运行中分组测试](../crates/cordis/cordis-rs/tests/loader_live_tree.rs)。跨加载器、跨配置文件树的移动、动态条件和文件保存仍需补齐。

## 声明依赖，再发布和调用服务

插件用 `InjectSpec` 声明必需或可选服务。附属插件不会因为有父插件，就自动获得父插件声明过的服务。服务位置、事件范围和清理责任也分别设置。

服务实现 `Service`，通过 `scope.provide(Arc<S>)` 发布。返回的 `ServicePublication<S>` 是修改这次发布的凭据：保存它，才能更新、通知变化或移除服务。句柄不能 Clone；旧句柄不能修改另一次发布。

只需要发布、不再修改时，可以丢弃返回的修改句柄。服务会继续运行，随本次插件运行结束而清理。

需要在线换版的多个实现应使用同一个服务类型 S。可以在 S 内用枚举、配置或业务 trait 对象选择实现；不能用两个不同的 Rust 结构体，只给它们相同的服务名称。已经提交过的名称在当前 Runtime 中保留类型约束，移除服务也不会清除这项约束。

普通 `Arc<S>` 只保留值的内存。如果服务背后有连接或子进程，而调用可能跨越插件换版，应使用 `ServiceRef::call/call_async` 或 `ServiceLease`。前者每次调用时保留旧服务，后者由调用者明确释放。长时间闲置的 ServiceLease 会延后退出，应在不再需要时释放。

插件业务代码从 `PluginRunContext` 读取声明的依赖。`Context::lookup_service/peek_service` 是目录反射查询，不检查依赖声明；即使保留了旧 Context，也不能把它当作权限隔离。需要隔离不受信代码时，应使用应用的 Worker 或 WASI 机制。

可运行的场景见 [服务调用测试](../crates/cordis/cordis-rs/tests/service_calls.rs)和 [服务保留测试](../crates/cordis/cordis-rs/tests/service_lifetimes.rs)。业务适配的例子见 [模型插件](../crates/core/plugins/model-management/model-providers/src/plugin.rs)。

## 检查配置并告诉用户哪里有错

插件在 `prepare` 中校验原始配置，也可调用 `sdk::validation::ConfigSchema::validate` 复用结构化校验。调用方统一使用 `ctx.plugin(plugin, config)` 和 `fiber.update::<P>(config)`。宿主需要独立审查候选时再使用 schema 的准备方法；准备失败不改变原运行配置。

多个错误放进 ValidationError，每项 ValidationIssue 保存说明和字段/数组下标路径。面板可以逐项标出错误位置；不要再解析错误显示文本来寻找字段。不同校验库可以转换自己的错误后接入，不必改核心或增加统一的 Schema 依赖。示例和失败更新检查见 [配置测试](../crates/cordis/cordis-rs/tests/config_validation.rs)。

`ConfigRef::snapshot()` 读取已提交的配置和修订号。以后更新不会替换已经取得的 Arc，但 Arc 不保证里面的内容不可变；Mutex、Atomic 等仍可修改内容。配置宜使用不可变的值，运行状态放进服务。旧配置引用也不会自动变成新配置。

## 创建资源时就登记清理

| 创建的东西 | 使用方式 | 结束时由谁处理 |
|---|---|---|
| 服务 | `publish` | 本次插件运行撤销发布，并等待受保护的调用结束 |
| 事件监听 | `on/once` 及返回的 EffectHandle | 本次运行注销监听，处理已进入的回调 |
| 后台任务 | `spawn_task` | 本次运行取消并等待任务结束 |
| 自定义连接或句柄 | `effect/effect_async`，或只登记清理的 `defer` | 本次运行执行登记的清理 |
| 附属插件 | `mount` | 父插件等待子插件退出 |
| 独立插件 | `Context::spawn` | 持有控制句柄的宿主显式结束它 |

`defer` 只登记结束时执行的动作。需要现在初始化资源、成功后自动登记清理时，使用 `effect/effect_async`。SDK 的 acquire 系列保留为高级资源组组合工具。不要把后台任务、子进程或连接藏在没有清理责任的全局变量中。

如果一整组服务、监听和任务要交给另一个插件清理，应从 `mount_transferable` 创建附属插件，再通过 `detach` 和 `adopt_plugin` 移交。移交不重启插件，也不改变它的配置、定义位置或服务权限。只转交自定义清理时，用 `owned_cleanup`。详细失败处理见 [设计和用法](https://atomgit.com/rit-cac/CodeAgentDesign/blob/main/function_spec/%E5%86%85%E6%A0%B8/Core-Infra/%E8%AF%A6%E7%BB%86%E8%AE%BE%E8%AE%A1-%E5%86%85%E6%A0%B8-Cordis-RS%E5%8E%9F%E7%94%9F%E5%A5%91%E7%BA%A6.md#自定义资源可以换一个插件负责清理)。

## 区分发送方、注册方和清理所有者

这些身份可能不同，不能只用一个“父 Context”来理解。

| 需要知道什么 | 从哪里取得 | 用来做什么 |
|---|---|---|
| 本次事件是谁发送的 | `ListenerContext::caller_context()` | 读取调用方身份和明确传入的上下文 |
| 监听在哪里注册的 | `registration_context()`，或 `ListenerInfo::context()` | 按注册位置的扩展信息筛选监听 |
| 插件在哪个位置定义 | 插件创建时的 Context | 决定服务位置、事件范围等设置 |
| 谁负责结束附属插件 | 创建时的父 scope，或移交后的接收 scope | 决定清理顺序；移交不会改写服务依赖 |

保存旧 Context 不会恢复已结束插件的依赖绑定和受保护调用权限；目录反射查询仍是独立入口。保存事件快照也不会重新启用已经注销的监听。事件 API 的分工、TS 查询规则和全局检查见 [原生契约](https://atomgit.com/rit-cac/CodeAgentDesign/blob/main/function_spec/%E5%86%85%E6%A0%B8/Core-Infra/%E8%AF%A6%E7%BB%86%E8%AE%BE%E8%AE%A1-%E5%86%85%E6%A0%B8-Cordis-RS%E5%8E%9F%E7%94%9F%E5%A5%91%E7%BA%A6.md#事件依赖和后台任务)。

## 让用户体验到在线换版

管理界面列出插件时，用 `context.registry().plugin_groups()` 取得定义及各自实例。`registry.len()` 是实例数，分组数量才是定义数。结果的成员列表是快照，句柄状态仍会变化；按 `PluginIdentity` 处理当前进程里的操作，持久配置继续使用包 ID。批量卸载可用 `delete_plugin(identity)` 或 `remove_plugins::<P>()`。

需要替换一个服务时，先考虑 `sdk::ServiceSlot<S>`。它在独立位置启动候选版本，确认服务可用后再切换。新调用使用新版本，已有调用保留旧版本；候选失败时保留当前版本。调用者需要使用实际修订号，防止两次管理操作互相覆盖。

可运行的 HTTP 示例在 [cordis-hotplug](../examples/plugins/cordis-hotplug/README.md)。它演示慢调用仍在使用旧版本时，新调用已经进入新版本，以及失败升级和禁用后的资源回收。这个示例展示的是已知原生实现的在线替换，不是从磁盘加载任意新 Rust 代码。

通用 Loader 负责装配 Rust 插件。Core 业务包经过签名、清单、兼容性和权限核验，由 Worker 或 WASI 宿主管理。业务能力的启用还需要宿主完成对应的角色绑定。 [动态插件发布](operations-and-delivery.md#动态插件发布) · [在线治理](operations-and-delivery.md#动态插件在线治理)

## 提交前检查什么

至少用公开接口验证启动成功、启动失败后的清理、禁用、换版时的旧调用，以及结束后不再接受新资源。需要取消和并发操作的插件，应验证取消后没有遗留任务，并发升级不会覆盖较新的修订。

运行相关 crate 的测试，再运行 `python -B scripts/check_test_layout.py`。如果修改了 `cordis-rs`，还要重新阅读实现、运行相关核心和双端测试，更新源码检查记录。更新人工维护的行为规则和工程跟进，再运行 API 生成与检查命令；中间 AST、对照结果和运行记录保存在忽略目录或 CI 制品。

## 设计与契约

Fiber 管理插件实例及运行代次。显式准备的候选在 apply 成功后公布暂存入口。退役先撤回入口，再收尾在途调用和代次资源。

[运行时架构](https://atomgit.com/rit-cac/CodeAgentDesign/blob/main/arch_spec/Cordis-RS%E5%8E%9F%E7%94%9F%E6%89%A9%E5%B1%95%E6%A1%86%E6%9E%B6%E6%9E%B6%E6%9E%84%E8%AE%BE%E8%AE%A1%E8%AF%B4%E6%98%8E%E4%B9%A6.md) · [原生契约](https://atomgit.com/rit-cac/CodeAgentDesign/blob/main/function_spec/%E5%86%85%E6%A0%B8/Core-Infra/%E8%AF%A6%E7%BB%86%E8%AE%BE%E8%AE%A1-%E5%86%85%E6%A0%B8-Cordis-RS%E5%8E%9F%E7%94%9F%E5%A5%91%E7%BA%A6.md) · [底座详细设计](https://atomgit.com/rit-cac/CodeAgentDesign/blob/main/function_spec/%E5%86%85%E6%A0%B8/Core-Infra/%E8%AF%A6%E7%BB%86%E8%AE%BE%E8%AE%A1-%E5%86%85%E6%A0%B8-Cordis-RS%E5%BA%95%E5%BA%A7.md) · [接口演进原则](https://atomgit.com/rit-cac/CodeAgentDesign/blob/main/arch_spec/Cordis-RS%E6%8E%A5%E5%8F%A3%E6%BC%94%E8%BF%9B%E5%8E%9F%E5%88%99.md)
