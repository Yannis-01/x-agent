# cordis-rs 运行时设计

公开 API 的统一参考入口是 [Rust Cordis API 文档（HTML）](rust-cordis-api/index.html)。本文侧重运行时结构与设计约束。

本文说明当前 Rust Cordis 怎样管理插件、服务、事件和清理。完整用法见[设计和用法](cordis-native-contract.md)，第一次开发先看[插件入门](cordis-plugin-guide.md)。当前版本是 0.2.0；已知边界和待处理事项见 [工程跟进](cordis-followups.md)，不能从本文推断所有 TS 接口都已完成。

## 1. 文档目标

CodeAgent 采用 Cordis 的主要目的，是在服务持续运行时启停和替换插件。框架必须知道每项资源由谁清理，调用结束前哪些资源必须保留，以及失败或取消后由谁继续收尾。

`crates/cordis/cordis-rs` 是本项目的实现。宿主传入 Tokio 执行器；核心不接管整个应用的停机。Worker、WASI、签名包、存储和网络协议位于应用或业务插件中。

## 2. 系统定位

核心负责插件准备与运行、服务发布与依赖、事件调用、资源登记、更新和清理。SDK 组合这些接口，提供资源初始化和 ServiceSlot 在线换版。固定版本适配模块处理 TS 特有规则。应用负责包安装、权限、业务角色和持久状态。

边界见 [Rust 接口设计](cordis-native-evolution.md)。应用已有某个功能，不表示对应 TS 扩展接口已实现；有同名函数，也不表示行为相同。

## 3. 核心设计原则

Plugin 是可复用的代码定义，Fiber 是一次插件实例，Generation 是该实例某次 apply 创建的资源集合。配置或依赖变化可以让同一个 Fiber 先结束旧运行，再执行新的 apply。

Context 用来读取服务、发送事件及派生配置。PluginRunContext 才有本次运行的资源登记权限。普通 Context 不能恢复成 PluginRunContext，旧 scope 也不能修改下一次运行的资源。

FiberHandle 可以克隆；丢弃它不会停止插件。宿主必须明确结束自己启动的独立插件。附属插件用 mount，由父插件负责结束。

## 4. 总体架构

```mermaid
flowchart TD
    App[宿主] --> Runtime
    Runtime --> Registry[运行中的插件]
    Runtime --> Services[服务目录]
    Runtime --> Events[事件目录]
    Runtime --> Observation[日志和状态观察]
    Runtime --> Context
    Context --> Fiber[插件实例]
    Fiber --> Generation[本次运行的资源]
    Generation --> Published[服务和监听]
    Generation --> Tasks[任务和自定义清理]
    Generation --> Children[附属插件]
```

## 5. Runtime 与 Context

Runtime 保存服务、事件、插件记录及执行器入口。不同 Runtime 的服务位置、事件范围和句柄不能混用。根 Context 是宿主访问入口，不代表一个需要卸载的普通插件。

| Context 的设置 | 负责什么 |
|---|---|
| 当前 Fiber | 说明操作来自哪个插件实例 |
| ServiceRealm | 决定某种服务从哪个位置读取或发布 |
| EventScope | 决定带范围的事件能到达哪些监听 |
| intercept | 保存服务的局部配置，由对应服务解释和合并 |
| extension、base URL | 保存明确附加的类型化数据和来源位置 |

派生 Context 只改变指定设置，不自动增加服务权限或清理责任。服务位置没有“找不到就去父位置”的规则；不同类型的服务分别选择自己的位置。

## 6. Plugin、PreparedPlugin 与 Fiber

PreparedPlugin::prepare 先运行配置准备及依赖声明。这个阶段不启动 Fiber，不发布服务和监听。配置输入可以含有不跨任务的值，准备后的 Input 才需要满足 Send/Sync。

spawn 消耗准备值并创建 Fiber。返回的句柄可以表示 Active、Pending 或 Failed，因此取得句柄后还要检查状态。Failed 不等于没有创建实例，仍需显式结束它。

| 状态 | 含义 |
|---|---|
| Loading | 正在启动本次运行 |
| Active | 启动成功，资源已对外可见 |
| Pending | 缺少必需依赖，等待依赖变化 |
| Unloading | 正在结束旧运行或整个实例 |
| Failed | 本次启动失败，失败运行的资源已清理 |
| Disposed | 实例结束，资源清理和目录移除已完成 |

失败实例不会因为同一条重复通知不断重试。宿主可以显式 restart；实际依赖目标发生变化时，框架也会重新判断。

## 7. 启动与依赖变化

启动先检查准备值、建立实例记录并解析依赖，再运行 apply 或进入 Pending。只有 apply 成功且依赖仍有效，暂存的服务和显式候选资源才提交。普通 plugin 的事件入口在登记时即时公开，可在初始化完成前接收回调。

必需依赖缺失时，插件停止旧运行并进入 Pending。可选依赖变化也会重新判断当前运行。框架按服务的具体位置找到受影响的插件，合并重复通知，并以最新依赖状态决定结果。

同一 Fiber 的更新、重启、依赖变化和停止由一个控制循环串行处理。等待用户代码时不持有内部锁。apply 或清理期间到来的变化会被记录，不能让旧检查结果覆盖新状态。

调用者在操作提交前取消，释放尚未使用的输入。提交后取消等待，框架仍负责完成操作。新 Fiber 如果尚未交付给调用者就失去接收方，框架会负责结束它。

## 8. Service 与依赖

服务实现 Service，用 Rust 类型和名称识别。每个“服务名称 + ServiceRealm”位置只允许一次有效发布。同名不同 Rust 类型会被拒绝；服务和事件分别保存自己的名称记录。

scope.provide 返回不能 Clone 的 ServicePublication。只有该句柄可以修改、通知或撤销这次发布；旧句柄不能操作后来发布的服务。

InjectSpec 声明插件所需服务及局部配置。插件一般只能读取自己发布或已经声明的服务；宿主可读取已发布目录。服务可用性检查可以读取使用方 Context，返回 false 或发生 panic 时拒绝对应依赖。检查释放内部锁后执行，提交前再次核对服务版本。

Arc 只保证值的内存还在。ServiceLease 保证对应资源在引用释放前不会清理；ServiceRef 保存调用方，在每次 call/call_async 时取得这项保证，并将服务与调用方 Context 交给回调。空闲 ServiceRef 不会持续阻止退出。

## 9. Event 与 EventScope

事件声明 Args 和 Output 类型，普通监听统一通过 on/once 注册同步、异步或带 next 的回调；内部共享调用核心。serial/bail 直接采用固定 TS 4.0.5 的 false/nullish 继续规则。高级 query 保留第一 Some 即回答的独立规则，不应混作 serial。

初始化期间，本次运行自己的 Context 可以选择自己的候选监听和检查；其他实例只能选择已经公开的记录。提交可能发生在取得私有快照和读取公共目录之间，因此合并后按同一个注册编号去重。once 的消费状态保留，不能在提交后恢复。

| 路由 | 选择哪些监听 |
|---|---|
| Broadcast | 按广播规则选择全部适用监听 |
| GlobalOnly | 只选择标记为全局的监听 |
| TargetAndAncestors(scope) | 目标范围、自身祖先范围和全局监听，不包括兄弟或后代范围 |

监听先按优先级，再按登记顺序排序；同优先级的 prepend 先执行。once 在回调开始前取得唯一执行机会。注销阻止尚未开始的回调，已开始的回调按退出规则结束。

Context 的常规发送先运行检查，再选择监听；显式保存的 EventDispatch 保留原监听和检查快照。保存快照不能重新启用已注销的条目。filter 可读取每次注册自己的 Context，回调可分别读取发送方和注册方。

on_dispatch/on_listen 检查指定事件，on_any_dispatch/on_any_listen 检查所有普通事件或监听。参数替换保持事件类型，回调替换也必须类型正确。请求不能借用另一次调用保存的身份信息。

emit_now 的异步监听先执行到第一次等待，再转入后台。后台继续时使用自己的等待记录；同步监听仍属于发送方等待的调用链。emit_parallel 等待各分支，结果按候选顺序汇总；顺序 query 在明确回答或错误时结束。

## 10. 资源登记与清理

每项资源在创建时登记清理责任。注册与结束并发时，只能是注册成功且有一项清理，或拒绝注册且没有对外发布的资源。

Loading 中的服务先准备，apply 成功后提交。普通 plugin 的监听和检查即时公开；显式 PreparedPlugin + spawn/mount 默认暂存这些入口，成功后与服务一同发布。任一发布冲突使候选整体撤销，不改变已有服务，但已经发生的即时回调副作用无法撤销。Active 中的后续注册同时登记资源和清理，关闭后返回 GenerationClosed。

结束时先撤回入口，再处理正在使用的资源、附属插件和清理动作。清理按登记的相反顺序逐项执行；单项错误或 panic 会记录下来，其他清理继续。显式释放与自动清理竞争同一个执行机会，不会执行两次。调用者取消等待不会停止框架清理。

retire 正常退出，先等待已有服务调用和事件回调，再取消后台任务及清理。dispose 立即取消。正常退出可以升级为立即取消，反向操作不允许。框架不能强杀不配合返回的进程内 Rust 代码，宿主需要进程隔离处理这一类情况。

mount 创建附属插件；spawn 创建独立插件。需要改变清理责任时，用 owned_cleanup 或 mount_transferable 创建可移交的句柄，再 detach/adopt。移交不改写原配置、服务位置和依赖，拒绝不同 Runtime、已关闭接收方及父子环。独立 Detached 句柄丢弃会请求清理；确认结束仍需显式等待。

## 11. 更新与替换

| 操作 | 保留什么 | 失败时怎样处理 |
|---|---|---|
| update | 保留 FiberId；Keep 原地提交，Restart 清理旧代次后重新 apply | 提交前拒绝保留旧配置；提交后 apply 失败保留新配置和 Failed 状态 |
| restart | 保留 FiberId 和已提交输入 | 旧运行先清理，再尝试新运行 |
| replace_instance | 结束旧实例后创建新 FiberId | 旧实例已经结束，候选失败不会自动恢复旧实例 |
| ServiceSlot 换版 | 新旧实例并存，切换一项服务路由 | 候选检查失败保留当前服务；旧调用继续使用旧版本 |

update 控制由框架调用，不是普通事件。Keep 不重新执行 apply，也不自动重建已经捕获旧输入的资源；配置引用读取新提交值。Restart 才重建代次资源。依赖绑定实际变化时仍由生命周期驱动重应用。PreparedChange 绑定具体 Fiber 和配置修订，只能提交一次。UpdateOutcome 区分 Committed 和 Vetoed，UpdateError 区分提交前、提交后及结果未知。结果未知时应先查询实际状态。

只有 ServiceSlot 等明确提供候选并存的流程，才能给用户持续服务的换版体验；restart 或 replace_instance 不能直接替代它。应用 Worker/WASI 另有签名、健康检查和持久版本选择流程。

## 12. Registry 保存什么

Registry 保存运行实例和可查询的状态。实例结束前，即使所有普通 FiberHandle 都被丢弃，也仍然存在。移除记录时核对具体实例，不能误删同名的新实例。用户对象的析构发生在释放目录锁之后。

Registry 支持按实例、插件类型等明确条件查询和批量停止。插件名称可以相同，不能用名称假设实例唯一。产品级 ID 的重复限制由应用负责。

## 13. Loader Plan

启用 loader 后，可以用 LoadPlanBuilder 组合条目和分组。分组控制禁用、事件范围、服务位置及从外到内的配置转换。include 消耗另一份 builder，返回新旧条目和组编号的对应关系。

宿主的 resolver 把插件 key 和配置转换成准备值。禁用的组不会调用转换或 resolver。每项都有自己的加载结果，一项失败不会自动撤销其他已交付条目；加载流程取消时，框架清理已经创建但尚未交付的实例。

计划内的分组不自动表示插件父子清理关系。execute 创建独立插件；execute_owned 明确接收父 PluginRunContext，把全部启用项交给该父插件的本次运行负责。丢弃结果不会改变清理责任，父插件启动失败也会回收这些子插件。配置树、模块解析和源码监听由通用 Loader 装配，当前边界见 [Loader README](../crates/cordis/cordis-loader/README.md)。

## 14. Logger 与状态观察

LoggerService 是每个 Runtime 内建的服务。插件可从 Context 取得带插件名称的 logger；日志支持缓冲、过滤、格式化和导出。导出失败或递归写日志不会改变插件运行结果。

ObservationHub 异步报告实例状态、服务可见性、监听登记、事件完成和日志。每个观察函数独立调度；慢观察、错误或没有可用执行器，都不改变原操作结果。它不提供持久重放、可靠顺序或否决操作。

PluginRunContext::observe 的订阅随本次运行清理；候选期和取消后的新调用可以跳过。已开始的观察回调没有统一的退出等待，也没有队列上限。这是尽力报告通道，不应承担必须完成的业务；需要可等待资源的业务用普通事件、服务或受管理任务。

## 15. 失败、取消与并发

错误保留发生阶段及原始原因。依赖 Pending 是稳定状态；prepare、apply、更新拒绝和清理失败需要分别处理。DisposeReport 汇总单项清理失败，进入 Disposed 不表示所有用户清理都成功。

同一执行链不能等待自己的 ready、restart、update 或 dispose。框架记录 Fiber、事件回调、服务保留、任务及清理之间可观察的等待；形成环时拒绝或中断可中断的等待。已经提交的生命周期和清理仍继续执行。

外部锁和任意 Future 的全部关系无法自动推断。程序仍要遵守及时返回、配合取消和避免长期持有无关服务保留引用的要求。

## 16. 必须始终成立的规则

1. Context 派生只改变明确指定的设置，不隐式增加权限。
2. 服务读取只访问指定位置，服务位置与事件范围分别设置。
3. prepare 不创建运行资源；服务和显式候选事件入口在 apply 成功后提交，普通 plugin 的事件入口登记时即公开。
4. 已登记资源始终有明确清理责任，结束后不能登记新资源。
5. 同一清理只执行一次，移交不制造第二个所有者。
6. update 保留实例编号，replace_instance 创建新实例编号。
7. 操作提交后，取消等待不能取消框架负责的收尾。
8. 用户回调、Future 轮询、错误格式化及析构不在内部锁中运行。
9. 日志与观察结果不能改变已经提交的业务结果。

## 17. 可选扩展

timer、loader 和 environment 是可选功能。environment 使用只读快照和纯输入展开，不在热插拔期间修改进程全局环境。业务存储、协议和进程管理继续放在核心之外。

JS Proxy、prototype、this 和 Symbol 的用途需逐项说明 Rust 写法；语法本身不复制。已有 Rust 组合无法完成实际用途时，仍记录为缺口。

## 18. 典型操作顺序

启动：准备配置 → 创建实例 → 检查依赖 → 执行 apply → 发布资源 → 交付状态。

依赖消失：撤回旧入口 → 结束旧运行 → 进入 Pending。依赖恢复后重新检查并启动。

正常停机：宿主停止接收业务 → 等待已有业务 → 按依赖顺序结束持有的插件 → 等待清理 → 最后停止执行器。Runtime 没有代替应用完成全部停机的全局 shutdown。

## 19. Rust 公共接口

准确签名和逐项限制见 [统一 API 文档](rust-cordis-api/index.html)。这里列常用入口，避免维护第二份会过时的完整签名表。

| 需要做什么 | 接口 |
|---|---|
| 创建宿主运行时 | Runtime::new、context、snapshot、observations |
| 准备并启动独立插件 | PreparedPlugin::prepare、Context::spawn |
| 创建附属插件 | PluginRunContext::mount、mount_transferable |
| 等待和管理实例 | FiberHandle::ready、wait_state、restart、prepare_update、update、retire、dispose |
| 发布并修改服务 | PluginRunContext::publish、publish_for；ServicePublication::set、refresh、remove |
| 调用期间保留资源 | Context::lease、service_ref；ServiceRef::call、call_async |
| 登记监听和检查 | PluginRunContext::listen、on_listen、on_dispatch、on_any_listen、on_any_dispatch |
| 发送、查询和转换 | Context::emit_now、emit、emit_parallel、query、waterfall |
| 清理与后台工作 | PluginRunContext::defer、spawn_task；SDK acquire/acquire_async |
| 用户层面的换版 | sdk::ServiceSlot 与通用 Loader；Core 产品包安装和管理增量另行交付 |

## 20. 内部模块与并发约束

| 模块 | 负责什么 |
|---|---|
| runtime、context | 运行目录、上下文设置和句柄来源检查 |
| plugin、lifecycle | 配置准备、实例控制、状态及串行运行流程 |
| registry | 保存运行实例，精确移除结束记录 |
| service | 发布、服务位置、依赖索引和调用期间保留 |
| event | 事件类型、路由、检查和每次回调的执行记录 |
| resources、effect | 资源登记、唯一清理执行、附属插件和移交 |
| execution、wait_graph | 真实执行链及框架可观察的循环等待 |
| logger、observation | 日志、过滤和异步状态报告 |
| loader、timer、sdk | 可选功能和核心接口的组合 |

内部锁只保护短时间的状态修改。检查用户代码前释放锁，回来后重新核对当前运行、服务或配置修订。资源撤回与清理登记需要在同一个受保护的提交步骤完成，避免资源已公开却无人清理。

执行记录使用共享的实际等待链，嵌套调用不反复复制全部历史。后台事件从第一次轮询起与原发送方分开记录，避免已经返回的调用仍被当作等待者。

## 21. 如何验证

核心集成测试通过公开 API 检查资源、依赖、事件、取消和换版；编译测试检查不能复制的修改句柄及权限边界。局部 loom 模型检查并发交错，不能证明整个运行时无并发问题。固定版本 TS/Rust 双端测试检查明确列出的行为，不等于所有接口已经兼容。

真实 Worker 和 WASI 另跑应用测试，不能用核心测试代替。性能同时记录完成条件、调用用时、CPU 和内存，不能把提交后台工作与等待工作完成混算。验证和性能结果保存在本次运行的日志或 CI 制品中，仓库不提交历史运行报表。
