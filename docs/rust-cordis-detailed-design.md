# 3.1.6 cordis-rs 底座详细设计

设计对象：`cordis-rs 0.2.0`。文档版本：v1.1，待评审。日期：2026-11-30。

本文按照CodeAgent 详细设计模板组织，描述当前工作区源码的实现。关键实现逻辑按 **Plugin、Context、Service、Event、Effect** 五个原语依次展开，读者可以据此理解调用如何执行、状态如何提交，以及插件退出时资源如何回收。

实现基线为本仓库的 `cordis-rs 0.2.0`；源码与验证入口见附录。公开 API 的完整签名继续由[统一 API 文档](rust-cordis-api/index.html)维护。

## 3.1.6.1 方案概述（必选）

### 3.1.6.1.1 设计目标与范围

cordis-rs 将同一进程中的业务模块接入统一运行时。插件作者声明配置、依赖和启动逻辑，在启动过程中发布服务、登记事件处理函数和清理动作；框架据此协调插件启动、配置更新、依赖变化、调用保护和退出。

底座包含五个相互配合的原语。Plugin 定义模块如何启动；Context 携带本次访问与登记所用的环境；Service 提供明确的跨模块调用；Event 组织多个处理者参与一次交互；Effect 保存资源的结束方式。框架通过实例、运行代次和资源所有权把五者连接起来。

本文覆盖这些原语的内部数据结构、关键算法、组件接口、并发控制和异常处理，并说明支撑它们的配置、日志、调度和等待检查。模型、工具、Session 业务契约、存储后端、HTTP 接入、插件包分发和操作系统隔离由对应模块设计；底座向这些模块提供生命周期与协作机制。

### 3.1.6.1.2 总体实现结构

```mermaid
flowchart TB
    Host["宿主：Tokio 执行器与装配入口"] --> Runtime["Runtime / RuntimeInner"]
    Runtime --> Context["Context：服务视图、事件范围、访问上下文"]
    Context --> Plugin["PluginPayload → Fiber → 生命周期 Driver"]
    Plugin --> Generation["Generation / PluginRunContext：本轮资源"]
    Runtime --> Catalog["Catalog：同一目录提交边界"]
    Catalog --> Services["ServiceStore：服务位置、发布与依赖索引"]
    Catalog --> Events["EventStore：类型、监听与检查索引"]
    Generation --> Services
    Generation --> Events
    Generation --> Effects["Effect / ResourceGroup：清理与受管任务"]
    Runtime --> Queue["Microtasks / Execution：后续执行与调用归属"]
    Runtime --> Diagnostics["Registry / Logger / ObservationHub"]
```

Runtime 持有共享状态，克隆运行时或 Context 后仍访问同一份目录。每个 Fiber 保存一个插件实例；每次执行 apply 时创建新的 Generation，并通过 PluginRunContext 收集本轮服务、监听、子插件、任务和清理。

ServiceStore 和 EventStore 放在同一个 Catalog 中，使用同一互斥锁完成公开提交。默认情况下，apply 中的资源先成为候选，初始化成功且依赖复核通过后，再共同公开服务、监听及 Active 状态。用户回调、用户 Future 的 poll 和可能触发用户析构的操作尽量移到内部锁之外。

Microtasks 负责一个 Runtime 内相关后续执行的 FIFO 调度，Execution 记录当前调用者、提供方和等待节点。Registry 提供实例驻留与快照；Logger 和 ObservationHub 提供运行事实的输出入口。

### 3.1.6.1.3 实现必须保持的约束

1. 服务名称和 Rust 类型在同一 Runtime 中保持一致；同一准确服务位置只有一个有效提供方。
2. 依赖解析使用已声明的类型和位置；本次 apply 提交前复核实际绑定的提供方。
3. 所有新资源登记先通过所属代次的开放检查，关闭后拒绝新增资源。
4. 退出先撤回新准入，再处理已经进入的工作及资源清理；完成以最终报告确认。
5. 读取元数据、类型化调用和取得资源租约各有边界，普通 Arc 快照不承担资源保留承诺。

## 3.1.6.2 关键技术选型（必选）

### 3.1.6.2.1 组件与依赖

下表版本来自当前 [Cargo.lock](../Cargo.lock)，功能开关和用途由 [cordis-rs 清单](../crates/cordis/cordis-rs/Cargo.toml)及[官方 Loader 清单](../crates/cordis/cordis-loader/Cargo.toml)确认。许可证取自当前下载包的 Cargo 元数据，尚未替代正式开源合规或漏洞扫描结论。

| 技术或组件 | 版本 | 用途与相关能力 | 许可证 |
|---|---|---|---|
| Rust | edition 2024；声明最低版本 1.100 | 类型约束与显式类型擦除；Arc/Weak 和所有权管理插件及资源寿命 | 项目 crate 为 MIT |
| Tokio | 1.54.1 | 宿主提供共享执行器；执行 Future，提供 watch、oneshot、Notify 和任务取消 | MIT |
| futures-util | 0.3.34 | BoxFuture、join_all、Future/Stream 组合及 panic 边界 | MIT OR Apache-2.0 |
| thiserror | 2.0.21 | 定义可分类、保留错误来源的公开错误类型 | MIT OR Apache-2.0 |
| serde / serde_json | 1.0.229 / 1.0.154 | 可选 Loader 的配置结构、序列化与配置文档读写 | MIT OR Apache-2.0 |
| regex | 1.12.3 | 可选 environment 功能的变量展开等文本处理 | MIT OR Apache-2.0 |
| sha2 | 0.10.9 | 构建兼容信息与官方 Loader 产物摘要，识别构建和产物的一致性 | MIT OR Apache-2.0 |
| libloading | 0.9.1 | 官方 cordis-loader 加载与宿主兼容的原生代码映像 | ISC |
| toml | 0.9.12+spec-1.1.0 | 官方 Loader 解析 Rust 构建相关清单 | MIT OR Apache-2.0 |

loom 0.7.3、trybuild 1.0.125 和 criterion 0.8.2 分别承担并发模型、编译契约和性能验证。它们属于开发依赖，不进入默认运行时依赖集合。

### 3.1.6.2.2 核心运行机制

类型化 Service/Event 保留编译期参数和返回值检查，目录内部通过 Any、TypeId 和受控 downcast 保存异构对象。发布信息将类型与名称一起保留，擦除后的对象只在对应类型已经校验的路径还原。

运行时通过共享目录和实例 Driver 协调插件。目录互斥区负责短提交，实例 Driver 负责异步生命周期协调。用户回调和异步等待在目录锁外执行，返回后重新核对依赖、修订和关闭状态。

资源回收使用显式的 Effect 登记和异步完成结果。Rust Drop 可以触发退出或释放句柄，要求确认关闭完成的调用方使用可等待的清理接口。

## 3.1.6.3 关键实现逻辑（必选）

### 3.1.6.3.1 Plugin：模块接收、加载与生命周期

#### 定义准备与类型擦除

```rust
let greeting = root.plugin(GreetingPlugin, "CodeAgent".to_owned()).await?; // 准备并接收一个插件实例
let state = greeting.ready().await?; // 等待当前启动协调完成，并检查启动失败
assert_eq!(state.state, FiberState::Active); // 本例没有缺失依赖，确认预期状态
```

片段使用[最小插件示例](../crates/cordis/cordis-rs/examples/design_minimal_plugin.rs)中的类型。plugin 方法用于创建插件实例，接收插件定义和配置，完成配置准备与挂载，并返回 FiberHandle。通过根 Context 调用时，实例由宿主管理；通过 PluginRunContext 调用时，实例作为子插件由所属父级运行管理。

Plugin 关联 Config、Input、PrepareError 和 ApplyError。prepare 将外部配置变成 Input，inject 基于 Input 生成 InjectSpec，apply 接收 PluginRunContext 并完成初始化。PreparedPlugin::prepare 在接收实例前读取插件身份、检查名称、执行准备和依赖校验，并将可捕获 panic 转为准备错误。

准备成功后，PluginPayload 保存 `Arc<dyn ErasedPlugin>`、类型擦除的 input/base_input、Input 类型名、依赖、名称、身份及可选配置 codec。ErasedPlugin 将不同插件的 apply 统一为 BoxFuture；实际调用前按原 P::Input 还原输入。准备值与插件类型共同封装，避免在运行过程中任意混用配置类型。

#### 实例接收与句柄交付

Context::spawn 最终进入 wait_for_adoption_with：分配 FiberId，派生实例 Context 和子事件位置，建立 Control、状态修订通知、终止通知和命令通道，将 Fiber 登记到 Runtime Registry，再启动 Driver。初始状态为 Loading，config_revision 和状态 revision 初始均为 1，尚无运行代次。

PendingAdoption 保存尚未交付的实例。等待 spawn 的调用方取消时，这个凭据请求实例终止，Driver 继续收回候选资源；成功交付后，运行时登记表负责维持实例驻留。丢弃普通 FiberHandle 不会自动结束实例。

#### 依赖解析与代次启动

```mermaid
flowchart TD
    P["prepare：配置、名称、inject 校验"] -->|成功| A["接收 Fiber，登记所有权并启动 Driver"]
    P -->|失败| PE["返回准备错误，无新增 Fiber"]
    A --> W["先订阅依赖位置，再解析当前目标"]
    W --> D{"必需依赖满足？"}
    D -->|否| Pending["Pending：保留订阅等待变化"]
    Pending -->|相关服务变化| W
    D -->|是| G["创建 Generation / PluginRunContext"]
    G --> Apply["执行 apply，登记候选资源"]
    Apply --> C{"返回成功且依赖未变？"}
    C -->|成功| Commit["共同公开服务、监听和 Active 状态"]
    C -->|依赖改变| Close["取消旧初始化并清理候选"]
    Close --> W
    C -->|执行或提交失败| Failed["清理候选，记录 Failed"]
```

Driver 将 InjectSpec 绑定为准确的服务位置，并先建立 watch 订阅，再读取 DependencyTarget，覆盖解析与开始等待之间的服务变化。缺少必需服务时发布 Pending，不执行 apply；可选依赖缺失允许开始。

begin_candidate 为本次 apply 分配 GenerationId、Generation 和更新控制器，通过 Context::new_scope 捕获本轮依赖绑定，建立 PluginRunContext。执行 apply 的 Future 同时观察终止和相关服务变化。目标改变时取消旧初始化，等待它停止推进后再关闭候选；未变化的通知不要求重跑业务初始化。

apply 返回成功后，PluginRunContext::commit 在代次登记闸门内取得 Catalog，复核准确依赖目标，校验服务批次和事件批次，公开资源并同步替换 Active 快照。目录锁释放后再通知依赖消费者、状态观察者和监听登记观察者。返回成功前的外部副作用仍由插件登记补偿或恢复操作。

#### 状态机与控制命令

```mermaid
stateDiagram-v2
    [*] --> Loading: 准备成功并接收实例
    Loading --> Pending: 必需依赖缺失
    Pending --> Loading: 依赖满足
    Loading --> Active: 初始化和提交成功
    Loading --> Failed: 配置解析或启动失败
    Failed --> Loading: 重启或相关条件变化
    Active --> Active: Keep 配置提交
    Active --> Unloading: 重启或依赖变化或终止
    Loading --> Unloading: 终止初始化
    Pending --> Unloading: 请求终止
    Failed --> Unloading: 请求终止
    Unloading --> Loading: 创建新运行代次
    Unloading --> Pending: 仍缺必需依赖
    Unloading --> Disposed: 最终清理完成
    Disposed --> [*]
```

同一 Fiber 的命令通道接收 Ready、Restart 和 Update，Driver 将这些命令与依赖变化一起协调。终止通过独立终止标记和通知推进，可以打断尚未完成的初始化或配置审核。状态图展示主要路径，查询快照可能跳过短暂的中间状态。

restart 保留 FiberId，结束旧运行后创建新代次。服务位置的提供方、发布实例或可用性变化也可能触发重新 apply，包括已声明的可选依赖变化。Failed 保留错误；当前没有定时无限重试策略，重试由显式操作或相关目标变化驱动。

配置更新先检查 PreparedChange 的实例和 config_revision，再解析候选配置并执行当前代次登记的更新控制。审核期间依赖改变会重新核对候选。拒绝保留原配置；批准后递增配置修订并提交 payload。Keep 在依赖要求兼容时保留当前代次，ConfigRef 从实例读取最新已提交 Input；依赖要求改变时执行 Restart。新配置提交后启动失败，通过 UpdateError 的 AfterCommit 区分；OutcomeUnknown 要求调用方核对实际修订。

ready 调用 settle 并将已记录的启动失败转成错误；Pending 仍可作为成功结果返回，已结束实例也可返回 Disposed。state 立即采样；wait_state 等更新修订或 Disposed；业务调用方按状态及服务自身就绪条件判断可用性。

#### 终止与完成报告

retire 关闭新的资源登记和调用准入，优先排空已有租约调用及已准入事件工作，再取消后台资源并清理。dispose 立即发出取消信号，随后等待实际资源收尾；已有 retire 可升级为 dispose。二者都不承诺抢占不交还执行权的原生代码。

Driver 完成当前代次及实例级清理后，释放 payload，从 Registry 移除实例，发布 Disposed，再形成 DisposeReport。cleanup_failures 保存逐项关闭错误，其他已登记清理继续执行。Disposed 表示受管关闭流程结束，外部资源关闭失败仍由所属插件处理。

#### 子插件与后继实例的归属

PluginRunContext::mount 使用 spawn_child，并在交付前通过 register_owned_child 把子实例与关闭动作登记到父代次。OwnershipTree 记录清理关系，父级退出时先请求相应子实例 retire/dispose，并等待其退出。转移使用 OwnedPlugin、DetachedPlugin 和显式接管，校验同 Runtime、唯一归属和所有权环。

FiberHandle::replace_instance 先终止旧实例、等待清理及移出登记表，再从保存的 parent Context 接收后继。它创建新的 FiberId，旧父级清理登记不会自动迁移到后继句柄。父级受管装配通过 mount 或其拥有的控制器维持实际归属；单实例 restart 则保留原清理关系。

#### 官方加载器的装配实现

可选 loader 模块用 LoadPlan、配置树和 LiveLoader 组织条目、分组、服务位置、启停和修订控制。计划按树中插入顺序展开，实际启动条件由 Fiber 的依赖机制持续判断。LiveLoader 的工作队列串行协调条目变更，父级拥有其安装的实例。

cordis-loader 负责原生模块构建、代码映像和 HMR。PluginLoader::replace 先构建并准备候选，再停止旧条目并安装候选；失败时尝试用保存的旧映像和配置重新安装。结果可能是 Pending，恢复旧代码也会创建新的运行状态。模块实例的运行与退出由底座生命周期管理，构建兼容校验、信任目录及原生映像存活由 Loader 控制。

实现入口：[plugin.rs](../crates/cordis/cordis-rs/src/plugin.rs)、[handle.rs](../crates/cordis/cordis-rs/src/lifecycle/handle.rs)、[driver.rs](../crates/cordis/cordis-rs/src/lifecycle/driver.rs)、[owned/transfer.rs](../crates/cordis/cordis-rs/src/resources/owned/transfer.rs)、[官方 Loader](../crates/cordis/cordis-loader/src/plugin.rs)。

### 3.1.6.3.2 Context：运行环境、派生视图与访问边界

```rust
let runtime = Runtime::new(tokio::runtime::Handle::current()); // 宿主传入共享异步执行器
let root = runtime.context(); // 取得默认服务位置和事件空间的根入口
let session = root.with_event_namespace(root.new_event_namespace())?; // 派生一个独立事件空间的入口
```

Context 是轻量可克隆的入口结构，保存 Arc<RuntimeInner>、ServiceView、EventScope、Namespace、EventRouting、扩展值、基础 URL、FiberId 及可选 RunAccess。clone 共享底层对象并保留视图身份；派生操作复制选定字段并创建新的 ContextView 身份。

ContextView 记录自身 ID、父视图、owner、基础 URL 和深度，用于追踪派生来源。它只承载元数据，无法单独恢复运行权限。扩展值按 TypeId 放入 Arc<HashMap>，extend 通过 Arc::make_mut 实现写时复制；原视图保留自己的扩展集合。

ServiceView 保存类型声明到 Realm 的映射及拦截配置层。with_realm 校验 Runtime 和服务类型后改变相应服务位置；其他服务位置保持原值。依赖绑定优先采用 InjectSpec 中明确指定的 Realm，否则使用当前视图选定的位置，最终得到 BoundDependency。

EventNamespace 保存 Runtime ID 和空间 ID，选择监听目录的分区；EventScope 使用带父指针的 Arc 节点表达事件位置；EventRouting 决定派发时的选择范围。分配空间或派生 Scope 不会建立新的 Runtime。with_event_scope/with_event_namespace 拒绝外部 Runtime 的标识。

PluginRunContext 是插件某一次运行的上下文，持有 Context、Generation、资源集合、更新控制和依赖绑定。RunAccess 保存弱代次、弱资源集合及已捕获绑定，使服务访问与候选事件的可见性受到本轮运行约束。旧代次关闭后，克隆的旧入口也无法恢复资源登记权限。

目录和监听元数据使用 WeakContext 保存来源，避免 Runtime 通过登记记录长期持有自身。恢复 WeakContext 时，原有 RunAccess 已失效就返回 None，防止过期插件视图被还原成无访问约束的宿主视图。

root() 从同一个 Runtime 重新取得默认根视图，会移除局部覆盖；它的语义与保持派生字段的 clone 不同。Context、Realm 和 Namespace 用于进程内协作及隔离视图，宿主权限和不可信代码隔离另由相应执行环境承担。

实现入口：[context.rs](../crates/cordis/cordis-rs/src/context.rs)、[context/view.rs](../crates/cordis/cordis-rs/src/context/view.rs)、[context/weak.rs](../crates/cordis/cordis-rs/src/context/weak.rs)、[service/view.rs](../crates/cordis/cordis-rs/src/service/view.rs)、[resources.rs](../crates/cordis/cordis-rs/src/resources.rs)。

### 3.1.6.3.3 Service：目录发布、依赖绑定与调用保护

```rust
ctx.provide(Arc::new(NoteStore::default())).map_err(io::Error::other)?; // 提供方登记本轮服务候选
let notes = ctx.get::<NoteStore>()?; // 消费者解析已声明的类型化服务
notes.call(|store, _caller| store.add("review src/main.rs".into()))?; // 调用期间保留提供方资源
```

这几行分别位于提供方和消费者的 apply，完整定义见[常用原语示例](../crates/cordis/cordis-rs/examples/design_plugin_primitives.rs)。Service trait 提供静态 NAME 和目录分类，具体业务方法由 Rust 类型实现。Declaration 保存名称、TypeId、Rust 类型名及 ServiceKind，目录中的值通过 Arc<dyn Any + Send + Sync> 保存。

#### 服务位置、发布批次与就绪

ServiceKey 由名称和 Realm 位置组成。ServiceStore 维护名称声明、公开发布、候选发布、依赖订阅和活跃代次声明。Publication 进一步保存这一次发布的 occurrence、owner、值单元、可用性判断、可用性修订及读者记录，用于区分同位置上的新旧提供方。

provide 先建立候选并在锁外执行可用性判断，再在代次开放范围内登记发布与撤回动作。apply 内的候选服务可供本次启动反射读取，其他消费者的 inject 只解析公开服务。批量公开前检查空名称、名称与位置一致性、名称类型冲突、同位置重复及代次依赖环；检查通过后再更新目录。

服务可用性由发布状态、value 和显式检查共同表达。provide_optional 可登记空值，具体 inject 是否满足按检查和解析结果判断。provide_for 支持根据消费者 Context 分别判定；检查在框架锁外运行，检查 panic 使该消费者不满足。状态改变后显式 refresh 重新核对；未改变的解析证据不强制重启消费者。

#### 依赖解析与撤回传播

```mermaid
sequenceDiagram
    participant Provider as 提供方 PluginRunContext
    participant Catalog as ServiceStore / Catalog
    participant Watch as DependencyIndex
    participant Driver as 消费者 Driver
    Provider->>Catalog: 登记候选并完成 apply
    Provider->>Catalog: 复核后公开 Publication
    Catalog-->>Provider: 返回需要通知的准确位置
    Provider->>Watch: 在目录锁外通知变更
    Watch-->>Driver: 唤醒订阅该位置的实例
    Driver->>Catalog: 重新解析并比较目标 occurrence / 可用性
    Driver->>Driver: 启动、保留当前运行或结束旧运行
```

DependencyIndex 以 ServiceKey 保存弱订阅，使用 watch 通知相关实例，避免把无关服务的变化广播为所有插件重启。解析先取得目标快照，再在锁外执行提供方/消费者检查，提交前比较实际 occurrence、修订及判定，防止过时检查结果覆盖新值。

服务公开时还构造运行代次之间的依赖关系，按可达性检查自环和闭环，形成环就返回 DependencyCycle。它包含能映射到提供方的已声明可选依赖，用于防止相互保留资源使退出无法推进。尚未执行 apply、也未出现候选提供项的实例，继续依照必需依赖条件停留 Pending。

#### 服务读取、控制与资源租约

PluginRunContext 的 get 使用本轮已捕获的 ServiceBindings 检查声明和准确位置；宿主入口则按当前目录解析。ServiceRef 保存值、Publication、调用方和提供方，并可关联调用方代次。每次 call/call_async 重新检查访问状态，领取该发布的调用保留，再执行用户方法。

ServiceRef 持有取得引用时的值快照。发布控制替换 ServiceCell 中的值后，新读取可以得到新值；已取得的引用继续持有原 Arc，并按准确 Publication 的调用保护使用。业务对象自身内部状态的修改遵守该对象的并发契约。

ServiceLease 由 Publication 的 LeaseGuard 支撑，绑定一个准确的发布 occurrence。克隆租约继续共享这份资源保留，丢弃最后一个保留时通知退出等待者。Arc 值快照只保证 Rust 对象存活；服务关联的外部资源寿命由实际租约和提供方关闭屏障保证。

```mermaid
sequenceDiagram
    participant Consumer as 消费者
    participant Ref as ServiceRef
    participant Pub as PublicationReaders
    participant Impl as 业务服务
    Consumer->>Ref: call / call_async
    Ref->>Ref: 检查调用方代次
    Ref->>Pub: pin 准确 Publication
    Pub-->>Ref: 租约或关闭错误
    Ref->>Impl: 携带 caller 执行业务方法
    Impl-->>Ref: 结果
    Ref->>Pub: 释放调用保留
    Ref-->>Consumer: 返回结果
```

插件视图的读取经 internal/get，发布值写入经 internal/set，通过普通事件的同步控制链执行；无 RunAccess 的宿主根读取直接解析服务。ServiceRead 封装带生命周期保护的 ServiceRef，控制层 downcast 校验 Rust 类型。链中的参数和 ServiceNext 共享剩余回调，可以保存并在稍后继续；后续操作仍检查原调用方和原发布的有效性，无法恢复已结束的权限。

读写控制可以包装默认操作、替换结果，或在到达终端前拒绝写入。递归保护按 Runtime、服务类型和读写方向识别操作；透明续链保留原 Missing、Undeclared 等错误来源，避免统一包装后失去可处理分类。

服务拦截配置通过 ServiceView 与依赖声明保留有序层，在类型化 Config 上合并；ServiceExtension 包装 InvocableService 的调用并保留基础引用和 caller。Traceable 保存明确的定义来源及调用来源，追踪只对显式接入的对象和路径生效。

#### 服务撤回与实现切换

提供方退出时撤回公开位置并关闭新租约准入，通知相关消费者；已有绑定和调用继续按资源屏障收尾。读者记录区分依赖保留和调用租约，提供方等待消费者清理和租约释放后才能完成退出。

ServiceSlot 用于切换一项服务的实现，通过 Realm 隔离提供方位置，通过 Fiber 管理提供方实例，通过租约保留在途调用的资源。候选在隔离位置启动并提供目标服务，检查通过后更新路由修订；旧租约继续引用旧发布，结束后回收旧提供方。候选失败保持当前路由，多服务与持久数据的共同提交由上层协议定义。

实现入口：[service.rs](../crates/cordis/cordis-rs/src/service.rs)、[store.rs](../crates/cordis/cordis-rs/src/service/store.rs)、[bindings.rs](../crates/cordis/cordis-rs/src/service/bindings.rs)、[call.rs](../crates/cordis/cordis-rs/src/service/call.rs)、[control.rs](../crates/cordis/cordis-rs/src/service/control.rs)、[hot_swap.rs](../crates/cordis/cordis-rs/src/sdk/hot_swap.rs)。

### 3.1.6.3.4 Event：类型化总线、监听准入与派发执行

```rust
ctx.on::<ToolFinished>(Listener::observer_sync(|_, tool| { // 在当前运行登记处理者
    println!("finished: {tool}"); // 接收类型化事件参数
    Ok(())
}))?;
ctx.parallel::<ToolFinished>("write_file".into()).await?; // 等待所选处理者全部完成
```

ToolFinished 的定义和调用位于[常用原语示例](../crates/cordis/cordis-rs/examples/design_plugin_primitives.rs)。Event trait 固定 NAME、Args 和 Output；Args 可克隆并满足 Send/Sync，Output 满足 Send/Sync。监听角色区分同步或异步观察、回答、参数映射及 around 续链，目录通过统一 RawListener 保存类型化回调的擦除表示。

#### 类型登记、索引与候选可见性

EventStore 是每个 Runtime 内的事件总线目录。names 按名称保存 Event 的 TypeId；普通监听和类型化检查按 `(NAME, namespace)` 索引，内部使用有序登记编号保存条目；全事件派发检查和监听登记检查使用单独索引。

名称为空或全空白时拒绝；同一 Runtime 中同名不同 Event 类型冲突，约束跨 Namespace 生效。相同 Event 类型可登记多个监听。名称采用精确字符串比较，当前不统一大小写或分隔符；最后监听撤回后仍保留该 Runtime 的名称类型记录。

on/once 先执行适用的监听登记检查，再在代次开放范围内建立 ListenerOccurrence、清理动作与 EffectHandle。默认 apply 期间保留本地候选，提交时复核批次类型并公开；运行中的后续登记可以立即公开。publish_events 选择后续事件登记立即公开，服务仍按原提交规则处理，失败和取消仍撤回该 owner 的监听。

登记检查可以拒绝、调整选项或替换保持类型的回调；派发检查可以校验和改写保持类型的参数。通用检查保留自己的内部角色，不占用用户事件的名称记录。检查和回调在框架锁外执行，并在重新取得登记或调用资格时检查有效性与递归。

#### Namespace、Scope 与监听排序

Namespace 首先选择一份事件空间，Scope 再决定其中的父子位置。Scope 节点保留父指针和 Runtime 来源，位置比较使用节点身份。Subtree 通过检查目标是否包含监听位置选择后代；TargetAndAncestors 通过相反方向的包含关系选择祖先。

| 路由 | 监听选择集合 |
|---|---|
| Broadcast | 当前 Namespace 的全部可用监听，包含各 Scope |
| GlobalOnly | 当前 Namespace 中显式 global 登记的监听 |
| Subtree(target) | target、后代位置及当前 Namespace 的 global 监听 |
| TargetAndAncestors(target) | target、祖先位置及当前 Namespace 的 global 监听 |

选取结果先按优先级从高到低排序；同优先级的 prepend 项排在普通项之前，多个 prepend 按后登记优先，普通项按先登记优先。祖先关系本身不额外规定执行顺序。读取 event_listeners 只返回已公开元数据，不领取 once 或执行回调。

```rust
let session = root.with_event_namespace(root.new_event_namespace())?; // 一个会话使用独立事件空间
session.emit::<ToolFinished>("read_file".into())?; // 普通派发留在该会话空间
let branch = root.with_child_event_scope(); // 在共享空间创建局部事件位置
let down = root.with_event_routing(EventRouting::Subtree(branch.event_scope().clone())); // 选择该位置及后代
down.parallel::<ToolFinished>("read_file".into()).await?; // 同空间 global 监听也可参与
```

会话写法和树路由分别由[单会话示例](../crates/cordis/cordis-rs/examples/design_session_events.rs)及[事件路由示例](../crates/cordis/cordis-rs/examples/design_event_routing.rs)验证。Scope 和资源所有权独立维护，派生位置不能代替子插件清理登记。

#### 派发检查、快照和 once 领取

```mermaid
flowchart LR
    Request["类型、参数、路由和模式"] --> Checks["派发检查与参数校验"]
    Checks --> Select["从 EventStore 选取并排序"]
    Select --> Bind["Dispatch 绑定参数及回调保留"]
    Bind --> Claim["按准入规则领取具体回调"]
    Claim --> Invoke["执行监听并处理结果"]
    Checks -->|拒绝| Error["返回分类错误"]
    Claim -->|once 已消费或入口关闭| Skip["按快照契约跳过或完成已准入工作"]
```

Context 的五种派发方法均经过 dispatch：先在 prepare_dispatch 中运行检查、选择监听，再通过 Dispatch::bind 固定参数和回调保留。调用不会重新寻找替代登记或重复执行已经通过的检查。EventDispatch 表达可筛选的目录选择，Dispatch 进一步保留本次已绑定工作，两种快照的准入和退出语义分别实现。

ListenerOccurrence 管理关闭、once 领取、在途工作和排空通知。元数据查询和过滤不消费 once；真正开始执行时领取一次资格，多个快照竞争同一 once 登记也只能有一个领取成功。已绑定快照可以保留 owner，调用方应及时执行或丢弃，避免持有它再等待对应 owner 退出。

#### 五种派发模式

| 入口 | 当前执行逻辑 | 完成与错误语义 |
|---|---|---|
| emit | 同步回调和异步监听的开始部分在返回前推进，挂起后的工作继续调度 | 返回时异步业务可能仍在执行；后续错误按派发与观察路径报告 |
| parallel | 启动所选通知工作并等待全部结束，汇总回调错误 | 返回表示本次选择的工作已完成；不规定回调完成顺序 |
| serial | 按顺序等待回答，用 BailValue 判断是否结束查找 | 第一个有效回答结束，全部继续则返回 None |
| bail | 同步推进到有效回答或需要返回的异步结果，交付 BailResult | 调用方可统一等待结果，后续监听是否继续由该模式规则决定 |
| waterfall | 参数映射和 around 处理组成续链，EventNext 共享剩余游标 | 可修改输入、输出或提前结束；保存 next 会保留尚需的执行归属 |

BailValue 的判断是类型契约：false、unit、None 等可表示继续；数值 0、空字符串和 NaN 仍属于回答。around 的 next 复用剩余游标，终端可能被重复调用，业务需要明确预期执行次数。

监听调用拦截通过 ListenerCall/ListenerResult 包装同步、异步和续链结果，保留参数类型、调用 Context 及执行节点。调用范围结束后，过期续链被拒绝。回调异常通过 CallbackError、CallbackFailure 和 DispatchError 保留登记身份及来源，panic 边界负责包含可恢复的回调失败。

这套机制提供进程内投递和生命周期协调，当前不保存持久消息、游标重放或跨进程队列。Service 的依赖唤醒使用自身按位置建立的订阅通道；业务 Event、内部状态通知和 ObservationHub 分别遵守各自契约。

实现入口：[event.rs](../crates/cordis/cordis-rs/src/event.rs)、[store.rs](../crates/cordis/cordis-rs/src/event/store.rs)、[context/events.rs](../crates/cordis/cordis-rs/src/context/events.rs)、[snapshot.rs](../crates/cordis/cordis-rs/src/event/snapshot.rs)、[dispatch.rs](../crates/cordis/cordis-rs/src/event/dispatch.rs)、[interceptor.rs](../crates/cordis/cordis-rs/src/event/interceptor.rs)。

### 3.1.6.3.5 Effect：资源登记、组合与关闭

```rust
ctx.effect_named("owned resource", move |_ctx| { // 初始化与清理共用一个资源所有者
    live.fetch_add(1, Ordering::SeqCst); // 演示本轮创建资源
    Ok::<_, io::Error>(move || async move { // 交出异步关闭动作
        live.fetch_sub(1, Ordering::SeqCst); // 关闭时释放演示资源
        Ok::<(), io::Error>(())
    })
}).map_err(io::Error::other)?; // 初始化或登记失败交给本次启动处理
```

示例来自[常用原语示例](../crates/cordis/cordis-rs/examples/design_plugin_primitives.rs)。effect、effect_named 和 effect_async 用于初始化资源并登记清理。初始化得到的 ResourceGroup 保存本组资源的清理关系；Generation 保存受管清理条目，EffectHandle 用于主动关闭或等待结果。

Generation 是资源范围的管理结构。PluginRunContext::defer、新服务、监听和任务登记到当前运行资源容器；effect 相关方法从 FiberEffectScope 创建资源组，把收集的结束动作登记到实例当前的效果范围。Driver 卸载时依次关闭运行资源及当前效果范围，再为可继续运行的实例建立新的效果范围。资源寿命由实际登记位置确定。

#### 资源登记的线性化边界

Generation 内保存登记闸门、按编号组织的 Effect、关闭屏障、取消信号和关闭结果。register_with 在同一开放检查内完成框架资源提交及清理关联，关闭与登记在这个边界决定先后。用户初始化和析构不在闸门锁内任意执行，闸门内只做受控的短登记操作。

Generation 区分“停止新登记”的 sealed 和“已请求取消”的信号。正常 retire 可以先封闭登记，再等待已有工作；立即 dispose 会更早发出取消。已经取得的资源关闭仍由其生命周期与报告判断完成。

每个 Effect 保存 FnOnce 清理、所属位置和完成结果。重复主动 dispose、所属代次退出和其他等待者汇合到同一次清理；取消某个等待者不会重新执行或转移已经开始的关闭动作。清理失败形成 CleanupFailure，包含标签、类别及原始错误来源。

#### 资源组与初始化失败

ResourceGroup 在父 Generation 中登记一个关闭子组的动作，子组维护自己的资源表和初始化状态。父级关闭向下约束新登记；显式子组关闭后，即使父实例以后恢复，该组也保持关闭。

Effect 的迭代或流式输入会逐项收集结束动作。初始化部分成功后出现错误或取消，需要回收已收集部分。异步初始化通过对应的资源组与完成屏障协调，避免只保存最终关闭函数而遗漏初始化中途创建的资源。

defer/defer_sync 用于为已经取得的资源登记关闭动作。登记失败时资源仍由取得方处理，通常由 RAII 对象承接。effect 的 setup 接收原 PluginRunContext，在其中直接 provide/on/spawn_task 的资源继续按该运行入口登记；返回的清理由新资源组收集，两种登记关系需要分别理解。

FiberEffectScope 允许实例在 Pending 期间登记自定义清理。这些登记可跨下一次恢复，随后一次相关卸载或最终退出会结束其当前清理范围，同时保持旧运行 Context 的服务和任务权限关闭。主动关闭的子组保持关闭，不能借实例恢复重新打开。

#### 受管任务的启动与结束

spawn_task 先创建等待启动信号的任务，登记取消与排空动作，登记成功后才允许用户 Future 首次运行。任务用原 Fiber owner 执行，通过完成通道返回 Arc<T> 或 Cancelled/Panicked 等分类错误。后台监护路径记录完成并清理对应登记。

主动关闭任务或代次退出会请求取消/abort，并等待完成通道确认收尾。TaskHandle::join 建立任务等待节点并检查递归。直接 tokio::spawn 的工作需要插件自行接入清理，框架不会从任意 Future 自动推导外部资源归属。可选 timer 在相同资源机制上实现计时回调的撤销和退出。

#### 关闭顺序、等待保护与显式转移

```mermaid
flowchart TD
    End["收到本轮或实例退出请求"] --> Seal["关闭登记并撤回新准入"]
    Seal --> Grace{"正常 retire？"}
    Grace -->|是| Drain["排空已有租约和已准入事件"]
    Grace -->|否| Cancel["发出取消信号"]
    Drain --> Children["结束受管子插件并等待资源屏障"]
    Cancel --> Children
    Children --> Cleanup["逆登记顺序逐项等待清理"]
    Cleanup --> Report["汇总 CleanupFailure 并形成关闭结果"]
```

Generation::start_close 只启动一次关闭过程，先执行屏障，再发出取消并按逆登记顺序等待清理。插件资源屏障负责在途调用、监听排空和子实例；服务读者释放后，依赖提供方才可继续结束。顶层逐项等待，嵌套组按自身组合关系关闭。

WaitGraph 跟踪 Fiber、Generation、Effect、Callback、Dispatch、Lease 和 Task 的实际等待边。建立边时检查可达性，拒绝递归等待或打断已有可中断等待；RAII 释放边。应用自己的锁和未接入框架的外部等待仍需要独立遵守并发约定。

OwnedCleanup/DetachedCleanup 用显式且唯一的凭据移动自定义清理责任，检查 Runtime、已附着状态、关闭状态及所有权关系。DetachedCleanup 丢弃会请求异步回收；需要确认进程退出前已完成时仍要显式等待。资源责任转移与服务访问权限分别管理。

实现入口：[effect.rs](../crates/cordis/cordis-rs/src/effect.rs)、[effects.rs](../crates/cordis/cordis-rs/src/resources/effects.rs)、[effect_body.rs](../crates/cordis/cordis-rs/src/sdk/effect_body.rs)、[tasks.rs](../crates/cordis/cordis-rs/src/resources/tasks.rs)、[ownership.rs](../crates/cordis/cordis-rs/src/effect/ownership.rs)、[wait_graph.rs](../crates/cordis/cordis-rs/src/wait_graph.rs)。

## 3.1.6.4 类或组件设计（必选）

### 3.1.6.4.1 核心结构关系

图中的类名对应 Rust 结构或内部协议，连线表达主要持有和协作关系。Arc/Weak 的实际形式在组件表和数据模型中说明。

```mermaid
classDiagram
    Runtime --> RuntimeInner
    Context --> RuntimeInner
    Context --> ServiceView
    Context --> ContextView
    RuntimeInner *-- Registry
    RuntimeInner *-- Catalog
    Catalog *-- ServiceStore
    Catalog *-- EventStore
    Registry --> Fiber
    Fiber --> PluginPayload
    Fiber --> Generation
    PluginRunContext --> Context
    PluginRunContext --> Generation
    PluginRunContext --> ServiceBindings
    Generation --> Effect
    ResourceGroup --> Generation
    ServiceStore --> Publication
    ServiceRef --> Publication
    ServiceLease --> LeaseGuard
    EventStore --> RawListener
    RawListener --> ListenerOccurrence
```

### 3.1.6.4.2 按五个原语划分组件

| 原语或支撑组件 | 主要职责 | 接口及交互边界 | 实现位置 |
|---|---|---|---|
| Plugin：Payload 与准备 | 保持插件、配置与依赖的类型对应；提供擦除调用协议 | 向接收路径交付 PreparedPlugin；调用用户 prepare/inject/apply | [plugin.rs](../crates/cordis/cordis-rs/src/plugin.rs) |
| Plugin：Fiber/Driver | 协调状态、命令、依赖收敛、配置修订和终止 | 与 Context 解析、Generation 清理及 Registry 驻留协作 | [lifecycle/](../crates/cordis/cordis-rs/src/lifecycle.rs) |
| Context：视图与访问 | 选择服务位置、事件空间、派生元数据及运行权限 | 克隆共享 Runtime；弱来源恢复不扩大权限 | [context/](../crates/cordis/cordis-rs/src/context.rs) |
| Service：Store/Bindings | 保存声明与发布，解析并固定本轮依赖，通知相关消费者 | 目录锁内短提交，检查和业务调用在锁外 | [service/](../crates/cordis/cordis-rs/src/service.rs) |
| Service：Ref/Lease/Control | 管理调用保留、调用者和提供方，执行同步读写控制 | 返回类型化能力及分类错误；不承担业务方法的数据一致性 | [call.rs](../crates/cordis/cordis-rs/src/service/call.rs) |
| Event：Store/Policy | 保存名称类型及监听索引，执行登记/派发检查 | 接收候选并批量公开，向执行层交付排序后的登记 | [event/store.rs](../crates/cordis/cordis-rs/src/event/store.rs) |
| Event：Dispatch/Invocation | 固定参数和回调，领取 once，执行各派发模式 | 与执行归属、取消和 owner 排空协调 | [event/dispatch.rs](../crates/cordis/cordis-rs/src/event/dispatch.rs) |
| Effect：Generation/Group | 资源登记、初始化组合、幂等关闭与错误汇总 | 承载服务、监听、子插件和自定义资源清理 | [resources/](../crates/cordis/cordis-rs/src/resources.rs) |
| Effect：Task/Ownership | 受管任务首次执行前登记；唯一凭据转移资源责任 | 与执行器和关闭屏障协作 | [tasks.rs](../crates/cordis/cordis-rs/src/resources/tasks.rs) |
| Runtime/Catalog | 公共目录、执行器、Registry 和运行标识 | 维持 Service/Event 的共同公开边界 | [runtime.rs](../crates/cordis/cordis-rs/src/runtime.rs) |
| Microtasks/Execution/WaitGraph | FIFO 后续执行、调用归属与框架可见等待保护 | 不接管任意用户线程或应用锁 | [execution.rs](../crates/cordis/cordis-rs/src/execution.rs) |
| Logger/Observation | 结构化日志和尽力的运行事实通知 | 对外提供订阅/导出入口，平台后端由适配器接入 | [logger.rs](../crates/cordis/cordis-rs/src/logger.rs) |

### 3.1.6.4.3 并发与跨组件提交

| 同步对象 | 保护的状态 | 锁内处理与锁外处理 |
|---|---|---|
| Runtime Catalog Mutex | 服务/事件目录与共同提交 | 锁内预检、索引更新及短状态提交；锁外回调、通知和候选析构 |
| Fiber Control Mutex、状态 RwLock | 已提交 payload、代次、终止标记、配置及状态修订 | 锁内检查和替换；配置控制、apply 与清理在锁外推进 |
| Generation gate | 新资源准入、登记编号和关闭状态 | 决定登记与关闭先后；具体初始化和异步清理在锁外 |
| Publication 值与读者记录 | 值修订、可用性证据、依赖与调用保留 | 短快照和计数；用户可用性检查及服务方法在锁外 |
| ListenerOccurrence / Effect 完成状态 | once、在途登记、清理领取与最终结果 | 领取/释放同步，等待用 Notify/watch，用户回调在锁外 |

目录、Control、资源 gate 和各对象锁各有范围。关键路径遵守源码中的组合顺序，避免在内部锁内等待用户代码；跨异步边界后依据修订及目标重新核对。Runtime 的多实例快照是逐实例采样，不能据此假设整个系统取得一次全局事务快照。

## 3.1.6.5 数据模型设计（必选）

### 3.1.6.5.1 存储形态与寿命

cordis-rs 的核心模型保存在进程内，当前不新增数据库表、数据库索引或内置持久化后端。主键和约束体现为实例 ID、类型、位置、登记编号及修订。插件业务需要跨进程恢复时，通过 Service 接入自己的持久化组件；运行时 ID、TypeId、Arc/Weak 和租约不写成可恢复业务记录。

| 模型 | 关键字段与类型 | 约束及寿命 |
|---|---|---|
| PluginPayload | plugin: Arc<dyn ErasedPlugin>；input/base_input: Arc<dyn Any + Send + Sync>；dependencies；identity；codec | 输入还原必须匹配原插件 Input；由活跃实例和操作候选持有 |
| FiberSnapshot | FiberId、plugin_name、spawn_origin、FiberState、revision/config_revision: u64、Option<GenerationId>、missing_dependencies、failure | 状态修订单调递增；Pending/Failed/Disposed 可无当前代次；属于采样数据 |
| FiberFailure / DisposeReport | 失败代次、cause；最终快照；Arc<[CleanupFailure]> | 保留原始失败和清理错误；正常报告形成前需要等待真实关闭 |
| ContextView | ID、parent、owner、base_url、depth | 克隆保留身份，派生创建新身份；仅元数据，不延长运行权限 |
| Service 声明与位置 | Declaration{name, TypeId, rust_type, kind}；ServiceKey{name, realm} | 同 Runtime 名称类型一致；Realm 绑定 Runtime 和服务声明 |
| Publication | occurrence、owner、ServiceCell、available、availability_revision、readers | 区分同位置新旧发布；值和可用性变化带修订，资源保留绑定准确发布 |
| ServiceBindings | owner、declared、selected、active | 固定本轮声明与实际发布；释放后撤回依赖保留 |
| EventNamespace / EventScope | Runtime ID、空间 ID；ScopeNode{provenance, parent} | Namespace 分区；Scope 采用节点身份和父链，来源跨 Runtime 时拒绝 |
| RawListener / ListenerOccurrence | name、namespace、sequence、Event TypeId、scope、owner、generation、kind、options、callback/准入状态 | 登记编号区分同名多监听；once 与在途工作在 occurrence 上协调 |
| Generation / Effect | owner、gate、sealed、取消信号、barrier、result；Effect 的 FnOnce cleanup 与 attachment | 开放范围内登记，关闭启动一次；结果可以被多个等待者共享 |
| TaskHandle<T> | 完成 watch、EffectHandle、任务 token | 结果为 Arc<T> 或 TaskError；任务清理属于创建它的运行代次 |

### 3.1.6.5.2 索引与一致性约束

| 索引或集合 | 当前结构与键 | 用途 |
|---|---|---|
| Registry residents | BTreeMap<FiberId, Arc<Fiber>> | 实例驻留、按身份查询和快照 |
| Service declarations / visible / staged | 名称 HashMap；位置 HashMap | 类型检查、当前可注入发布与候选分离 |
| DependencyIndex | ServiceKey → 弱订阅列表 | 精确通知相关消费者 |
| Event names / by_name | 名称 → TypeId；(名称, Namespace) → 有序登记 | 名称类型约束与事件选择 |
| Event policy 索引 | 类型化索引及全事件独立索引 | 统一检查链，同时保留内部角色 |
| Generation entries | 按登记编号组织的 BTreeMap | 资源组合和逆登记顺序关闭 |
| WaitGraph | 等待节点、边及出边索引 | 可达性检查和可中断等待定位 |

字段更新通过所属同步对象完成。事件名称记录在撤回最后监听后仍保留至 Runtime 结束；关闭后的资源组保持关闭；配置与状态修订分别使用，不能把单次状态 revision 当作已提交配置版本。

## 3.1.6.6 接口设计（必选）

### 3.1.6.6.1 接口覆盖与统一入口

底座公开 Rust 类型、trait 与方法，当前不新增 HTTP、REST 或跨进程 RPC 地址。宿主网络接口通过自己的协议调用底座。完整签名、全部成员、功能开关和逐 API 边界由[统一 API 文档](rust-cordis-api/index.html)生成；本节按五个原语明确关键调用协议及输入、结果和错误责任，扩展成员继续在对应模块中追溯。

| 原语 | 对外协议及配套能力 | 调用方与实现方 |
|---|---|---|
| Plugin | Plugin、PreparedPlugin/Change、FiberHandle、ConfigRef、更新控制、Registry | 作者实现生命周期；宿主/父级提交与管理；Driver 执行 |
| Context | Runtime、Context、PluginRunContext、ContextView、扩展/Realm/Namespace、反射入口 | 宿主创建运行域；插件使用本轮入口；Context/RunAccess 解析 |
| Service | Service、InjectSpec、ServicePublication、ServiceRef/Lease、读写控制、拦截/扩展/追踪、ServiceSlot | 提供方发布；消费者声明并调用；目录、绑定和租约保护 |
| Event | Event、Listener、ListenerOptions、检查/拦截、EventRouting、Dispatch、EventNext、BailResult | 接收方登记，发送方选择模式；事件目录及执行层处理 |
| Effect | EffectHandle、ResourceGroup、Effect 输入、TaskHandle、取消、实例级清理、资源转移、可选 Timer | 创建资源者登记；owner 退出或显式关闭触发清理 |

### 3.1.6.6.2 Plugin 协议

| 属性 | 约定 |
|---|---|
| 接口 | Plugin 的 name/prepare/inject/apply，Context::spawn 与 FiberHandle 控制 |
| 调用方 / 被调用方 | 宿主或父插件 → 准备与 Driver → 作者实现 |
| 方法形态 | prepare(Config) → Result<Input, PrepareError>；apply(PluginRunContext, &Input) → Send Future<Result<(), ApplyError>>；完整泛型见源码 |
| 输入 / 输出 | 外部配置、准备后的输入和依赖；返回句柄、状态、更新结果或清理报告 |
| 异常 | 准备失败不接收实例；启动失败记录 FiberFailure；修订冲突 StaleChange；递归等待 RecursiveWait；驱动异常 DriverStopped |
| 完成条件 | 接收、Active、配置提交与 Disposed 分别确认；更新错误区分提交前、提交后和结果未知 |

### 3.1.6.6.3 Context 协议

| 属性 | 约定 |
|---|---|
| 接口 | Runtime::new、context、Context 派生操作、PluginRunContext 资源入口 |
| 调用方 / 被调用方 | 宿主/插件 → Context、ServiceView、RunAccess |
| 方法形态 | Runtime::new(tokio::runtime::Handle) → Runtime；派生操作返回 Context 或带校验的 Result |
| 输入 / 输出 | 执行器、类型化扩展、Realm、Namespace、Scope、路由；返回共享运行域下的选定视图 |
| 异常 | 外部 Runtime、错误服务 Realm、失效运行访问；元数据恢复可以返回 None |
| 完成条件 | clone/派生完成只改变视图持有和选择；资源是否可登记由所属运行状态检查 |

### 3.1.6.6.4 Service 协议

| 属性 | 约定 |
|---|---|
| 接口 | Service::NAME/KIND，provide、get、call/call_async、lease 与可用性更新 |
| 调用方 / 被调用方 | 提供方 → 目录；消费者 → ServiceRef → 原提供方实现 |
| 方法形态 | provide<S: Service>(Arc<S>) → Result<ServicePublication<S>, ResourceError>；get<S>() → Result<ServiceRef<S>, ServiceLookupError>；调用签名随闭包/服务契约确定 |
| 输入 / 输出 | 服务类型、准确位置、实现与参数；返回发布控制、调用结果或绑定发布的租约 |
| 异常 | InvalidName、TypeConflict、Duplicate、DependencyCycle、Undeclared、Missing、InactiveContext 及控制链分类错误 |
| 完成条件 | 发布候选与可注入公开分开；call 期间保护资源，长期保留由显式租约表达 |

### 3.1.6.6.5 Event 协议

| 属性 | 约定 |
|---|---|
| 接口 | Event、on/once、检查链、emit/parallel/serial/bail/waterfall、快照与路由 |
| 调用方 / 被调用方 | 监听插件登记；发送插件 → 事件选择/执行 → 被选监听 |
| 方法形态 | on<E: Event>(Listener<E>) → Result<EffectHandle, ResourceError>；各派发方法按 3.1.6.3.4 的模式返回同步结果、Future、回答或处理链结果 |
| 输入 / 输出 | E::NAME、E::Args、路由与模式；返回 E::Output 的约定结果或回调错误 |
| 异常 | InvalidEventName、EventTypeConflict、ForeignRuntime、检查拒绝、模式/角色不匹配及带登记身份的 CallbackFailure |
| 完成条件 | emit 与异步业务完成分开；等待型入口按各模式完成；once 在实际领取时消费 |

### 3.1.6.6.6 Effect 协议

| 属性 | 约定 |
|---|---|
| 接口 | effect/defer、资源组、spawn_task、EffectHandle/TaskHandle、清理转移 |
| 调用方 / 被调用方 | 资源创建者 → Generation 登记；主动关闭或 owner 退出 → 清理实现 |
| 方法形态 | 清理为 FnOnce → Future<Result<(), Error>>；spawn_task(Future<Output=T>) 返回受管任务；完整签名与调用说明见统一文档 |
| 输入 / 输出 | 初始化或关闭动作、标签、Future、转移凭据；返回组/句柄、共享任务结果及清理报告 |
| 异常 | GenerationClosed、CleanupFailure、任务取消/panic/执行器停止、错误归属及递归等待 |
| 完成条件 | 登记成功后资源由实际 owner 管理；关闭请求、等待取消与真实完成分别处理 |

## 3.1.6.7 可观测设计（必选）

### 3.1.6.7.1 当前事实来源与输出

Runtime 初始化时创建 LoggerState、ObservationHub，并登记内置 LoggerService。日志结构保留 sequence、timestamp_ms、名称、级别、参数及可选 FiberId；FiberId 仅记录身份，日志缓冲不应通过它保留运行实例。

Logger 提供名称/级别、格式化、有限内存缓冲和 exporter。exporter 在产生日志的路径同步调用，panic 被包含并累计 failed_exports；慢 I/O 需要适配器用有界队列交给后台任务，不能把同步入口当作自动具备异步输出和限流。

ObservationHub 对实例接收/状态/移除、服务可见性、监听登记、派发完成和日志产生记录，按过滤条件为订阅者分别调度异步回调。同一导出路径再次进入相同 Hub 时停止递归导出；慢订阅者和回调错误不作为主操作成功条件。当前分发按尽力方式工作，没有通用的持久队列或无损重放。

| 类别 | 当前来源 | 采集和上报约定 |
|---|---|---|
| 生命周期日志/事实 | FiberSnapshot、InternalPlugin/InternalStatus、ObservationKind | 在状态提交后通知；以 FiberId、修订和代次定位，事实确认回查状态 |
| 服务与监听变化 | InternalService、目录及监听元数据、观察记录 | 事件触发刷新，宿主周期对账；不能用尽力通知替代精确资源账本 |
| 日志 | LoggerService、LogRecord、exporter、failed_exports | 缓冲和格式化由底座提供；脱敏、磁盘/远端留存由输出适配器完成 |
| tracing | caller/definition Context、TraceContext/Traceable 与宿主调用边界 | 底座保留显式调用来源；APM/OpenTelemetry 的 span、采样和网络上报由宿主适配 |
| 实例/状态指标 | Runtime snapshot 按状态分组、missing_dependencies | 宿主按自己的采集周期计算；源码未内置固定周期和产品告警阈值 |
| 活跃监听与导出失败指标 | event_listeners、failed_exports | 目录值可直接采样；跨 Namespace 汇总由宿主组织 |
| 延迟、吞吐和业务错误率 | 调用入口的计时与业务结果 | 由宿主/插件埋点定义口径；ObservationKind 当前不包含通用操作耗时 |

采集端以异步、限流、脱敏和失败隔离为接入约束。记录中避免保存完整配置、凭据、事件敏感参数和不必要的强引用。可靠审计与持久化上报由明确的存储契约承担，日志和观察后端故障不更改已经提交的生命周期事实。

实现入口：[logger.rs](../crates/cordis/cordis-rs/src/logger.rs)、[observation.rs](../crates/cordis/cordis-rs/src/observation.rs)、[event/internal.rs](../crates/cordis/cordis-rs/src/event/internal.rs)。

## 3.1.6.8 DFX设计（必选）

| 维度 | 当前实现要点 | 边界与验证方式 |
|---|---|---|
| 性能 | 服务按位置、事件按名称/空间索引；依赖通知只触达相关订阅；Arc 共享及派生视图减少复制 | 对监听数、依赖数、深层处理链及并发负载分别测量；回调业务耗时由业务承担 |
| 并发一致性 | 目录共同提交、代次登记闸门、配置修订检查、异步边界后复核 | 覆盖准备、公开、关闭、更新和取消竞争；不能把单次全量快照当全局事务 |
| 可靠性 | 清理幂等、候选回收、保留失败分类、关闭结果可等待 | 已登记清理失败继续汇总；执行器必须存活到收尾完成 |
| 可恢复性 | 服务变化后重新检查依赖，restart/配置更新重建运行 | 本地内存按新 apply 重建；跨进程业务恢复由外部持久化服务实现 |
| 内存与资源 | 弱引用避免目录元数据持有 Runtime；旧发布由租约和快照明确保留；有限日志缓冲 | 长期持有 Dispatch、EventNext、Lease 会延长资源寿命；没有通用硬内存配额 |
| 调度与负载 | FIFO 反应队列管理框架后续执行，任务显式受管 | 当前队列/命令通道含无界结构；准入、背压和工作负载上限由宿主组合，不能承诺自动硬限流 |
| 类型与输入安全 | prepare/inject 校验、TypeId、准确 Realm、参数保持类型的检查链 | 用户回调仍可产生外部副作用；同进程插件需要遵守信任和取消约定 |
| 等待安全 | 服务发布依赖环、所有权环和实际等待图各按自身图检查 | 不观察任意业务 Mutex、原生线程或外部系统等待 |
| 故障隔离 | 回调/准备/清理的可捕获 panic 与分类错误边界 | panic=abort、进程崩溃、OS 终止和不返回的原生代码需要执行环境处理 |
| 可维护性 | 五组原语分别维护，公开签名由 AST 生成，测试与源码分目录 | API/行为修改沿用行为审查、模块导读、生成及回归流程 |

性能数据按对应场景、源码基线和测量方法解释。API 微基准衡量具体调用路径，完整业务吞吐、长时间运行内存和硬预算分别验证。各项结果见性能测量结果和测量方法。

进程内 Context/Namespace/Realm 的视图隔离与不可信代码的操作系统隔离分别实现。原生 Loader 的兼容构建与信任检查需要宿主执行环境配合，不能据此推导为进程内任意代码已受沙箱约束。

## 3.1.6.9 资产兼容设计（必选）

资产兼容性由接口签名、参数类型、运行语义和持久化格式共同决定。各类资产使用 cordis-rs 时遵守以下契约与约束。

| 兼容维度 | 当前结论 | 需要保持或核验的条件 |
|---|---|---|
| Rust/SDK 接口 | 兼容性由签名与调用语义共同确定 | 关联类型、Send/Sync、返回错误、可见性和 feature 改变都需要编译及行为回归 |
| 事件兼容 | 共享同一 Event 契约时按当前类型与时序使用 | 名称、Event 类型、Args/Output、派发模式、默认路由或公开时机改变需要适配；同名不同类型仍冲突 |
| 出入参兼容 | 类型化配置、Service 与 Event 参数以共享契约为准 | 字段、必需性、枚举分支和业务可用性判定变更需要调用方核验 |
| 配置与持久化资产 | 内核无业务数据库迁移；Loader 文件配置和业务存储各自维护格式 | ConfigCodec/配置树变化由对应模块提供版本方案；Runtime ID 和对象保留不能恢复为持久数据 |
| 运行逻辑兼容 | 状态机、依赖重跑、Keep、once、BailValue、清理与取消按本文基线 | 这些规则变更即使方法名不变，也需要重跑时序和生命周期回归 |
| 原生插件代码映像 | 依赖兼容宿主与构建协议 | Rust 动态对象没有跨任意编译器/依赖版本的稳定 ABI 承诺，按 Loader 兼容检查重编译和装配 |
| TUI/HTTP/SSE | 接口契约由宿主管理 | 将底座状态映射为 UI 和网络结果时，保留 Pending、提交、完成和错误分类的区别 |

## 3.1.6.10 配置设计（必选）

### 3.1.6.10.1 构建与运行配置

| 配置项 | 类别 | 含义与取值 | 当前默认值 | 生效方式与影响 |
|---|---|---|---|---|
| Cargo features.default | 构建功能 | 默认启用的可选模块集合 | 空集合 | 编译时确定核心依赖范围 |
| Cargo feature loader | 构建功能 | 配置树、计划、实时加载条目及相关序列化 | 关闭 | 重新编译后启用 Loader 模块 |
| Cargo feature timer | 构建功能 | 受管计时相关功能 | 关闭 | 编译时启用 Tokio time 相关依赖 |
| Cargo feature environment | 构建功能 | dotenv 和变量展开等工具 | 关闭 | 编译时启用 regex；宿主显式调用相应加载工具 |
| Cargo feature loom-tests | 测试功能 | 并发模型验证入口 | 关闭 | 测试构建使用 |
| Plugin::Config / Input | 插件配置 | 作者定义类型，由 prepare/codec 校验 | 各插件自行定义 | 启动时准备；通过 update 形成新的已提交修订 |
| UpdateDecision | 更新控制结果 | Keep / Restart | 没有当前控制结果时走重启路径 | Keep 仍需依赖要求兼容；不能作为任意配置的热生效保证 |
| EventRouting | Context 视图 | Broadcast / GlobalOnly / Subtree / TargetAndAncestors | Broadcast | 派生 Context 后对相应派发有效 |
| EventNamespace / Scope | Context 视图 | 当前 Runtime 的空间和位置标识 | 根入口空间 0、根 Scope | 创建/派生后生效；错误来源被拒绝 |
| ListenerOptions | 登记选项 | global、priority、once、prepend | false、0、false、false | 每次登记时固定选项，影响路由、顺序与领取 |
| LoggerConfig | 日志配置 | 可选 name / level | 未设置时继承现有规则 | Context 日志视图及 exporter 决定有效输出 |
| 日志缓冲容量 | Runtime 日志状态 | 非负 usize，由 set_buffer_size 设置 | 1000 条 | 立即调整，超出时淘汰旧记录，0 可关闭缓冲 |
| LogExporterOptions | 输出配置 | colors、max_length、levels、formatters | 0、10240、空映射、空映射 | 每个 exporter 登记时使用；输出后端由适配器负责 |

### 3.1.6.10.2 配置更新与资源提交

ConfigValue 保存原类型化对象和显式投影，ConfigCodec 负责原始输入解析及只读呈现，并校验 Input 类型和对象对应关系。内部配置处理按 Preview、Apply、Update 阶段执行，通过普通事件检查链组织；需要登记的候选资源放入配置资源组。

预览不提交配置或目标实例的资源。实际更新经过当前代次控制和修订核对后才替换 payload；候选被拒绝或失效时关闭对应资源组。Keep 提交新的已准备输入，已有 ConfigRef 读取最新修订；重新运行则结束旧配置关联资源并按新输入初始化。提交成功与业务启动成功分别返回和观察。

当前内核不自动读取名为 LOG_LEVEL、依赖超时、全局限流或熔断的产品配置。宿主可通过现有日志、配置和管理入口组合这些策略，并在自己的设计中确定名称、默认值、阈值和更新方式。

## 附录 A 实现与验证依据

### A.1 可运行示例

| 目的 | 源码与命令 |
|---|---|
| 准备、启动和正常退出 | [design_minimal_plugin.rs](../crates/cordis/cordis-rs/examples/design_minimal_plugin.rs)；`cargo run --locked -p cordis-rs --example design_minimal_plugin` |
| 五组原语的常用组合 | [design_plugin_primitives.rs](../crates/cordis/cordis-rs/examples/design_plugin_primitives.rs)；同名 cargo example |
| 实例和运行代次 | [design_plugin_lifecycle.rs](../crates/cordis/cordis-rs/examples/design_plugin_lifecycle.rs)；同名 cargo example |
| 每会话独立事件空间 | [design_session_events.rs](../crates/cordis/cordis-rs/examples/design_session_events.rs)；同名 cargo example |
| Subtree / TargetAndAncestors | [design_event_routing.rs](../crates/cordis/cordis-rs/examples/design_event_routing.rs)；同名 cargo example |

代码片段按用途分别位于宿主、提供方或消费者，完整类型和运行环境以示例文件为准。Rust 代码右侧注释解释对应操作，内部算法和同步约束由正文及源码链接说明。

### A.2 关键回归与基线

| 原语 | 回归入口 | 验证的主要行为 |
|---|---|---|
| Plugin | [lifecycle.rs](../crates/cordis/cordis-rs/tests/lifecycle.rs)、[configuration_live.rs](../crates/cordis/cordis-rs/tests/configuration_live.rs) | 准备边界、依赖收敛、取消、重启、Keep 与退出报告 |
| Context | [context_views.rs](../crates/cordis/cordis-rs/tests/context_views.rs)、[context_authority.rs](../crates/cordis/cordis-rs/tests/context_authority.rs) | 视图来源、权限寿命、弱引用和调用上下文 |
| Service | [service_bindings.rs](../crates/cordis/cordis-rs/tests/service_bindings.rs)、[control_primitives.rs](../crates/cordis/cordis-rs/tests/control_primitives.rs) | 发布/调用保留、依赖环、内部读写控制 |
| Event | [event_subtree.rs](../crates/cordis/cordis-rs/tests/event_subtree.rs)、[prepared_dispatch.rs](../crates/cordis/cordis-rs/tests/prepared_dispatch.rs)、[live_events.rs](../crates/cordis/cordis-rs/tests/live_events.rs) | 路由、快照准入、once 和初始化期可见性 |
| Effect | [effect_scopes.rs](../crates/cordis/cordis-rs/tests/effect_scopes.rs)、[fiber_effect_scope.rs](../crates/cordis/cordis-rs/tests/fiber_effect_scope.rs)、[graceful_retirement.rs](../crates/cordis/cordis-rs/tests/graceful_retirement.rs) | 初始化/清理、实例级清理、正常排空和退出升级 |

验证在仓库根目录执行，Windows 先加载 `scripts/enter-dev-env.ps1`。普通测试与固定版本 TS 对照分别验证各自列出的行为，产品宿主和跨平台验收使用对应环境的独立结果。

```powershell
cargo test --locked -p cordis-rs --all-features
cargo test --locked -p cordis-rs --no-default-features
python -B scripts/cordis_api_audit/build_api_reference.py --check
node scripts/cordis_api_audit/oracle/verify.mjs
```

运行日志、源码校验值和测量结果保存在忽略目录或 CI 制品，不作为本设计的入库附件。

### A.3 文档与模型维护

图以可编辑 Mermaid 源码保存，支持仓库评审和维护。CloudModeling/IDP 与 API Designer 在线模型状态：未关联。接口统一入口由源码 AST、行为审查和生成脚本维护。

框架问题和能力增量继续由[跟进台账](cordis-followups.md)管理。本文按当前实现组织正文，后续实现或行为变化时更新对应原语、数据模型、接口边界与回归证据。
