# 3.1.6 cordis-rs 底座详细设计

设计对象：`cordis-rs 0.2.0`。文档版本：v1.2，待评审。日期：2026-11-30。


使用 cordis-rs 时，工具、模型或存储等模块都可以作为插件运行。插件作者需要告诉框架：这个模块依赖什么、启动时做什么、向其他模块提供什么，以及退出时怎样收尾。**cordis-rs 负责把这些声明连接起来，管理插件从启动到退出的整个过程。**

本文按照CodeAgent 详细设计模板组织。先解释运行时怎样搭起来，再按 Plugin、Context、Service、Event、Effect 五个原语说明内部实现，最后展开各组件的数据、并发和错误处理。阅读正文可以理解“为什么有这个对象、调用之后发生什么”；查找完整方法签名时使用[统一 API 文档](rust-cordis-api/index.html)。源码基线和验证记录见附录。

## 3.1.6.1 方案概述（必选）

### 3.1.6.1.1 设计目标与范围

可以从一个具体过程理解底座的作用：工具插件需要存储服务，存储尚未就绪时，框架让工具插件等待；存储出现后，框架启动工具插件；存储退出时，框架让依赖它的插件结束这次运行，并收回相应资源。配置更新、服务调用和事件处理也遵守这套生命周期规则。

公共契约从固定 TS Cordis 的原语、作者使用模型和可观察行为推导：普通插件通过 `plugin` 挂载，初始化中的监听登记即公开，失败或退出时撤回；通过 `effect` 建立资源与清理，通过 `on/once` 登记监听，并分别使用各个派发原语。Rust 的类型、所有权和 Future 用来表达这些契约，具体同步与存储结构在内部选择。

每个额外入口都需要独立的能力依据和完成条件。提前校验一组候选、审查配置修订、检查失败状态和显式移交清理责任属于可独立验证的框架能力；普通操作使用统一入口。相邻的 rust-dsh 与 CodeAgent 负责适配契约并提供回归场景，其现有调用方式不决定框架的公开模型。

语法和行为差异分别记录为语言表达差异、尚未实现的能力和主动设计差异。当前根 Context 的资源登记约束、配置更新控制与 next 有效期等规则属于具体实现或能力边界，不能仅以 Rust 为理由认定已经等价；逐项结论由统一 API 审查和差分回归维护。

底座提供五个基本能力，文中称为“原语”。先记住它们各自解决的问题，后面再看具体类型。

| 原语 | 插件作者用它做什么 |
|---|---|
| Plugin（插件） | 描述模块的配置、依赖和启动逻辑 |
| Context（上下文） | 确定从哪里找服务、向哪里发事件，以及当前可以使用哪些能力 |
| Service（服务） | 调用另一个插件明确提供的能力 |
| Event（事件） | 让一个或多个处理者参与通知、回答或处理链 |
| Effect（资源清理） | 告诉框架资源怎样结束，让退出过程能够等待清理完成 |

本文解释这五项能力怎样实现，以及配置、调度、日志和等待检查怎样支撑它们。模型和工具的业务逻辑、会话数据、存储后端、HTTP 接口、插件包分发及操作系统隔离，由各自模块设计。这里重点说明底座怎样管理这些模块及其资源。

框架还提供官方 Loader、日志、运行查询与观察，以及可选的定时器和环境准备工具。这些能力的使用入口、启用方式和责任边界集中在 [3.6 内置插件与配套能力](#31636-内置插件与配套能力)。关于配置怎样转成待运行插件、源码怎样加载和热更新，参见 [3.6.1 官方加载器](#316361-官方加载器loader)。

### 3.1.6.1.2 总体实现结构

```mermaid
flowchart TB
    subgraph HostSide["宿主应用"]
        Host["宿主接入代码：提供执行器并挂载插件"]
        Executor["异步执行环境：Tokio"]
    end
    subgraph Core["插件运行域与五个原语"]
        Runtime["保存一套插件运行状态：Runtime、RuntimeInner"]
        Context["选择访问范围并登记能力：Context、PluginRunContext"]
        Plugin["推进插件启动、重启与退出：Fiber、Driver"]
        Config["解析和检查配置：ConfigRequest、ConfigResolution"]
        Services["发布、查找和调用服务：ServiceStore"]
        Events["查找监听并派发事件：EventStore、Dispatch"]
        Resources["结束任务并清理资源：Generation、ResourceGroup"]
        Registry["实例登记与发现：Registry"]
    end
    subgraph Support["执行支撑与运行观察"]
        Queue["异步调度：Microtasks"]
        Execution["调用执行与异常边界：Execution"]
        Waits["等待关系检查：WaitGraph"]
        Logger["结构化日志：Logger"]
        Observation["通知运行变化：ObservationHub"]
    end
    Host -->|创建并持有| Runtime
    Executor -.->|Handle| Runtime
    Runtime --> Context
    Runtime --> Registry
    Context --> Plugin
    Plugin --> Config
    Plugin -->|建立和关闭本次运行资源| Resources
    Context -->|登记与共同发布| Services
    Context -->|登记与共同发布| Events
    Plugin -->|推进异步工作| Queue
    Queue -->|调度任务| Executor
    Services --> Execution
    Events --> Execution
    Resources --> Waits
    Execution -->|标识当前等待方| Waits
    Runtime --> Logger
    Logger --> Observation
```

图分为三部分：上面是启动应用并提供执行环境的宿主；中间是管理插件和能力的核心；下面是调度、等待检查与日志等支撑组件。实线表示主要创建或调用关系，虚线表示把执行器句柄交给框架。各结构具体持有什么对象，见[组件设计](#31641-组件边界与章节划分)。

先沿着一次插件启动来看：应用创建 `Runtime`，从中取得 `Context`，再把插件交给框架。框架为插件创建实例 `Fiber`，由生命周期驱动器 `Driver` 推进启动。插件的 `apply` 每执行一次，就产生一次运行，也称一个运行代次；这次运行使用 `PluginRunContext` 登记服务、监听、任务和清理动作。

服务先作为待发布项保存。普通 `plugin()` 的监听和检查在登记时即时公开，可能在初始化完成前接收外部回调；显式 `PreparedPlugin + spawn/mount` 默认暂存事件入口。初始化成功且依赖仍然有效时，框架在同一次[目录提交](#目录提交与撤回)中提交服务、暂存的候选监听和 `Active` 状态。退出时，框架先阻止新的工作进入，再等待已有工作结束并执行清理。`Catalog` 保存服务与事件目录，`Generation` 记录一次资源范围的状态，二者分别支撑发布和回收。

后台还有几项工作持续进行：`Microtasks` 安排后续异步执行，`Execution` 记住当前调用来自哪个插件，`WaitGraph` 检查是否出现相互等待。`Registry` 让应用可以找到已挂载实例，`Logger` 输出日志，`ObservationHub` 通知观察者发生了什么。每个节点都在[组件边界表](#31641-组件边界与章节划分)中对应到详细章节。

### 3.1.6.1.3 Runtime 架构

#### 先分清执行环境与插件管理

理解这里的架构，先分清三件事：**谁让异步代码跑起来，谁管理插件，谁决定应用启动和退出。** 使用 Cordis 的应用程序称为宿主。宿主创建 Tokio 执行环境，再创建一套 Cordis 插件、服务、事件和资源状态；下面把这套独立状态称为“运行域”。

| 对象 | 它是什么 | 负责什么 |
|---|---|---|
| `tokio::runtime::Runtime` | 让异步代码运行的执行环境，可以理解为“发动机” | 提供线程、异步 I/O 和计时能力，调度 `Future` 对应的工作 |
| `tokio::runtime::Handle` | 使用现有执行环境的句柄 | Cordis 通过它提交任务，宿主负责执行环境的寿命 |
| `cordis_rs::Runtime` | 管理一套插件的公开入口 | 创建根上下文，提供实例查询和观察入口 |
| `RuntimeInner` | 这套插件共享的内部状态 | 保存目录、实例记录、资源归属、队列和日志等设施 |
| 宿主接入代码 | 调用 cordis-rs 的应用入口 | 提供执行器句柄，交付插件定义，并在执行器关闭前等待插件退出 |

**两个 `Runtime` 管的是不同层次。** Tokio 管理异步执行；Cordis 管理插件及其协作。创建 Cordis `Runtime` 时，传入已有执行环境的 `Handle` 即可。多个 Cordis 运行域可以共用同一个 Tokio 执行环境，同时保有各自独立的目录和实例记录。

```mermaid
flowchart TB
    Host["调用 cordis-rs 的宿主"] --> Executor["Tokio：执行异步任务"]
    Host -->|创建并持有| Cordis["cordis_rs::Runtime"]
    Executor -.->|提供 Handle| Cordis
    Cordis --> Inner["RuntimeInner：共享管理状态"]
    Cordis -->|context| Context["根 Context：插件与能力入口"]
    Context -->|共享状态| Inner
    Inner --> State["实例、目录与资源归属"]
    Inner --> Jobs["调度队列与受管任务"]
    Jobs -->|使用 Handle| Executor
    Context -->|挂载插件| Fibers["FiberHandle：实例管理句柄"]
    Host -->|保存句柄并等待退出| Fibers
```

顺着图看，宿主提供执行环境并创建 Cordis `Runtime`。`Runtime` 与从中派生的 `Context` 共同引用 `RuntimeInner`。需要执行异步工作时，框架通过 `Handle` 使用 Tokio。实线表示创建、持有或调用，虚线表示句柄交接。

#### 宿主创建执行环境

cordis-rs 需要一个正在运行的 Tokio 执行环境。宿主可以在同步入口创建它，再用 `block_on` 调用 Cordis。下面展示最小接入方式，完整代码位于框架的示例目录。

业务遇到 `.await` 时可以暂停等待，Tokio 继续处理其他已就绪任务；等待条件满足后，再推进对应的 `Future`。

```rust
let executor = tokio::runtime::Builder::new_multi_thread() // 创建宿主异步执行环境
    .enable_all() // 启用本次构建支持的 I/O、计时等运行设施
    .build()?; // 取得 Tokio Runtime
```

这段代码放在同步启动入口。随后，宿主在 `executor.block_on` 内挂载插件并初始化业务。应用入口返回后，宿主负责结束这份执行环境。

#### 创建 Cordis 运行域并挂载插件

有了执行环境，就可以创建 Cordis。`Handle::current()` 取得当前 Tokio 环境的句柄；`Runtime::new` 使用它创建插件运行域，同时准备实例登记、服务与事件目录、调度队列及日志设施。接着调用 `context()`，得到挂载根插件的入口。

```rust
let cordis = Runtime::new(tokio::runtime::Handle::current()); // 将执行器句柄交给 Cordis
let root = cordis.context(); // 取得插件装配入口
let fiber = root.plugin(plugin, ()).await?; // 校验配置、挂载插件并确认启动结果
let startup = fiber.ready().await; // 取得本次启动结果，可能包含 Pending 或错误
```

片段中的 `Runtime` 指 `cordis_rs::Runtime`，`plugin` 是完整示例中的插件定义。调用 `Handle::current()` 时，当前线程需要处于 Tokio 环境中；宿主也可以直接从自己创建的 Tokio 运行时取得句柄并传入。

普通挂载通过 `plugin(plugin, config)` 一次提交插件定义与原始配置。框架同步准备配置和依赖声明，并立即开始安装；返回的 Future 用于等待启动结果，丢弃等待不会取消已经开始的安装。等待成功后取得 `FiberHandle`，用它观察或控制实例。

`plugin(...).await` 会报告配置和启动失败。缺少必需依赖时，仍可成功取得处于 `Pending` 的实例；业务可用性需要结合状态和目标服务判断。Loader 需要提前审查候选或保留 Failed 句柄时，可以显式使用 `PreparedPlugin` 与 `spawn/mount`，其取消和错误交付方式见后文。关于 Loader 怎样组织这些调用，参见 [3.6.1 官方加载器](#316361-官方加载器loader)。

`ready()` 会报告启动失败，也允许成功返回 `Pending`。调用业务之前，还要检查实例是否为 `Active`，以及目标服务自身的就绪条件。

#### RuntimeInner 中的状态与任务怎样协作

可以把 `RuntimeInner` 理解为这一套插件共用的管理状态：`Registry` 记录有哪些实例，`Catalog` 记录有哪些服务和事件监听，资源归属记录说明退出时谁负责清理谁。克隆 `Context` 后仍使用同一份状态；派生上下文只是调整服务位置、事件范围或附加信息。

运行过程中，`Driver` 持续处理依赖变化、配置更新、重启和退出。`Microtasks` 为接入 Cordis 队列的后续执行安排先入先出顺序，也就是 FIFO。实际执行由 Tokio 提供；宿主自行启动的其他 Tokio 任务按自己的调度规则运行。

因此，理解一次 `.await` 时，要看它等待的具体操作：等待启动检查、等待一组事件处理者，或等待插件清理，完成条件各不相同。代码开始执行之后，插件状态和资源清理结果仍要通过对应接口确认。

#### 关停顺序与完成确认

**关停顺序是先结束插件，再结束执行环境。** 插件退出时仍可能需要等待服务调用、停止任务或关闭文件，这些工作需要 Tokio 继续运行。cordis-rs 通过 `FiberHandle` 提供退出操作，调用方等待其结果后再结束执行环境。

```rust
let closed = fiber.dispose().await; // 等待插件及其已登记资源关闭
let startup = startup?; // 报告启动错误前先完成上述退出尝试
let report = closed?; // 取得实际关闭报告
assert_eq!(startup.state, FiberState::Active); // 本例无缺失依赖，检查预期状态
assert!(report.cleanup_failures.is_empty()); // 检查本次资源清理结果
assert!(cordis.snapshot().fibers.is_empty()); // 确认实例已从登记表移除
```

调用 `dispose` 会发出取消请求并等待清理结果。希望先让已开始的工作完成时，可以使用 `retire`，具体区别见生命周期章节。应用退出时，需要显式等待对应报告，确认受管资源已经完成收尾。

示例在插件关闭后调用 Tokio 的 `shutdown_timeout`。这个等待参数属于示例对执行环境的管理，cordis-rs 本身没有规定应用级关停超时。插件清理是否完成，由插件关闭报告确认。

完整可运行代码见 [Runtime 架构示例](../crates/cordis/cordis-rs/examples/design_runtime_architecture.rs)，运行域实现见 [runtime.rs](../crates/cordis/cordis-rs/src/runtime.rs)。示例只展示调用 cordis-rs 必需的创建、挂载和退出顺序。

在仓库根执行 `cargo run --locked -p cordis-rs --example design_runtime_architecture`，预期依次输出 `plugin active` 和 `plugin cleanup`；示例同时检查 `Active` 状态、清理错误列表和最终实例登记表。

### 3.1.6.1.4 实现必须保持的约束

1. 同一运行域中的服务名称对应固定的 Rust 类型；同一服务位置同时只有一个有效提供方。
2. 插件按自己声明的依赖启动；初始化完成后，再检查依赖提供方是否发生变化。
3. 资源所属范围关闭后，拒绝继续登记资源，避免清理过程不断接收新工作。
4. 退出先阻止新工作进入，再处理已有工作和清理；调用方通过最终报告确认完成。
5. 普通 `Arc` 保证 Rust 对象还在；服务关联的文件、连接等资源，需要相应租约和关闭机制保护。

## 3.1.6.2 关键技术选型（必选）

### 3.1.6.2.1 组件与依赖

实现依赖 Rust 的类型检查和所有权机制，异步执行使用宿主提供的 Tokio。下表说明各依赖承担的具体工作。版本来自 [Cargo.lock](../Cargo.lock)，功能开关见 [cordis-rs 清单](../crates/cordis/cordis-rs/Cargo.toml)和[官方 Loader 清单](../crates/cordis/cordis-loader/Cargo.toml)。许可证来自已下载包的元数据，正式合规与漏洞检查仍需按项目流程执行。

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

开发阶段还使用 `loom 0.7.3` 检查并发模型，使用 `trybuild 1.0.125` 检查哪些写法应通过或无法编译，使用 `criterion 0.8.2` 测量性能。这些依赖只服务于开发和验证。

### 3.1.6.2.2 核心运行机制

不同插件和服务具有不同 Rust 类型，框架需要把它们放进同一份目录。内部用 `Any` 保存这些不同类型的值，用 `TypeId` 记住类型身份；取回时先检查类型，再还原对象。对插件作者而言，服务和事件参数仍由具体 Rust 类型约束，编译器可以检查调用是否匹配。

多个插件会同时访问目录，所以目录修改通过短时间加锁完成。耗时初始化、用户回调和异步等待交给各实例的 `Driver` 在锁外执行。等待期间状态可能变化，返回后需要再检查依赖、版本和关闭状态，才能继续提交结果。

资源清理通过 `Effect` 显式登记，完成后交付结果。这样，文件关闭或后台任务停止等需要异步等待的工作也能纳入退出流程。Rust 的 `Drop` 可以发起退出或释放句柄；需要确认收尾结果的地方，使用可等待的清理接口。

## 3.1.6.3 关键实现逻辑（必选）

### 3.1.6.3.1 Plugin：从挂载到退出的生命周期

#### 3.1.6.3.1.1 插件定义与挂载

##### 插件准备：从配置得到可挂载的定义

```rust
let greeting = root.plugin(GreetingPlugin, "CodeAgent".to_owned()).await?; // 准备并接收一个插件实例
let state = greeting.ready().await?; // 等待当前启动协调完成，并检查启动失败
assert_eq!(state.state, FiberState::Active); // 本例没有缺失依赖，确认预期状态
```

这段代码完成三件事：把插件交给框架、取得启动检查结果、确认它已经进入 `Active`。完整类型见[最小插件示例](../crates/cordis/cordis-rs/examples/design_minimal_plugin.rs)。根 `Context` 创建的实例由宿主管理；插件运行中的 `PluginRunContext` 创建的实例由父插件这次运行管理。

当插件列表来自配置文件时，[3.6.1 官方加载器](#316361-官方加载器loader)负责解析条目和准备插件，再使用本节的生命周期入口挂载。

一个插件需要回答四个问题：配置长什么样，配置怎样准备，需要哪些服务，以及启动时做什么。`Plugin` 用 `Config` 描述外部配置，用 `Input` 描述准备后的输入；`prepare` 负责转换，`inject` 声明依赖，`apply` 执行初始化。准备和初始化分别返回 `PrepareError`、`ApplyError`，便于定位失败阶段。

`plugin()` 的同步准备阶段通过 `PreparedPlugin::prepare` 读取插件身份、检查名称，执行配置准备与依赖校验，并保存插件声明的配置协议。这一步失败就直接返回错误；其中可捕获的 panic 也会转成准备错误。

框架需要统一管理不同类型的插件，因此把准备结果保存在 `PluginPayload` 中。它保存插件对象、准备后的输入、原始输入、依赖、名称、身份和可选配置转换器。插件对象通过 `Arc<dyn ErasedPlugin>` 保存，输入通过类型擦除后的共享对象保存。

这里的“类型擦除”是把不同插件放进同一种内部容器。调用 `apply` 前，框架仍按原插件的 `P::Input` 还原输入，再返回统一的 `BoxFuture`。插件对象与输入一起封装，可以确保还原时使用正确类型。

##### 挂载实例并交付管理句柄

准备完成后，`Context::spawn` 为插件建立一个可管理的实例，内部路径是 `wait_for_adoption_with`。它分配 `FiberId`，为实例派生上下文和子事件位置，创建状态通知、终止通知及命令通道。随后把 `Fiber` 加入实例登记表，并启动 `Driver`。

实例刚接收时处于 `Loading`，状态版本 `revision` 与配置版本 `config_revision` 都从 1 开始。此时尚未建立具体运行，后续是否执行 `apply` 取决于依赖检查。

挂载过程中，调用方也可能取消等待。句柄尚未交付时，`PendingAdoption` 负责请求这个实例退出，`Driver` 继续清理已经创建的资源。句柄成功交付后，实例由运行时登记表持有。此后释放普通 `FiberHandle` 只表示放下管理句柄，实例会继续运行，直到收到退出请求。

#### 3.1.6.3.1.2 依赖管理

##### 为什么依赖需要持续检查

插件依赖的服务既可能晚一点出现，也可能在运行中退出或被替换。**持续检查依赖，让插件的运行状态始终跟实际可用的能力对应起来。**

**1. 让插件可以先挂载，再等待依赖。** 工具插件依赖存储服务时，可以先把两个插件交给框架。工具暂时缺少服务就进入 `Pending`，服务出现后再开始初始化。调用方不必为了满足依赖，把插件逐个编排成固定启动顺序。

**2. 在服务变化后重新建立有效运行。** 存储提供方退出时，消费者原来使用的能力也随之变化。框架结束受影响的运行；依赖重新满足后，再用新的绑定执行 `apply`，避免继续沿用旧运行的访问入口。

**3. 让等待原因可以被检查。** `Pending` 配合缺失依赖信息，说明插件还在等什么。服务长期没有出现时，调用方可以继续排查提供方、配置和依赖关系。动态依赖管理负责响应变化，具体的等待与成环检查范围见下面的实现。

##### 依赖解析与代次启动

```mermaid
flowchart TD
    P["准备插件：检查配置、名称与依赖声明"] -->|成功| A["建立实例，登记归属并启动生命周期驱动器"]
    P -->|失败| PE["返回准备错误，无新增 Fiber"]
    A --> W["先订阅服务变化，再查找依赖提供方"]
    W --> D{"必需依赖满足？"}
    D -->|否| Pending["Pending：保留订阅等待变化"]
    Pending -->|相关服务变化| W
    D -->|是| G["创建本次运行的资源容器与上下文"]
    G --> Apply["执行 apply，登记待发布能力与清理"]
    Apply --> C{"返回成功且依赖未变？"}
    C -->|成功| Commit["提交服务与 Active 状态，并确认监听归属"]
    C -->|依赖改变| Close["停止当前初始化并清理已取得资源"]
    Close --> W
    C -->|执行或提交失败| Failed["清理本次尝试，记录 Failed"]
```

启动的第一步是找齐依赖。`Driver` 把 `InjectSpec` 中的声明转换成具体服务位置，先订阅这些位置的变化，再读取当前提供方。这个先后顺序可以覆盖“检查完依赖、正准备等待时，服务刚好出现”的情况。

必需服务缺失时，实例进入 `Pending`，等待相关位置变化后重查；缺少可选依赖时允许启动。已经拿到服务的实例也持续观察变化，依赖管理贯穿整个生命周期。

依赖满足后，`begin_candidate` 为这次启动分配 `GenerationId`，创建资源容器 `Generation` 和更新控制器。`Context::new_scope` 记下这次运行实际使用的依赖，交给 `PluginRunContext`，然后执行 `apply`。

初始化期间，`Driver` 同时观察终止请求和服务变化。依赖目标改变时，它取消当前初始化，等初始化停止推进，再清理这次尝试创建的资源；服务通知到来但目标保持不变时，可以继续原初始化。

`apply` 成功返回后，还需要把初始化结果正式发布。`PluginRunContext::commit` 先确认这次运行仍允许登记资源，再取得 `Catalog` 锁，复核依赖，并检查服务和监听是否可以一起发布。通过后，服务和 `Active` 状态在同一次提交中生效。普通 `plugin()` 的监听在登记时已经公开；显式候选装配默认保留的事务监听则在提交时公开。

释放目录锁后，框架才发送服务、状态和监听变化通知。插件在初始化中已经写入外部系统的内容，需要通过自己登记的清理、补偿或恢复逻辑处理。

#### 3.1.6.3.1.3 运行状态与查询

##### 状态机与控制命令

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

`Driver` 一边接收 `Ready`、`Restart`、`Update` 命令，一边观察依赖变化。终止请求使用独立标记和通知，因此可以打断尚未结束的初始化或配置审核。图展示主要状态变化；查询时可能看不到持续很短的中间状态。

调用 `restart` 时，插件实例的 `FiberId` 保持不变，当前运行结束后重新执行 `apply`。服务被替换、发布身份变化或可用性变化，也可能使插件重新运行，已声明的可选依赖同样参与判断。

启动失败后，实例用 `Failed` 保存错误。框架会在显式重启或相关目标变化时再次尝试；当前实现没有定时无限重试机制。

查询接口也有不同用途：`state()` 立即读取当前状态；`wait_state` 等待状态版本变化或实例结束；`ready()` 通过 `settle` 取得当前启动检查结果，并把已记录的启动失败转成错误。

**`ready()` 成功返回时仍可能是 `Pending`，已结束实例也可能返回 `Disposed`。** 业务调用方需要结合 `Active` 和目标服务自身的就绪条件判断能否使用。

#### 3.1.6.3.1.4 配置更新

##### 为什么配置更新提供 Keep 与 Restart

修改配置对运行资源的影响不同。调整一个每次调用都会读取的选项，可以继续当前运行；更换初始化时就打开的文件路径，通常需要重新创建资源。**`Keep` 和 `Restart` 让插件明确表达这次配置变化怎样生效。**

**1. 保留仍然有效的运行。** 插件能在现有资源上处理新配置时，可以接受 `Keep`。框架提交新输入，保留当前运行；通过 `ConfigRef` 读取的代码可以取得最新配置。业务代码需要按自己的使用方式读取或应用新值。

**2. 为需要重建的资源重新初始化。** 配置影响连接、文件或依赖要求时，可以通过重启结束旧运行，再用新输入执行 `apply`。旧运行中创建的普通内存状态会随相应初始化逻辑重建。

两种决策都需要通过配置与依赖检查。`Keep` 仍要求依赖兼容，也需要插件真正支持新值的生效方式；框架不会自动修改业务对象内部的全部状态。跨进程保留的数据，由插件接入的持久化能力处理。

##### 配置审核与提交

配置更新先检查 `PreparedChange` 是否属于当前实例，以及 `config_revision` 是否仍匹配，避免把基于旧配置准备的修改覆盖到新配置上。随后解析候选配置，并执行当前运行登记的更新控制；审核期间依赖发生变化时，还要重新检查。

控制器拒绝更新时保留原配置。批准后，框架递增配置版本并提交新的 `PluginPayload`。`Keep` 表示依赖要求兼容时继续当前运行，已有 `ConfigRef` 可以读到新输入；依赖要求改变时，需要重启。

“配置已经提交”和“新配置下启动成功”有各自结果。提交后启动失败通过 `UpdateError::AfterCommit` 表达；返回 `OutcomeUnknown` 时，调用方需要查询实例的实际配置版本。

#### 3.1.6.3.1.5 插件退出与完成报告

`retire` 适合正常停用：先停止接收新资源和新调用，让已有服务调用及已开始的事件处理完成，再取消后台工作并清理。`dispose` 更早发出取消信号，然后等待实际收尾；已经开始的 `retire` 可以升级为 `dispose`。

两种操作都需要代码配合异步调度。持续占用线程、不交还执行权的原生代码，需要宿主的执行环境另行处理。

当前运行和实例级资源都清理完后，`Driver` 释放插件载荷，从 `Registry` 移除实例，发布 `Disposed`，并形成 `DisposeReport`。某一项清理失败会写入 `cleanup_failures`，其余已登记清理继续执行。

`Disposed` 表示框架管理的退出流程已经走完。报告中的外部资源关闭错误，仍需要资源所属插件处理。

普通配置更新调用 `fiber.update::<MyPlugin>(config).await`。调用时先校验原始配置并捕获当前配置修订，随后立即提交到同一个更新命令队列；丢弃返回的等待不撤销已经开始的更新。`ConfigUpdateError` 分别保留准备错误与提交错误，`UpdateOutcome` 继续区分已提交和被控制回调否决。

需要先审查候选、延后提交或对比并发修订时，使用 `prepare_update` 与 `update_prepared`。候选仍绑定原 Fiber 和准备时修订，其他更新提交后会报冲突。LiveLoader 同样提供直接接收 key、修订和原始配置的 `update`，以及显式候选的 `update_prepared`；尚未进入加载器命令队列的等待被取消时，不会提交。加载条目的管理方式见 [3.6.1 官方加载器](#316361-官方加载器loader)。

插件需要原始配置解析、公开投影和 schema 元数据时，在 `Plugin::config_protocol` 返回 `ConfigProtocol`。普通 `plugin()` 安装和后续更新都会保留这份声明。框架不要求所有插件的配置都实现 Clone、Send 或 Serialize；投影仍必须保留准备后输入的 Arc 身份。Loader 从外部模块描述补充协议时，仍可显式覆盖已准备候选。

#### 3.1.6.3.1.6 子插件

##### 挂载、单独重启与级联清理的最小例子

这个例子定义一个父插件和一个子插件，使用 `FunctionPlugin` 表示函数形式的插件，`()` 表示空配置。父级通过 `plugin` 挂载子插件，并通过返回的句柄单独重启它；调用方最后只结束父插件，观察两级清理顺序。

完整文件：[design_child_plugins.rs](../crates/cordis/cordis-rs/examples/design_child_plugins.rs)。在仓库根执行 `cargo run --locked -p cordis-rs --example design_child_plugins`。

```rust
use cordis_rs::{FiberState, PluginRunContext, Runtime, sdk::FunctionPlugin}; // 引入插件与生命周期入口
use std::{io, sync::Arc}; // 示例使用空配置和统一错误类型

#[tokio::main(flavor = "current_thread")] // 为 Cordis 提供正在运行的异步执行环境
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let runtime = Runtime::new(tokio::runtime::Handle::current()); // 创建一套插件运行域
    let child = FunctionPlugin::new(
        "example.child",
        |ctx: PluginRunContext, _: Arc<()>| async move {
            println!("child started"); // 每次子插件 apply 都会打印一次
            ctx.defer_sync("child cleanup", || {
                println!("child cleanup"); // 重启或父级退出时执行
                Ok::<(), io::Error>(())
            })
            .map_err(io::Error::other)?; // 为这次子插件运行登记清理
            Ok::<(), io::Error>(())
        },
    );
    let parent = FunctionPlugin::new(
        "example.parent",
        move |ctx: PluginRunContext, _: Arc<()>| {
            let child = child.clone(); // 每次父级运行都可以使用这份子插件定义
            async move {
                println!("parent started"); // 本例中父插件只启动一次
                ctx.defer_sync("parent cleanup", || {
                    println!("parent cleanup"); // 子插件退出后才执行
                    Ok::<(), io::Error>(())
                })
                .map_err(io::Error::other)?; // 登记父插件自己的清理动作
                let child = ctx.plugin(child, ()).await.map_err(io::Error::other)?; // 校验配置、启动子插件并登记父级清理
                let first = child.ready().await.map_err(io::Error::other)?; // 检查子插件本次启动结果
                assert_eq!(first.state, FiberState::Active); // 本例没有缺失依赖
                let next = child.restart().await.map_err(io::Error::other)?; // 只重启这个子实例
                assert_eq!(next.state, FiberState::Active); // 确认新运行已经启动
                assert_eq!(first.fiber_id, next.fiber_id); // 重启保留子实例身份与父级归属
                assert_ne!(first.generation_id, next.generation_id); // 子插件换了一次运行
                Ok::<(), io::Error>(())
            }
        },
    );
    let parent = runtime.context().plugin(parent, ()).await?; // 宿主只挂载父插件
    let startup = parent.ready().await; // 保存启动结果，随后统一等待退出
    let closed = parent.retire().await; // 结束父级，并等待仍归它管理的子插件退出
    assert_eq!(startup?.state, FiberState::Active); // 本例父级应当启动成功
    let report = closed?; // 取得父级及其受管资源的退出报告
    assert_eq!(report.final_snapshot.state, FiberState::Disposed); // 确认父级退出流程结束
    assert!(report.cleanup_failures.is_empty()); // 检查级联清理是否报告错误
    assert!(runtime.snapshot().fibers.is_empty()); // 父、子实例均已从登记表移除
    Ok(())
}
```

预期输出：

```text
parent started
child started
child cleanup
child started
child cleanup
parent cleanup
```

父插件只打印一次启动。第一次子插件清理来自 `restart`，第二次来自父级 `retire`；父级自己的清理在子插件结束后执行。示例还检查子实例身份保持不变、运行代次改变，以及最终登记表已清空。

例子在父级初始化期间重启已挂载的子实例。管理逻辑在其他时机持有同一个 `FiberHandle`，也可以请求重启；父级清理关系继续保留。例中没有外部依赖，实际插件仍需按状态和服务条件检查启动结果。

##### 为什么需要子插件

一个插件内部也可能包含多个需要独立管理的模块。例如，父插件根据配置创建若干处理器，每个处理器都有自己的依赖、服务和资源。**子插件把“功能拆分”和“由谁负责收尾”连接起来：模块可以单独运行，清理责任仍由父级统一管理。**

**1. 让子模块跟随父级运行结束。** 通过 `PluginRunContext::mount` 挂载的子插件，会把清理关系登记到父插件这次运行中。父级正常退出、重启，或初始化失败进入回收时，框架会结束它仍然拥有的子插件，并等待对应退出流程完成。这样，父插件无需在每条失败和取消路径里逐项补写子模块回收逻辑。

这里的 `retire` 让已有工作按正常退出规则收尾，`dispose` 更早请求取消并等待清理。子插件是进程内的插件实例，退出流程需要执行器继续运行；进程终止时无法依靠这套流程继续执行清理。

**2. 让子模块拥有独立的管理入口。** 每个子插件都有自己的 `FiberId`、配置、依赖和状态。父插件可以按需挂载处理器，也可以通过句柄请求其中一个重启。依赖这个子插件服务的其他实例，仍会按照服务变化规则响应；子模块替换的影响范围需要结合实际依赖判断。

`restart` 保留当前实例及其父级清理关系。`replace_instance` 会创建新的后继实例，父级需要显式维护后继的归属。具体执行顺序见下一节。

**3. 让清理责任只有一个明确的归属。** `OwnershipTree` 检查同一子实例只能登记一个父级归属，并禁止父子关系成环。需要把运行中的子插件交给其他管理者时，使用 `mount_transferable` 取得 `OwnedPlugin`，再通过 `DetachedPlugin` 显式移交。传递普通管理句柄不会改变清理责任。

**适用场景：** 内部模块需要独立配置、依赖、服务或重启时，使用子插件；只需要运行一段随父级结束的异步工作时，使用 `spawn_task`；只需要把若干资源一起释放时，使用 `ResourceGroup`。三者按需要组合。

##### 子插件与后继实例的归属

子插件跟随父插件退出，需要先建立清理关系。`PluginRunContext::mount` 创建子实例，并在交付句柄前用 `register_owned_child` 把子实例及关闭动作登记到父运行。父级退出时，会请求对应子实例 `retire` 或 `dispose`，并等待结束。

`OwnershipTree` 保存这份归属关系。需要移动子插件时，使用 `OwnedPlugin`、`DetachedPlugin` 显式移交；框架检查双方处于同一运行域、每个子实例只有一个归属，并避免父子关系成环。

`replace_instance` 用后继实例替换当前实例：先等待旧实例清理并移出登记表，再通过保存的父 `Context` 创建后继。后继取得新的 `FiberId`，原父级的清理登记仍指向旧实例。

因此，父插件管理子插件替换时，需要用 `plugin` 或自己的管理控制器维护后继的实际归属。只需要重新执行同一个实例时，`restart` 会保留原有清理关系。

##### 常见问题：子插件能否整体替换？

**可以整体替换，父级需要显式维护后继实例的清理归属。** 子插件本身拥有完整生命周期，选择操作时先看是否需要更换实例：

- **原地重启 `restart`：** 使用当前实例已提交的插件定义与配置重新初始化，保留 `FiberId`，创建新的运行代次。原有父级清理关系继续有效，适合重新执行当前初始化逻辑。
- **整体替换：** 结束旧实例，再接收新的插件定义或配置，后继取得新的 `FiberId`。`replace_instance` 通过保存的父 `Context` 接收后继，旧清理登记仍指向原实例；需要父级继续管理后继时，通过当前有效的 `PluginRunContext::plugin` 重新登记；需要在停止旧实例前预验证时，显式准备候选再用 `mount` 提交。

父插件管理一个子模块的整体替换时，可以按以下顺序处理：

1. **准备候选定义与配置。** 调用 `PreparedPlugin::prepare(new_plugin, new_config)`；准备失败时，旧实例保持原运行。
2. **结束旧子插件。** 调用 `old_child.retire().await`，或按取消要求使用 `dispose`，等待报告并检查 `cleanup_failures`。
3. **通过父级重新挂载。** 调用 `owner.mount(prepared).await`，让后继登记到父级当前运行的资源与归属记录中，再检查启动状态和目标服务是否可用。
4. **保存后继句柄。** 后续查询、重启和再次替换使用 `new_child`。同一子模块的替换请求由父级串行处理，避免针对同一个旧句柄并发创建多个后继。

这条路径允许更换插件定义或配置，同时让父级退出继续覆盖成功挂载的后继。停用旧实例到新实例可用之间存在服务空档；新实例失败后，恢复或重试由父级策略处理。只需要切换单项服务的路由并保留在途调用时，可参考[服务实现切换](#316335-服务实现切换)。

保存的 `PluginRunContext` 只属于父级的那次运行。父级退出或重启后，旧入口会失效；替换应由当前有效运行的管理逻辑执行。`mount` 完成后，后继仍可能因缺少依赖处于 `Pending`，业务入口需要按实际状态继续等待或处理失败。

##### 子插件整体替换的最小例子

完整文件：[design_child_replacement.rs](../crates/cordis/cordis-rs/examples/design_child_replacement.rs)。在仓库根执行 `cargo run --locked -p cordis-rs --example design_child_replacement`。

下面是完整文件中的替换函数。`owner` 是父插件保存的当前运行上下文，`old_child` 是之前通过它挂载的句柄；`child_plugin` 在完整文件中创建指定版本的演示插件，`DemoResult<T>` 是示例使用的错误结果别名。函数返回新的管理句柄。

```rust
async fn replace_child(
    owner: &PluginRunContext, // 父插件当前运行的有效上下文
    old_child: &FiberHandle,  // 此前通过 owner.plugin 挂载的旧实例
) -> DemoResult<FiberHandle> {
    let prepared = PreparedPlugin::prepare(child_plugin("child-v2"), ())?; // 先准备新定义，失败时旧实例继续运行
    let old_id = old_child.id(); // 记住旧实例身份
    let stopped = old_child.retire().await?; // 等待旧实例清理并移出登记表
    if !stopped.cleanup_failures.is_empty() {
        return Err(io::Error::other("old child cleanup failed").into()); // 本例在清理失败时停止替换
    }
    let new_child = owner.mount(prepared).await?; // 重新登记到父级当前运行的清理范围
    let state = new_child.ready().await?; // 检查新实例的启动结果
    assert_eq!(state.state, FiberState::Active); // 本例无外部依赖，预期立即可用
    assert_ne!(old_id, new_child.id()); // 整体替换创建新的 FiberId
    assert_eq!(old_child.state().state, FiberState::Disposed); // 旧实例已经结束
    Ok(new_child) // 返回后继句柄，供后续查询或管理
}
```

本例在父级已经 `Active` 后执行替换。`OnceLock` 仅用于把父级上下文和旧句柄交给演示入口，业务插件可以用自己的管理状态保存它们。例子验证父级运行代次保持不变，并在最后只调用父级 `retire`，观察后继的级联清理。

预期输出：

```text
parent started
child-v1 started
child-v1 cleanup
child-v2 started
child-v2 cleanup
parent cleanup
```

旧实例的清理发生在新实例启动前；后继清理发生在父级自身清理前。本例遇到旧清理错误就停止替换，后继没有外部依赖，因此检查它进入 `Active`；实际使用中按自己的依赖和失败策略处理。

Plugin 的实现入口：[plugin.rs](../crates/cordis/cordis-rs/src/plugin.rs)、[handle.rs](../crates/cordis/cordis-rs/src/lifecycle/handle.rs)、[driver.rs](../crates/cordis/cordis-rs/src/lifecycle/driver.rs)、[owned/transfer.rs](../crates/cordis/cordis-rs/src/resources/owned/transfer.rs)。配置装配与原生代码加载集中在 [3.6.1 官方加载器](#316361-官方加载器loader)。

### 3.1.6.3.2 Context：调用入口与访问范围

#### 3.1.6.3.2.1 上下文与派生视图

```rust
let runtime = Runtime::new(tokio::runtime::Handle::current()); // 宿主传入共享异步执行器
let root = runtime.context(); // 取得默认服务位置和事件空间的根入口
let session = root.with_event_namespace(root.new_event_namespace())?; // 派生一个独立事件空间的入口
```

`Context` 可以理解为访问插件系统时随身携带的“工作环境”：它记住连接哪份运行域、从哪里找服务、在哪个事件空间发消息，以及附带哪些信息。内部保存 `Arc<RuntimeInner>`，并关联服务视图、事件位置、路由、扩展值和可选的运行访问记录。

`clone()` 继续使用原视图身份和共享状态。派生操作则保留运行域，调整指定字段，并创建新的 `ContextView` 身份，方便追踪这个上下文从哪里来。

`ContextView` 保存视图编号、父视图、所属实例、基础 URL 和深度。这些信息用于追踪来源；能否继续使用服务或登记资源，还要检查对应运行是否有效。

附加数据通过 `extend` 按 Rust 类型保存。底层扩展表使用 `Arc<HashMap>` 共享，修改时通过 `Arc::make_mut` 按需复制，因此为派生上下文增加值后，原视图仍保留原来的集合。

#### 3.1.6.3.2.2 服务位置选择

同一个服务类型可以放在不同位置。`ServiceView` 记住各类型当前使用哪个 `Realm`，以及调用需要的拦截配置。普通隔离调用 `isolate::<S>()`，一次创建并选择位置。多个派生视图需要共享指定位置时，显式取得 Realm 再调用 `with_realm`；框架检查运行域和服务类型，其他服务维持原选择。

解析依赖时，优先使用 `InjectSpec` 明确指定的位置；未指定时，使用上下文里的选择。最终的 `BoundDependency` 记录这次依赖对应的具体位置。

#### 3.1.6.3.2.3 事件空间与路由

事件需要分别选择“哪份事件空间”和“这个空间里的哪个位置”。`EventNamespace` 用运行域编号和空间编号区分空间；`EventScope` 用带父指针的节点描述位置；`EventRouting` 决定一次派发要覆盖哪些位置。

创建命名空间或子位置仍使用原运行域。把其他运行域的标识传给 `with_event_scope`、`with_event_namespace` 会被拒绝，避免引用错目录。具体选择方法见事件章节。

#### 3.1.6.3.2.4 运行访问与弱引用

`PluginRunContext` 用于插件的一次具体运行。除普通 `Context` 外，它还持有这次运行的资源容器、待发布能力和更新控制。内部 `RunAccess` 记住这次运行的依赖绑定，并通过弱引用关联资源。

因此，保存或克隆这份入口，也只能使用它原本所属运行的权限。旧运行关闭后，旧入口无法继续登记资源。

目录和监听需要记录创建它们的上下文，但直接强引用上下文容易绕回运行域本身。`WeakContext` 用弱引用保存来源，避免这种循环持有。恢复时如果发现原 `RunAccess` 已失效，就返回 `None`，让过期插件入口保持失效。

#### 3.1.6.3.2.5 克隆与根入口

需要保留当前服务位置和事件范围时，使用 `clone()`。需要回到同一运行域的默认根入口时，使用 `root()`，局部覆盖会被移除。

这些上下文和位置用于组织同一进程中的协作。对不可信代码的权限控制及隔离，需要由宿主的执行环境提供。

实现入口：[context.rs](../crates/cordis/cordis-rs/src/context.rs)、[context/view.rs](../crates/cordis/cordis-rs/src/context/view.rs)、[context/weak.rs](../crates/cordis/cordis-rs/src/context/weak.rs)、[service/view.rs](../crates/cordis/cordis-rs/src/service/view.rs)、[resources.rs](../crates/cordis/cordis-rs/src/resources.rs)。

### 3.1.6.3.3 Service：服务怎样发布、查找和调用

#### 3.1.6.3.3.1 服务定义与发布

```rust
ctx.provide(Arc::new(NoteStore::default())).map_err(io::Error::other)?; // 提供方登记本轮服务候选
let notes = ctx.get::<NoteStore>()?; // 消费者解析已声明的类型化服务
notes.call(|store, _caller| store.add("review src/main.rs".into()))?; // 调用期间保留提供方资源
```

假设存储插件提供 `NoteStore`，工具插件声明依赖后，通过 `get` 取得它，再用 `call` 执行存储方法。这几行分别写在提供方与消费者的 `apply` 中，完整代码见[常用原语示例](../crates/cordis/cordis-rs/examples/design_plugin_primitives.rs)。

`Service` 用 `NAME` 声明名称，用目录分类说明能力种类；具体业务方法写在 Rust 类型上。框架用 `Declaration` 记下名称、`TypeId`、Rust 类型名和 `ServiceKind`，值则通过 `Arc<dyn Any + Send + Sync>` 统一保存，取用时再核对类型。

##### 服务位置、发布批次与就绪

找到一项服务需要名称和位置，内部用 `ServiceKey` 表示。`ServiceStore` 保存类型声明、已公开服务、待发布服务，以及哪些插件在等待或使用这些位置。

同一位置的服务可能被重新安装，因此还要区分“具体哪一次发布”。`Publication` 用 `occurrence` 标识这次发布，记下提供方、值、可用性及其版本，并记录谁正在依赖或调用它。这样，旧调用可以继续对应旧发布，新调用可以找到新发布。

调用 `provide` 时，服务先成为待发布项，并登记退出时的撤回动作。可用性检查在内部锁外执行；资源登记则需要确认这次运行仍然开放。初始化中的插件可以按本次启动允许的方式读取自己的候选服务，其他插件的依赖从已公开目录解析。

共同发布前，框架检查名称是否有效、名称和类型是否匹配、位置是否重复，以及是否形成运行依赖环。所有检查通过后才更新目录，避免只发布这次初始化的一部分能力。

“已登记服务”还需要结合值和可用性检查，才能判断消费者能否使用。`provide_optional` 允许登记空值；`provide_for` 可以根据不同消费者的 `Context` 分别判断。检查发生 panic 时，对应消费者的依赖视为不满足。

可用条件改变后，提供方调用 `refresh` 触发重新检查。如果检查证据和实际目标保持不变，消费者可以继续当前运行。

#### 3.1.6.3.3.2 依赖绑定与变化通知

##### 依赖解析与撤回传播

```mermaid
sequenceDiagram
    participant Provider as 提供方运行上下文
    participant Catalog as 服务目录
    participant Watch as 依赖变化通知
    participant Driver as 消费者生命周期驱动器
    Provider->>Catalog: 登记候选并完成 apply
    Provider->>Catalog: 复核后公开 Publication
    Catalog-->>Provider: 返回需要通知的准确位置
    Provider->>Watch: 在目录锁外通知变更
    Watch-->>Driver: 唤醒订阅该位置的实例
    Driver->>Catalog: 重新检查发布身份与可用性
    Driver->>Driver: 启动、保留当前运行或结束旧运行
```

存储服务变化时，框架只通知关心这个位置的插件。`DependencyIndex` 按 `ServiceKey` 保存弱订阅，通过 `watch` 唤醒相关 `Driver`，由它重新检查依赖。

检查期间服务可能再次变化。因此，解析先读取目标快照，在锁外执行提供方和消费者检查，提交前再比较发布身份、版本与判断结果。只有结果仍对应当前服务时，才能用于这次启动。

服务发布还要防止相互依赖资源导致退出卡住。框架根据运行之间的依赖建立图，检查新增关系能否绕回自身；发现自环或闭环时返回 `DependencyCycle`。能够对应到提供方的已声明可选依赖也参加检查。

如果两个插件尚未执行 `apply`，也没有产生候选服务，缺少必需依赖的实例仍会停在 `Pending`。理解这类启动等待时，需要结合缺失依赖和实际提供方分析，检查范围取决于框架已经取得的依赖信息。

#### 3.1.6.3.3.3 服务调用与资源租约

##### 为什么调用服务时需要租约

服务返回一个 Rust 对象后，提供方仍可能退出。此时对象的 `Arc` 还在，背后的文件、连接或任务却可能已经进入关闭流程。**服务租约让“调用还在使用资源”成为框架能检查和等待的事实。**

**1. 给已经开始的调用留出完成时间。** 调用服务时，框架保留这次发布对应的资源；提供方退出时停止接受新调用，并等待相关保留释放。消费者可以按调用规则完成手头工作，提供方也有明确的关闭条件。

**2. 让较长的使用过程显式表达寿命。** `call`、`call_async` 管理单次受保护调用；需要在更长范围内保留服务时，取得 `ServiceLease`，用完后释放。租约一直被持有时，对应资源的退出也会继续等待，因此使用方需要明确释放时机。

适合使用租约的场景包括异步服务调用，以及服务切换期间仍需要完成的旧调用。业务对象自身的数据并发，继续由具体服务实现负责。

##### 服务引用、调用与租约

插件调用 `get` 时，先查看这次运行捕获的 `ServiceBindings`，确认依赖已经声明，并找到绑定的具体发布。宿主入口则从当前目录查找。取得的 `ServiceRef` 记住服务值、发布记录、调用方和提供方。

每次 `call` 或 `call_async` 都会再检查调用权限，并在执行期间保留提供方资源。调用结束后释放这份保留，让正在等待退出的提供方继续收尾。

`ServiceRef` 保存取得引用时的值。如果发布控制后来替换了 `ServiceCell` 中的值，新读取可以取得新值，已拿到的引用仍指向原来的 `Arc`。它的调用保护继续对应原发布记录。对象内部字段怎样并发修改，由具体服务实现约定。

有时调用方需要把服务保留得更久，此时使用 `ServiceLease`。可以把它理解为一张“使用期间请保留资源”的凭据，内部由 `LeaseGuard` 绑定到具体发布的 `occurrence`。克隆租约会共享这份保留，最后一份释放后才通知退出等待者。

这个区别对文件和连接尤其重要：普通 `Arc` 让 Rust 对象继续存在；对象关联的文件、连接和后台任务能否继续使用，还需要实际租约及提供方关闭流程配合。

```mermaid
sequenceDiagram
    participant Consumer as 消费者
    participant Ref as 服务引用
    participant Pub as 发布读者记录
    participant Impl as 业务服务
    Consumer->>Ref: call / call_async
    Ref->>Ref: 检查调用方代次
    Ref->>Pub: 保留这次发布对应的资源
    Pub-->>Ref: 租约或关闭错误
    Ref->>Impl: 携带调用方信息执行业务方法
    Impl-->>Ref: 结果
    Ref->>Pub: 释放调用保留
    Ref-->>Consumer: 返回结果
```

#### 3.1.6.3.3.4 服务读写控制与调用追踪

服务读取和写入还可以经过内部控制链。插件视图的读取经过 `internal/get`，发布值写入经过 `internal/set`；它们使用事件系统的同步处理链。没有 `RunAccess` 的宿主根读取直接查目录。

控制链用 `ServiceRead` 传递受生命周期保护的引用，并在还原对象时检查 Rust 类型。`ServiceNext` 表示继续执行剩余控制回调，可以保存后再调用；再次执行时仍检查原调用方和原发布是否有效，已结束的访问权限保持失效。

控制回调可以包装默认读写操作、替换结果，或提前拒绝写入。为避免控制链调用自身，框架按运行域、服务类型和读写方向检查递归。正常继续默认操作时，会保留 `Missing`、`Undeclared` 等原始错误分类，调用方可以据此处理。

服务调用还有三项配套：拦截配置按顺序保存在服务视图和依赖声明中，并合并到类型化配置；`ServiceExtension` 包装 `InvocableService` 调用，同时保留基础服务引用和调用方；`Traceable` 保存定义来源及调用来源。追踪信息只覆盖明确接入的对象和调用路径。

#### 3.1.6.3.3.5 服务实现切换

##### 为什么需要服务实现切换

同一项能力可能需要更换实现，而调用它的插件希望继续使用稳定入口。**`ServiceSlot` 把准备新提供方、切换后续调用和结束旧提供方，组织成一套明确流程。**

**1. 先确认新实现可用。** 候选提供方先在独立位置启动，进入 `Active` 并提供目标服务后，才允许更新路由。候选失败时，当前路由继续使用原提供方。

**2. 把新调用与旧调用的寿命接起来。** 路由切换后，通过槽位取得的新租约指向新发布，已有租约仍保留旧发布资源。旧调用结束后，框架再回收旧提供方，调用方无需自己维护两套发布及清理状态。

这项能力适合单项服务的运行中启用、停用和实现更换。它管理服务路由与资源寿命；内存状态迁移、多服务一起切换或持久数据转换，需要上层协议另行组织。

##### 服务撤回与实现切换

提供方退出时，先从公开位置撤回服务，停止接受新的租约，并通知依赖它的插件。已建立的依赖和调用各自完成收尾。提供方用读者记录区分依赖保留与调用租约，等消费者清理、租约释放后，再完成自己的退出。

需要把一项服务换成新实现时，可以使用 `ServiceSlot`。它先在独立 `Realm` 启动候选提供方，检查目标服务可用后再更新路由版本。候选失败时保留当前路由。

切换之后，新调用使用新发布，已有租约仍引用旧发布；这些调用结束后，旧提供方才能回收。`Fiber` 管理两边实例，租约保护调用期间的资源。涉及多项服务或持久数据一起切换时，由上层协议组织。

实现入口：[service.rs](../crates/cordis/cordis-rs/src/service.rs)、[store.rs](../crates/cordis/cordis-rs/src/service/store.rs)、[bindings.rs](../crates/cordis/cordis-rs/src/service/bindings.rs)、[call.rs](../crates/cordis/cordis-rs/src/service/call.rs)、[control.rs](../crates/cordis/cordis-rs/src/service/control.rs)、[hot_swap.rs](../crates/cordis/cordis-rs/src/sdk/hot_swap.rs)。

### 3.1.6.3.4 Event：监听登记、范围选择与事件派发

#### 3.1.6.3.4.1 事件定义与监听登记

```rust
ctx.on::<ToolFinished>(Listener::observer_sync(|_, tool| { // 在当前运行登记处理者
    println!("finished: {tool}"); // 接收类型化事件参数
    Ok(())
}))?;
ctx.parallel::<ToolFinished>("write_file".into()).await?; // 等待所选处理者全部完成
```

事件用于让多个处理者参与同一次交互。示例中，插件先登记 `ToolFinished` 处理函数，再发送工具完成通知，`parallel` 等待这次选择的处理者全部结束。完整定义见[常用原语示例](../crates/cordis/cordis-rs/examples/design_plugin_primitives.rs)。

`Event` 固定名称 `NAME`、参数 `Args` 和返回类型 `Output`。参数需要可克隆且满足 `Send/Sync`，返回值满足 `Send/Sync`。处理者可以观察、回答、修改参数，或包住后续处理链；既支持同步，也支持异步。内部通过 `RawListener` 把不同事件的回调统一保存在目录中。

##### 类型登记、索引与候选可见性

每个运行域都有自己的 `EventStore`，保存事件总线的目录。`names` 记录事件名称对应哪个 Rust 类型；普通监听和类型化检查按 `(NAME, namespace)` 查找，每项登记再按编号保持顺序。针对所有事件的派发检查、针对监听注册的检查，则各有独立索引。

事件名称在第一次登记时与类型关联。空名称或全空白名称会被拒绝；同一运行域中，另一个 Rust 事件类型使用相同名称会产生冲突，即使它使用不同命名空间。相同事件类型可以有多个监听。

名称按完整字符串比较，大小写和分隔符都按原值处理。最后一个监听撤回后，名称与类型的对应记录仍保留到运行域结束，避免后续把同名事件解释成另一种类型。

`on` 和 `once` 先经过监听登记检查，再确认资源范围仍开放，然后创建 `ListenerOccurrence`、清理动作和 `EffectHandle`。普通 `plugin()` 安装在调用 `apply` 前启用事件发布，因此初始化期间登记的监听立即可见，对齐 TS Cordis；这由框架负责，插件作者无需调用协调接口。

显式 `PreparedPlugin + spawn/mount` 的候选安装保留初始化提交时统一发布的事务能力。此类高级宿主可用 `publish_events` 提前发布后续监听。服务仍沿用原提交规则，初始化失败或取消时，对应插件的监听都会被撤回。

登记检查可以拒绝监听、调整选项，或替换成相同类型的回调。派发检查可以校验参数，也可以在保持类型的前提下改写参数。通用检查使用自己的内部角色，因此不会占用用户事件的名称记录。

这些检查和回调都在内部锁外执行。重新取得登记或调用资格时，框架会再检查有效性和递归情况。

#### 3.1.6.3.4.2 命名空间与范围路由

##### 为什么事件需要命名空间和范围

事件名说明发生了什么，还需要决定让谁收到。同一个 `ToolFinished` 事件可能用于多个会话，也可能需要在一个模块及其子模块间传播。**命名空间管理相互独立的事件空间，范围路由管理同一空间里的传播方向。**

**1. 把相互独立的接收者分开。** 每个会话使用自己的 `EventNamespace` 后，发送方与监听都在对应空间内工作。同一个事件类型可以在多个会话复用，发送时直接使用该会话上下文，减少依靠每个处理者检查会话编号的遗漏。

**2. 在共享空间中按模块关系传播。** 需要通知一个模块和它的后代时，使用 `Subtree`；需要从某个位置向父级寻找处理者时，使用 `TargetAndAncestors`。父子位置只决定参与者，监听执行顺序仍由优先级和登记选项决定。

只允许单个会话收到时，优先使用独立命名空间。使用范围路由时，要把当前空间的 `global` 监听也计入接收者。下面列出四种路由的实际选择规则和最小例子。

##### 命名空间、事件范围与监听顺序

**命名空间决定在哪份事件目录里找，事件范围决定在这份目录里选哪些位置。** 可以把命名空间理解为各自独立的房间，把 `Scope` 理解为一个房间内的父子位置树。

`EventScope` 节点记住父节点和所属运行域，比较时使用节点身份。`Subtree` 从目标向下选择后代，`TargetAndAncestors` 从目标向上选择祖先。它们都在当前命名空间内工作。

| 路由 | 会选择哪些监听 |
|---|---|
| `Broadcast` | 当前命名空间的全部可用监听，覆盖其中各事件位置 |
| `GlobalOnly` | 当前命名空间中标记为 `global` 的监听 |
| `Subtree(target)` | 目标位置及其后代，再加当前命名空间的 `global` 监听 |
| `TargetAndAncestors(target)` | 目标位置及其祖先，再加当前命名空间的 `global` 监听 |

选出监听后，先按优先级从高到低排序。同优先级中，`prepend` 监听排在普通监听前；多个 `prepend` 按后登记的先执行，普通监听按先登记的先执行。父子位置只参与选择，执行顺序继续遵守这些排序规则。

`event_listeners` 用于查看已公开的监听信息，查询本身不会执行回调，也不会消耗 `once`。

```rust
let session = root.with_event_namespace(root.new_event_namespace())?; // 一个会话使用独立事件空间
session.emit::<ToolFinished>("read_file".into())?; // 普通派发留在该会话空间
let branch = root.with_child_event_scope(); // 在共享空间创建局部事件位置
let down = root.with_event_routing(EventRouting::Subtree(branch.event_scope().clone())); // 选择该位置及后代
down.parallel::<ToolFinished>("read_file".into()).await?; // 同空间 global 监听也可参与
```

如果要求“这次事件只发到一个会话”，优先为这个会话创建独立 `EventNamespace`，并让该会话的监听和发送方使用它。即使采用默认广播，也只会选择这个空间里的监听。完整代码见[单会话示例](../crates/cordis/cordis-rs/examples/design_session_events.rs)。

需要在共享空间里向下通知子模块，或向上寻找处理者时，再选择 `Subtree`、`TargetAndAncestors`。要留意：当前命名空间的 `global` 监听也会参加，所以范围路由与独立会话空间各有用途。具体行为见[事件路由示例](../crates/cordis/cordis-rs/examples/design_event_routing.rs)。事件位置与资源归属分别维护，创建子位置后，子插件清理仍需要单独登记。

#### 3.1.6.3.4.3 派发与一次性监听

##### 一次派发怎样选择并执行监听

```mermaid
flowchart LR
    Request["类型、参数、路由和模式"] --> Checks["派发检查与参数校验"]
    Checks --> Select["从 EventStore 选取并排序"]
    Select --> Bind["固定本次参数并保留所需回调"]
    Bind --> Claim["检查是否允许开始执行回调"]
    Claim --> Invoke["执行监听并处理结果"]
    Checks -->|拒绝| Error["返回分类错误"]
    Claim -->|once 已消费或入口关闭| Skip["按快照规则跳过，或完成已开始的工作"]
```

普通派发先走内部预检查：执行检查、选出监听、排好顺序，再由 `Dispatch::bind` 记下这次参数并保留所需回调。后续执行沿用这个结果，避免再次查找替代监听或重复执行检查。

目录查询与已绑定工作也要区分。`EventDispatch` 表示可以继续筛选的监听选择；`Dispatch` 进一步保存了这次准备执行的工作。因此，两种快照在何时取得调用资格、怎样影响退出方面有各自规则。

`ListenerOccurrence` 记录一项监听是否关闭、`once` 是否已领取，以及还有多少调用未结束。查看或过滤监听时不会消耗 `once`；真正开始执行时才领取资格。多个派发快照同时选中同一个 `once`，最终也只有一个能开始执行。

已绑定的派发快照可能让所属插件继续保留资源。取得后应及时执行或释放；如果一直持有快照，同时等待这个插件退出，就可能形成相互等待。

#### 3.1.6.3.4.4 派发模式与处理链

##### 五种派发模式

| 入口 | 怎样执行 | 返回时能确认什么 |
|---|---|---|
| `emit` | 返回前先推进同步回调和异步监听的起始部分，挂起后继续调度 | 异步处理可能还在运行；后续错误通过派发和观察路径报告 |
| `parallel` | 启动选中的通知处理，等待全部结束并汇总错误 | 本次选中的工作已经结束，处理者之间的完成顺序可能不同 |
| `serial` | 按顺序询问处理者，用 `BailValue` 判断是否得到有效回答 | 返回第一个有效回答；全部表示继续时，返回 `None` |
| `bail` | 同步推进到有效回答或需要交付的异步结果，返回 `BailResult` | 调用方可以继续等待结果；后续监听是否执行按该模式规则判断 |
| `waterfall` | 把参数映射与 `around` 处理者串成一条链 | 得到处理链结果；处理者可以改输入、改输出或提前结束 |

回答是否有效由 `BailValue` 的类型规则决定。`false`、`()`、`None` 等可以表示“继续询问”，数值 `0`、空字符串和 `NaN` 仍算一个回答。

`around` 处理者通过 `next` 调用剩余处理链。多个 `next` 调用共享剩余游标，处理链终端可能再次被调用，业务代码需要明确允许执行多少次。

监听调用拦截使用 `ListenerCall` 和 `ListenerResult` 包装同步结果、异步结果及处理链，保留参数类型、调用上下文和执行节点。调用范围结束后，过期续链会被拒绝。

失败通过 `CallbackError`、`CallbackFailure` 和 `DispatchError` 返回，并保留具体登记身份及错误来源。指定的 panic 捕获边界会把可捕获失败转成相应结果。

事件总线负责进程内的处理者选择、执行和生命周期协调。需要持久消息、重放游标或跨进程队列时，由相应模块提供。

服务依赖变化使用按服务位置建立的订阅通道。业务事件、内部状态通知和 `ObservationHub` 各有自己的使用和完成规则，接入时按对应规则判断结果。

实现入口：[event.rs](../crates/cordis/cordis-rs/src/event.rs)、[store.rs](../crates/cordis/cordis-rs/src/event/store.rs)、[context/events.rs](../crates/cordis/cordis-rs/src/context/events.rs)、[snapshot.rs](../crates/cordis/cordis-rs/src/event/snapshot.rs)、[dispatch.rs](../crates/cordis/cordis-rs/src/event/dispatch.rs)、[interceptor.rs](../crates/cordis/cordis-rs/src/event/interceptor.rs)。

### 3.1.6.3.5 Effect：资源怎样登记和清理

#### 3.1.6.3.5.1 资源登记与关闭

```rust
ctx.effect_named("owned resource", move |_ctx| { // 初始化与清理共用一个资源所有者
    live.fetch_add(1, Ordering::SeqCst); // 演示本轮创建资源
    Ok::<_, io::Error>(move || async move { // 交出异步关闭动作
        live.fetch_sub(1, Ordering::SeqCst); // 关闭时释放演示资源
        Ok::<(), io::Error>(())
    })
}).map_err(io::Error::other)?; // 初始化或登记失败交给本次启动处理
```

创建资源时就登记“退出时怎样释放”，是 `Effect` 的主要作用。上面用计数变化演示取得和释放资源，完整代码见[常用原语示例](../crates/cordis/cordis-rs/examples/design_plugin_primitives.rs)。`effect`、`effect_named`、`effect_async` 组织初始化与清理，`ResourceGroup` 收集一组清理动作，`EffectHandle` 用于主动关闭和等待结果。

要看清资源什么时候结束，先看它登记在哪个容器。一次 `apply` 对应一次运行，也称一个运行代次。`Generation` 管理资源范围，保存登记和关闭状态。

`PluginRunContext::defer`、服务、监听和任务登记到当前运行容器。`effect` 相关方法通过 `FiberEffectScope` 创建资源组，并把结束动作登记到实例当前的效果范围。卸载时，`Driver` 先结束运行资源，再结束当前效果范围；实例继续运行时会建立新的效果范围。

##### 登记和关闭同时发生时如何处理

登记资源和开始关闭可能同时发生，必须有一个位置确定谁先发生。`Generation` 用登记门禁保护开放状态和资源表，`register_with` 在同一次检查中完成框架资源登记及清理关联。

如果关闭先发生，后来的登记就会失败；如果登记先成功，关闭流程就需要负责这项资源。门禁内只做短操作，用户初始化和可能执行用户代码的析构放在锁外。

停止登记和请求取消是两个动作。`sealed` 表示不再接收新资源，取消信号表示已有工作应开始收尾。正常 `retire` 可以先停止登记、等待已有工作完成；`dispose` 会更早请求取消。资源是否已经关完，最后看关闭结果。

每个 `Effect` 保存一次性清理函数、所属位置和最终结果。主动关闭、父容器退出和其他等待者可能同时出现，框架让它们等待同一次清理。取消某个等待者，也不会让已经开始的关闭重新执行。

清理失败写入 `CleanupFailure`，其中保留资源标签、错误类别和原始来源，便于定位哪一项没有收尾成功。

#### 3.1.6.3.5.2 资源组与初始化回收

##### 为什么需要资源组

一个功能通常需要分几步取得连接、监听和其他资源。初始化可能只完成一部分，也可能在任一步被取消。**资源组记住已经取得的资源，让部分失败和正常退出都能进入明确的收尾过程。**

**1. 初始化失败时回收已经取得的部分。** 例如，连接已建立、监听已登记，但后续步骤失败，资源组可以关闭已收集的资源。插件作者按取得顺序登记结束动作，框架按对应组合规则回收。

**2. 让一个功能可以局部结束。** 一组相关资源可以主动关闭，也可以跟随父级退出。关闭结果可等待，重复关闭共享同一结果，调用方可以确认这个功能的资源范围已经结束。

##### 资源组与初始化失败

资源组让一组相关资源一起结束。创建 `ResourceGroup` 时，父容器登记“关闭这个子组”的动作，子组自己保存资源表和初始化状态。父级关闭后，子组也不能继续接收新资源；已经主动关闭的子组会一直保持关闭。

初始化可能分多步取得资源，也可能通过迭代或流逐项产生清理动作。如果做到一半失败或取消，已经取得的部分仍要回收。

资源组会收集这些已产生的动作，并用完成屏障等待异步初始化退出。这样，初始化未能交出最终关闭函数时，中途创建的资源仍有清理记录。

已经取得资源后，可以用 `defer`、`defer_sync` 补充登记关闭动作。登记失败时，取得方仍需要释放资源，通常由 Rust 的 RAII 对象承接。

`effect` 初始化函数收到的仍是原 `PluginRunContext`。在其中直接调用 `provide`、`on`、`spawn_task`，资源继续归这次运行管理；初始化函数返回的清理则由新资源组收集。理解寿命时，需要分别查看这两条登记路径。

实例处于 `Pending` 时，`FiberEffectScope` 仍允许登记自定义清理。这些登记可以保留到下一次恢复，随后相关卸载或最终退出时结束当前清理范围。

恢复实例时，旧运行上下文的服务和任务权限继续保持关闭。已经主动关闭的子组也保持关闭，新的运行使用自己的有效入口。

#### 3.1.6.3.5.3 受管任务

##### 为什么后台任务需要受管

任务可能在 `apply` 返回后继续运行。任务所属插件退出或重启时，需要明确谁请求停止、谁等待结束。

`spawn_task` 先登记取消和完成等待，再允许用户代码执行。所属运行退出后，框架请求任务停止并等待结束，避免重启后旧任务仍继续使用旧入口。

使用时需要按实际登记入口判断归属：`ResourceGroup` 收集进入该组的资源，`PluginRunContext::spawn_task` 的任务归当前运行管理。相关资源共同实现一个功能时，可以组合这些能力，同时明确每项资源由哪个容器结束。

##### 受管任务的启动与结束

`spawn_task` 的顺序是先登记清理，再允许任务运行。框架先创建一个等待启动信号的任务，登记取消和完成等待动作；登记成功后，用户 `Future` 才第一次执行。

任务沿用原插件的执行归属，通过完成通道交付 `Arc<T>`，或 `Cancelled`、`Panicked` 等错误。后台监护工作负责记录完成并移除对应登记。

主动关闭任务或结束运行时，框架请求取消或 `abort`，并等待完成通道确认任务已经收尾。`TaskHandle::join` 在等待前登记任务等待关系，检查是否绕回自身。

自行使用 `tokio::spawn` 创建的任务，需要插件自己接入清理。可选 `timer` 模块也使用这套资源机制，在退出时撤销计时回调并等待相关工作结束。

#### 3.1.6.3.5.4 关闭顺序与等待检查

##### 关闭顺序与等待保护

```mermaid
flowchart TD
    End["收到本轮或实例退出请求"] --> Seal["停止登记并阻止新调用进入"]
    Seal --> Grace{"正常 retire？"}
    Grace -->|是| Drain["等待已有租约调用和事件处理结束"]
    Grace -->|否| Cancel["发出取消信号"]
    Drain --> Children["结束子插件并等待相关工作完成"]
    Cancel --> Children
    Children --> Cleanup["按登记的相反顺序逐项等待清理"]
    Cleanup --> Report["汇总 CleanupFailure 并形成关闭结果"]
```

`Generation::start_close` 确保关闭流程只开始一次。它先等待关闭前必须完成的工作，再发出取消，并按登记的相反顺序逐项等待清理。

插件资源的完成屏障覆盖在途调用、事件处理和子实例。服务读者释放后，提供方才能继续退出；嵌套资源组按自己的组合关系关闭。某项清理失败会被记录，其余已登记动作继续执行。

关闭期间可能出现“当前回调等待插件退出，而插件又在等这个回调结束”的情况。`WaitGraph` 记录实例、资源、回调、派发、租约和任务之间的实际等待，发现成环后拒绝新增等待，或打断可中断的等待。

等待记录随对应对象释放而删除。应用自己的锁、原生线程或外部系统等待，需要按各自并发约定检查。具体算法见[等待关系检查](#316411-等待关系检查waitgraph)。

#### 3.1.6.3.5.5 清理责任转移

需要把清理责任交给另一个管理者时，使用 `OwnedCleanup`、`DetachedCleanup` 明确移交。凭据具有唯一性，框架会检查运行域、当前归属、关闭状态和所有权关系。

丢弃 `DetachedCleanup` 会请求异步回收；需要确认结束时仍应显式等待。清理责任转移之后，服务访问权限继续按它原本的规则检查。

实现入口：[effect.rs](../crates/cordis/cordis-rs/src/effect.rs)、[effects.rs](../crates/cordis/cordis-rs/src/resources/effects.rs)、[effect_body.rs](../crates/cordis/cordis-rs/src/sdk/effect_body.rs)、[tasks.rs](../crates/cordis/cordis-rs/src/resources/tasks.rs)、[ownership.rs](../crates/cordis/cordis-rs/src/effect/ownership.rs)、[wait_graph.rs](../crates/cordis/cordis-rs/src/wait_graph.rs)。

### 3.1.6.3.6 内置插件与配套能力

写插件时，有些工作可以直接使用框架提供的实现：根据配置装配插件、记录日志、查询运行状态，或安排一个随插件退出的定时任务。本节把这些入口放在一起，说明如何启用，以及框架负责到哪一步。

这些能力有不同的交付方式。官方 Loader 通过一个插件安装；日志服务和运行查询随 `Runtime` 创建；定时器与环境工具通过 Cargo feature 启用。先分清它们的启用方式，就能知道自己还需要装配什么。

| 能力 | 当前提供方式 | 使用入口 | 本节位置 |
|---|---|---|---|
| 官方加载器 | 可选 `loader` 模块提供装配控制；配套 crate `cordis-loader` 提供 `LoaderPlugin` | `ctx.loader()`、`PluginLoader`、`TreeLoader` | [3.6.1](#316361-官方加载器loader) |
| 统一日志 | `Runtime` 创建内建 `LoggerService` | `ctx.logger()`、`ctx.named_logger(...)` | [3.6.2](#316362-统一日志) |
| 实例查询与运行观察 | `Runtime` 自带实例登记和变化通知 | `ctx.registry()`、`runtime.snapshot()`、`ctx.observe(...)` | [3.6.3](#316363-实例查询与运行观察) |
| 受管定时器 | 启用 `timer` feature 后可用 | `PluginRunContext::timer()` | [3.6.4](#316364-受管定时器) |
| 环境与配置准备 | `environment` feature 提供环境快照；配置校验工具默认可用 | `sdk::environment`、`sdk::validation` | [3.6.5](#316365-环境与配置准备) |

服务发布、事件派发、后台任务和资源清理已经由五个原语解释，本节通过引用衔接。业务数据持久化、日志远端保存、监控界面和插件包分发，需要相应的业务或平台模块提供；它们可以接入本节的入口。

#### 3.1.6.3.6.1 官方加载器：Loader

##### 它帮助调用方完成什么

直接调用 `root.plugin(...)` 时，调用方已经知道插件类型和配置。插件清单来自文件、需要运行中启停，或者希望保存源码后重新加载时，还需要一层管理：找到插件定义，准备配置，把实例挂载起来，并记住以后怎样更新和卸载它。**官方 Loader 承担这层装配与运行管理。**

插件作者继续实现 `Plugin`，在 `prepare` 中检查配置，在 `apply` 中发布服务和登记资源。加载器使用这些相同的接口。插件真正何时启动、依赖消失后怎样退出、资源怎样清理，继续由 [Plugin 生命周期](#31631-plugin从挂载到退出的生命周期)决定。

加载器有两个实现层次：

1. `cordis-rs::loader` 提供加载计划、配置树、模块目录和运行中条目管理；启用 `loader` feature 后可用。
2. `cordis-loader` 提供官方 `LoaderPlugin`，把普通 Rust library 插件的构建、原生代码加载和源码热更新接入上述控制器。

如果插件已经编译进程序，可以直接使用第一层。需要从可信本机目录构建并加载插件时，使用第二层。两层都把最终实例交给同一套生命周期管理。

##### 装配结构与执行路径

下图画出三种可以分别使用的装配入口。实线表示准备与挂载的调用方向，虚线表示生命周期归属。

```mermaid
flowchart TB
    subgraph Inputs["装配入口"]
        Plan["LoadPlan：代码中声明条目与分组"]
        Tree["TreeLoader：读取和修改配置树"]
        Native["PluginLoader：load / replace"]
    end
    Plan --> Resolve["解析已编入程序的插件定义"]
    Tree --> Modules["ModuleCatalog：解析模块及依赖"]
    Modules --> Provider["ModuleProvider：取得可执行插件定义"]
    Native --> Build["构建普通 Rust 插件"]
    Build --> Image["校验并加载原生代码映像"]
    Resolve --> Prepared["准备插件配置"]
    Provider --> Prepared
    Image --> Prepared
    Prepared --> Install["直接 mount，或由 LiveLoader 安装条目"]
    Owner["父插件当前运行"] -. "登记清理责任" .-> Install
    Install --> Driver["生命周期 Driver"]
    Driver --> State["检查依赖，进入 Active / Pending / Failed"]
```

`LoadPlan` 适合一次性装配。它保存插件条目、分组和服务位置等声明，按树中的插入顺序展开，再交给解析函数准备插件。`execute_owned` 通过父级运行挂载，返回每项的 `LoadOutcome`；其中一项失败时，调用方可以逐项检查结果。完整例子见 [typed_loader.rs](../crates/cordis/cordis-rs/examples/typed_loader.rs)。这里的遍历顺序决定提交挂载的先后，依赖是否满足决定实际启动时机。

`TreeLoader` 适合维护一份可编辑的配置。`ConfigDocument` 负责配置文件、include 和保存；`ConfigTree` 描述插件、分组及启停意图；`ModuleCatalog` 根据节点中的模块名称导入定义。普通已编译模块和原生模块都通过 `ModuleProvider` 接入，配置树取得定义后再准备每个节点的配置。

`LiveLoader` 管理运行中的条目。每个条目都有稳定的管理 key、修订号、期望启停状态，以及可选的实例快照。`PluginLoader` 则把构建好的代码映像转换成准备结果，再通过这个控制器安装。

配置树和运行条目分别有自己的工作队列；各控制器按收到的命令逐项修改状态。修改请求携带预期修订号，版本不一致时返回冲突。调用方取消等待后，已经入队的操作仍可能完成；出现 `OutcomeUnknown` 或快照要求刷新时，应先查询、刷新或等待协调结果，再决定下一次修改。

##### 安装官方 LoaderPlugin

官方 `LoaderPlugin::apply` 创建原生模块提供方和模块目录，再创建父级管理的 `TreeLoader`。随后发布三个服务；其中 `LiveLoader` 就是这个配置树正在使用的控制器。

| 服务 | 它让调用方做什么 |
|---|---|
| `PluginLoader`，名称 `cordis.loader` | 构建、加载、替换和卸载原生插件，登记具名模块和源码，启动源码观察 |
| `TreeLoader`，名称 `cordis.loader.tree` | 加载、增删改、移动和保存配置树，刷新 include，重新协调受影响模块 |
| `LiveLoader`，名称 `cordis.loader.live` | 查询、启停和更新运行条目；插件通过 `ctx.loader()` 取得它 |

下面的片段取自[可运行加载宿主](../crates/cordis/cordis-loader/examples/tutorial_host.rs)。`root` 是 [1.3 Runtime 架构](#31613-runtime-架构)中创建的根 `Context`，`directory` 是调用方提供的可信开发目录。原生加载要求使用后文列出的构建环境。

```rust
use cordis_loader::{LoaderConfig, LoaderPlugin, PluginLoader}; // 引入官方插件、配置和控制服务
use cordis_rs::FiberState; // 引入启动状态

let owner = root.plugin( // 校验配置并启动官方加载器
    LoaderPlugin, // 使用官方实现
    LoaderConfig::new(directory), // 限定可加载源码和产物的可信目录
).await?; // 取得加载器实例的生命周期句柄
let snapshot = owner.state(); // 查看已完成启动协调后的实际状态
assert_eq!(snapshot.state, FiberState::Active); // 确认加载器已经就绪
let loader = root.get::<PluginLoader>()?; // 取得受保护的原生加载服务引用
```

消费加载器服务的插件在 `InjectSpec` 中声明相应服务依赖，再从上下文获取。这样，加载器尚未就绪时，该插件会等待；加载器退出时，依赖它的插件也会按依赖规则结束当前运行。上面使用根上下文的代码用于展示装配入口。

##### 从配置条目到运行实例

1. 调用方安装 `LoaderPlugin`，指定可信目录和需要的宿主构建信息。
2. 调用 `register_source` 登记模块名与 `BuildSpec`，或用 `register_module` 登记已有产物。
3. 通过 `configuration()` 取得 `TreeLoader`，读取配置文件或提交配置树修改。
4. 模块目录解析名称和模块依赖，原生提供方取得产物，再调用插件的配置准备过程。
5. 控制器按配置启用条目，使用父级运行挂载实例，并记录条目与实例的对应关系。
6. 生命周期检查服务依赖；调用方查看条目中的实际状态，确认是否已经 `Active`。

停用条目保留准备后的配置，实际启动在启用后发生。配置里的启用标记、条目安装成功和业务已经可用分别表达不同进度：启用的实例仍可能因为依赖缺失停在 `Pending`。`settle()` 返回协调后的快照，调用方还需要检查其中的状态与错误。

##### 原生插件替换与失败恢复

`PluginLoader::replace` 先构建候选产物、加载代码映像并执行配置准备，然后才停止旧条目。这个顺序让构建或准备错误可以在旧插件继续运行时返回。

```mermaid
sequenceDiagram
    participant Caller as 调用方
    participant Loader as PluginLoader
    participant Candidate as 候选构建与准备
    participant Live as LiveLoader
    Caller->>Loader: replace(BuildSpec)
    Loader->>Candidate: 构建、校验、加载并准备
    alt 构建或准备失败
        Candidate-->>Loader: 返回错误
        Loader-->>Caller: 返回错误，旧条目继续运行
    else 候选准备完成
        Candidate-->>Loader: 可安装候选
        Loader->>Live: 停止并移除旧条目
        alt 旧条目清理失败
            Live-->>Loader: 旧条目已撤回，报告清理失败
            Loader-->>Caller: 返回错误，等待调用方处理
        else 旧条目清理完成
            Loader->>Live: 安装候选
            alt 安装成功且未处于 Failed
                Live-->>Loader: 返回实际状态，可能 Active 或 Pending
                Loader-->>Caller: 返回新条目快照
            else 安装报错或候选进入 Failed
                Loader->>Live: 清除失败条目，尝试重新安装旧定义与配置
                Loader-->>Caller: 返回候选失败原因及恢复结果
            end
        end
    end
```

停止旧插件到候选服务发布之间存在停用窗口。若候选安装报错或启动进入 `Failed`，加载器尝试使用保留的旧映像和配置重新安装。这个恢复动作会重新创建插件的内存状态；需要保留的数据，应由插件通过自己的状态或存储方案恢复。

候选处于 `Pending` 时，当前 `replace` 会保留这个候选，并返回实际状态。调用方需要决定等待依赖、补齐配置还是发起后续处理。旧条目清理失败、失败候选移除失败、旧定义重新准备或重新安装失败，也可能中断恢复；应以错误和当前条目快照确认结果。

##### 源码热更新、退出与适用边界

`watch` 和 `watch_directory` 定期检查源码与清单变化，再触发构建和替换。观察任务有独立的 `WatchHandle`：停止时调用 `stop()`，再等待 `stopped()`。使用 `watch_directory_owned()` 可以把观察任务和清理登记在加载器当前运行中。

加载的实例通过父级管理。加载器所属运行关闭时，框架撤销它发布的服务，并按子插件规则清理所管理的实例。观察器应先结束，再关闭加载器；完整顺序可对照上面的加载宿主示例及 [3.1.6 子插件](#316316-子插件)。

当前原生加载面向受信任的本机开发：宿主与插件需要兼容的工具链、动态 Core 以及保留的 Cargo 产物。开发脚本 `run_cordis_dev.py` 负责准备对应构建与启动环境，具体目录和命令见[插件指南的开发目录](cordis-plugin-guide.md#开发目录)。可信目录限制可加载文件的位置；原生插件代码仍在宿主进程内执行，操作系统隔离需要单独提供。

代码映像会保留到进程退出，当前限制为最多 64 个不同映像。这是为了让仍存活的 Rust 对象可以安全执行析构。插件退出会清理运行资源，代码映像的释放采用进程级寿命。稳定 Rust ABI、任意插件包接入、无限换版、内存状态迁移及完整取消恢复策略仍有待建设，进展见 [FU-004 与 FU-006](cordis-followups.md)。

##### 继续阅读与实现入口

| 想继续了解什么 | 对应文档或源码 |
|---|---|
| 官方插件提供哪些能力、适用什么环境 | [Cordis Loader README](../crates/cordis/cordis-loader/README.md) |
| 如何准备开发目录并运行源码热更新 | [插件指南：同一套插件写法与源码热更新](cordis-plugin-guide.md#同一套插件写法与源码热更新) |
| 从普通插件走到源码热更新的完整练习 | [教程第 6 章](rust-cordis-tutorial.md#6-composition--hmr) |
| 如何逐项查询和管理运行条目 | [插件指南：在运行中管理加载项](cordis-plugin-guide.md#在运行中管理加载项)与[统一 API 文档](rust-cordis-api/index.html)中的 Loader 模块 |
| 已编入程序的插件如何批量装配 | [typed_loader.rs](../crates/cordis/cordis-rs/examples/typed_loader.rs)；`cargo run --locked -p cordis-rs --features loader --example typed_loader` |
| 配置树和运行条目怎样协调 | [tree_runtime.rs](../crates/cordis/cordis-rs/src/loader/tree_runtime.rs)、[live.rs](../crates/cordis/cordis-rs/src/loader/live.rs) |
| 官方插件如何发布服务及替换原生实例 | [plugin.rs](../crates/cordis/cordis-loader/src/plugin.rs)、[module_provider.rs](../crates/cordis/cordis-loader/src/module_provider.rs)、[hmr.rs](../crates/cordis/cordis-loader/src/hmr.rs) |

#### 3.1.6.3.6.2 统一日志

插件需要记录“哪一个模块、在哪一步、发生了什么”。`Runtime` 创建时准备内建 `LoggerService`，插件可以直接调用 `ctx.logger()`，也可以用 `ctx.named_logger(...)` 指定名称。无需再安装一个日志插件。

日志记录包含序号、时间、名称、级别、参数和可选的实例编号。框架提供内存缓冲、格式化和导出订阅，应用可以把自己的日志系统接到导出入口。导出回调在写日志的调用路径上同步执行，因此磁盘批量写入、网络发送和重试应由接入方安排。

框架负责形成和交付结构化记录；日志留存时长、脱敏、索引、远端查询与界面由观测模块负责。接入已有观测系统时，使用这个导出入口即可保留插件名称和实例关联。具体算法见 [4.13 结构化日志](#316413-结构化日志logger)，输出边界见[第 7 章可观测设计](#3167-可观测设计必选)。

#### 3.1.6.3.6.3 实例查询与运行观察

管理插件时通常要回答两个问题：“现在有哪些实例”和“运行期间发生了什么”。前者使用 `ctx.registry()` 与 `runtime.snapshot()`；后者使用 `runtime.observations()`，插件也可以用 `ctx.observe(...)` 登记受管观察回调。这些入口随运行域提供。

实例查询返回当前登记和逐实例读取的状态，适合查询界面或管理命令。运行观察通知实例接收、状态变化、服务与监听变化、派发结束和日志等事实。每个观察者异步处理，回调完成顺序可能不同；需要据此作管理决定时，可以先收到通知，再查询目标实例的当前状态和修订。

这层能力提供查询与通知来源。历史存储、指标聚合、告警规则、回放及观察积压治理由接入方实现。管理操作还应使用相应实例或加载条目的修订与完成报告确认结果。内部实现见 [4.12 实例登记与发现](#316412-实例登记与发现registry)和 [4.14 运行事实分发](#316414-运行事实分发observationhub)。

#### 3.1.6.3.6.4 受管定时器

插件需要周期刷新或延后执行时，启用 `timer` feature，通过当前 `PluginRunContext::timer()` 创建定时工作。定时器支持一次性延时、等待、周期回调、周期流、防抖和节流，底层工作登记为当前运行的受管任务。

这样的归属让插件结束本轮运行时，也能结束对应定时工作。调用方可以提前使用返回句柄的 `dispose()` 撤销；插件退出时，框架仍按[受管任务](#316353-受管任务)的关闭规则处理。释放普通句柄本身不表示任务已经结束。

周期回调逐次执行，耗时回调不会在同一个定时任务内重叠。当前周期实现跳过错过的时间点，首轮在一个周期后发生，周期长度必须大于零。防抖与节流保存尚待执行的参数，并随任务关闭回收。计时精度和调度进度依赖宿主 Tokio，定时工作也应遵守任务取消与清理约定。

实现见 [timer.rs](../crates/cordis/cordis-rs/src/timer.rs)，行为用例见 [tasks_timers.rs](../crates/cordis/cordis-rs/tests/tasks_timers.rs)。这项能力通过 feature 和运行上下文提供，使用时无需安装独立服务插件。

#### 3.1.6.3.6.5 环境与配置准备

配置准备分成两件事：先得到本次使用的值，再验证这些值能否交给插件运行。可选 `sdk::environment` 处理前一件事；默认可用的 `sdk::validation` 为后一件事提供带字段位置的校验错误和配置适配。

启用 `environment` feature 后，`Environment::capture()` 读取一次进程环境，`EnvironmentBuilder` 可以在此基础上读取环境文件。文件优先级从低到高为 `.env`、`.env.local`、`.env.{mode}`、`.env.{mode}.local`，原进程环境最终优先，包括空字符串。生成结果是不可变快照，后续文件或进程环境变化需要显式重建。

`Environment` 实现了名为 `env` 的服务契约，需要共享时由插件显式发布。运行域创建时只提供工具，环境文件位置、模式及是否发布服务由调用方决定。文件读取是同步操作，适合放在启动准备阶段或 `spawn_blocking` 中。工具对解析和展开设置容量限制，修改快照会产生新的值，进程的全局环境保持原样。

配置校验由插件的 `prepare` 或 `ConfigSchema` 执行。它们给出准备结果后，生命周期才接收插件；配置更新继续使用对应实例的准备与提交协议。参数来源、配置中心和更新策略由接入方定义。具体机制见 [4.5 配置处理](#31645-配置处理)与[第 10 章配置设计](#31610-配置设计必选)，实现入口为 [environment.rs](../crates/cordis/cordis-rs/src/sdk/environment.rs)和 [validation.rs](../crates/cordis/cordis-rs/src/sdk/validation.rs)。

## 3.1.6.4 类或组件设计（必选）

### 3.1.6.4.1 组件边界与章节划分

前一节沿调用过程解释五个原语，这一节回答“每项工作具体由哪个组件完成”。每个组件分别说明保存的数据、主要操作，以及失败和退出时的处理。章节以一项完整职责为单位，类型与源码文件按实际关系归入对应章节。

| 结构项 | 详细设计章节 | 为什么放在这一节 |
|---|---|---|
| `Runtime`、`RuntimeInner` | [4.2 运行域管理](#31642-运行域管理runtime-与-runtimeinner) | 一个提供公开句柄，一个保存共享状态，共同描述一套运行域 |
| `Context`、`PluginRunContext`、`RunAccess` | [4.3 上下文与资源发布](#31643-上下文与资源发布) | 选择访问范围，检查本次运行权限，并收集待发布能力 |
| `Catalog` | [目录提交与撤回](#目录提交与撤回) | 保存两个目录和共同的锁；提交由运行上下文组织，索引由各自目录维护 |
| `PluginPayload`、`Fiber`、`Driver` | [4.4 插件生命周期](#31644-插件生命周期) | 分别保存定义、记录实例、推进状态，共同管理一个插件的运行过程 |
| 配置协议与解析资源 | [4.5 配置处理](#31645-配置处理) | 解析有自己的阶段、检查和资源交接过程 |
| 服务目录、绑定、引用、租约与控制 | [4.6 服务管理](#31646-服务管理) | 从发布和查找到实际调用，需要共同维护服务与资源的对应关系 |
| 事件目录、检查、派发与调用 | [4.7 事件管理](#31647-事件管理) | 把登记的监听转换成一次有明确参与者和结果的执行 |
| `Generation`、`Effect`、`ResourceGroup`、归属树与任务 | [4.8 资源清理与受管任务](#31648-资源清理与受管任务) | 共同说明资源归谁、怎样停止登记，以及怎样等待清理 |
| `Microtasks` | [4.9 异步调度](#31649-异步调度microtasks) | 保存队列并安排工作继续执行，具有独立的唤醒和调度规则 |
| `Execution`、`panic_boundary` | [4.10 调用执行与异常边界](#316410-调用执行与异常边界) | 保留调用来源，并在相应执行位置处理可捕获 panic |
| `WaitGraph` | [4.11 等待关系检查](#316411-等待关系检查waitgraph) | 保存实际等待关系，发现循环后拒绝或中断等待 |
| `Registry` | [4.12 实例登记与发现](#316412-实例登记与发现registry) | 持有实例并提供查找、分组和批量管理 |
| `Logger` | [4.13 结构化日志](#316413-结构化日志logger) | 按名称与级别形成日志，管理缓冲及同步导出 |
| `ObservationHub` | [4.14 运行事实分发](#316414-运行事实分发observationhub) | 按条件把运行变化异步通知观察者 |
| 执行器接入、可选配套 | [4.15 宿主接入与配套归属](#316415-宿主接入与配套归属) | 说明框架需要调用方提供什么，以及配套扩展哪个机制 |

例如，`Runtime` 是公开句柄，`RuntimeInner` 是它指向的同一份共享状态。把两者放在一起，才能完整解释一套运行域怎样创建和共享。宿主接入章节则说明调用框架时需要满足哪些条件。

同样，调度、调用归属和日志输出有各自的数据与执行规则，分别展开。章节划分用于解释当前实现，源码目录和 crate 继续沿用现有布局。

下图进一步对应到 Rust 结构。箭头表示主要持有或协作关系，组合连线表示内部组成。阅读时可以先看 `RuntimeInner` 中有哪些管理对象，再看一次运行怎样把服务、监听和清理连接起来。

```mermaid
classDiagram
    Runtime --> RuntimeInner
    Context --> RuntimeInner
    Context --> ServiceView
    Context --> ContextView
    RuntimeInner *-- Registry
    RuntimeInner *-- Catalog
    RuntimeInner *-- OwnershipTree
    RuntimeInner --> Microtasks
    RuntimeInner --> LoggerState
    RuntimeInner --> ObservationHub
    Catalog *-- ServiceStore
    Catalog *-- EventStore
    Registry --> Fiber
    Fiber --> PluginPayload
    Fiber --> Generation
    PluginRunContext --> Context
    PluginRunContext --> Generation
    PluginRunContext --> ServiceBindings
    PluginRunContext --> Resources
    Generation --> Effect
    ResourceGroup --> Generation
    ServiceStore --> Publication
    ServiceRef --> Publication
    ServiceLease --> LeaseGuard
    EventStore --> RawListener
    RawListener --> ListenerOccurrence
```

### 3.1.6.4.2 运行域管理：Runtime 与 RuntimeInner

`Runtime::new` 创建一套插件共用的管理状态。输入是宿主的 Tokio `Handle`；内部准备目录、实例表、资源归属、异步队列、日志和观察设施；返回值是应用可以克隆和传递的 `Runtime`。

这些内部对象放在 `Arc<RuntimeInner>` 中共享。创建时还会在根服务位置发布内建 `LoggerService`，插件可以直接使用统一日志入口。

**克隆句柄和创建运行域有不同结果。** `Runtime::clone` 共享原来的内部对象，`context()` 也从同一份对象创建根入口。再次调用 `Runtime::new`，则分配新的运行域编号、目录和队列；即使两次使用同一个 Tokio 执行环境，插件集合仍各自独立。

执行调用链和进程级等待检查可以跨运行域关联一次调用，这部分由后面的 `Execution` 与 `WaitGraph` 说明。

#### RuntimeInner 保存什么

| 字段 | 保存什么 | 为什么需要它 |
|---|---|---|
| `id`、`root_view`、`next_realm` | 运行域编号、根视图和服务位置编号源 | 多次取得根上下文后，仍从同一个来源分配位置，避免域内编号冲突 |
| `executor`、`microtasks` | Tokio 句柄和本域执行队列 | 让生命周期、任务和回调使用宿主的执行环境 |
| `catalog` | `Mutex<Catalog>`，其中有服务和事件目录 | 加同一把锁，让一组服务和监听一起公开 |
| `registry`、`owned_plugins` | 实例集合和插件资源归属树 | 找到实例，判断清理责任，并检查显式转移 |
| `loggers`、`observations` | 日志状态和运行观察入口 | 向日志导出器及观察者输出信息 |

从公开入口看，`Runtime` 提供根上下文、实例状态查询、运行观察，以及让宿主 `Future` 使用本域队列的 `run`。从内部看，`RuntimeInner::catalog` 提供目录锁，`allocate_realm_id` 分配本域中的服务位置编号。

`RuntimeInner` 负责让各组件访问同一套状态。具体工作继续分给对应组件：`Driver` 推进插件状态，`ServiceStore` 匹配服务，`EventStore` 选择监听。

这套状态能正常工作，需要宿主保持执行器运行。应用退出时，通过保存的实例句柄等待插件结束，然后再关闭执行环境。

`RuntimeSnapshot` 用于了解当前有哪些实例及其状态。它通过 `Registry` 逐实例读取，查询本身不会触发启动、重启或退出。

实现见 [runtime.rs](../crates/cordis/cordis-rs/src/runtime.rs)；相关行为用例见 [runtime.rs](../crates/cordis/cordis-rs/tests/runtime.rs)、[runtime_interfaces.rs](../crates/cordis/cordis-rs/tests/runtime_interfaces.rs)及[内建服务引用释放检查](../crates/cordis/cordis-rs/tests/unit/runtime/tests.rs)。宿主创建与关停的可运行示例见 [Runtime 架构](#31613-runtime-架构)。

### 3.1.6.4.3 上下文与资源发布

上下文组件把共享运行域变成一次具体操作可使用的入口。普通 `Context` 记住服务位置、事件范围和调用信息；插件运行中的 `PluginRunContext` 还记住实例编号、资源容器、待发布能力和更新控制。

这里有两份容易混淆的数据：`Resources` 保存“这次运行登记了哪些服务、监听和子插件”；`Generation` 保存“这个资源范围是否开放、是否正在关闭”。前者列出内容，后者控制这些内容的登记与结束。

派生 `Context` 可以调整服务位置或事件范围，仍引用同一运行域。派生 `PluginRunContext` 还共享这次运行的资源和关闭状态。

内部 `RunAccess` 通过弱引用关联运行与资源，并保存已解析的 `ServiceBindings`。每次读取服务，都要确认运行仍有效、依赖已经声明、具体发布仍可用。旧运行结束后，保留的派生入口也继续失效。更多细节见 [Context 原语](#31632-context调用入口与访问范围)。

#### 目录提交与撤回

为什么服务和事件目录要放在同一个 `Catalog` 中？一次插件初始化通常同时提供服务和监听，需要让外部看到一组完整能力。

`PluginRunContext::commit` 在资源登记门禁内取得共同目录锁，检查依赖目标、服务批次和监听批次。通过后更新两个目录，并执行 `Driver` 提供的短状态提交，把这次运行标记为 `Active`。释放锁后再发送变化通知，让依赖方响应新能力。

这次提交中，`Driver` 判断是否可以继续启动，`PluginRunContext` 组织提交，两个 `Store` 修改自己的索引，`Generation` 确保关闭后不能继续登记。每个组件只执行自己负责的部分，共同目录锁把这些部分连接在一次发布中。

默认初始化期间，待发布资源仅供这次运行允许的访问使用。提前公开监听的规则见[事件候选可见性](#类型登记索引与候选可见性)。提交失败时返回资源错误，生命周期负责关闭这次尝试产生的资源。

退出时先从目录撤回服务和监听，使后来的调用无法继续进入；已经开始的工作再按退出策略完成。这样，其他插件可以及时感知能力消失，耗时清理也可以继续等待。

共同目录提交保证一组能力同时对外可见。多个插件的业务数据需要一起修改时，仍由业务协议组织事务。

实现见 [context.rs](../crates/cordis/cordis-rs/src/context.rs)、[resources.rs](../crates/cordis/cordis-rs/src/resources.rs)；行为用例见 [context_authority.rs](../crates/cordis/cordis-rs/tests/context_authority.rs)、[staged_events.rs](../crates/cordis/cordis-rs/tests/staged_events.rs)和[共同发布用例](../crates/cordis/cordis-rs/tests/event_lifecycle/publication.rs)。

### 3.1.6.4.4 插件生命周期

生命周期组件管理“一个插件实例从接收直到退出”。`PluginPayload` 保存插件对象、配置输入和依赖，`PreparedPlugin` 表示这些准备已经完成。接收后建立 `Fiber`，把它加入实例表，再启动 `Driver`。应用拿到 `FiberHandle` 后，就可以查询、更新或请求退出。

可以把 `Fiber` 看作这个实例的记录：身份、插件载荷、状态版本、配置版本、控制状态和完成报告都在这里。`Driver` 持续读取命令并检查依赖，条件满足时创建上下文和资源容器，完成配置解析与 `apply`，最后请求发布。

缺少必需依赖就进入 `Pending`；运行中依赖失效，就结束当前运行并重新检查。完整状态图见 [Plugin 原语](#31631-plugin从挂载到退出的生命周期)。

`Driver` 通过其他组件取得需要的结果：配置组件交回解析值和临时资源，服务组件交回依赖绑定，资源组件交回关闭结果，`Registry` 保存实例。它据此决定继续、重启或终止，并更新状态版本。

初始化失败或被取消时，已经创建的候选资源需要回收。最终报告分别保留生命周期结果和清理错误。接收实例、完成启动检查、进入 `Active`、完成最终退出，是四个需要分别确认的时刻。

实现见 [plugin.rs](../crates/cordis/cordis-rs/src/plugin.rs)及 [lifecycle.rs](../crates/cordis/cordis-rs/src/lifecycle.rs)；行为用例见 [lifecycle.rs](../crates/cordis/cordis-rs/tests/lifecycle.rs)、[依赖变化与启动](../crates/cordis/cordis-rs/tests/lifecycle/convergence.rs)及[关闭流程](../crates/cordis/cordis-rs/tests/lifecycle/shutdown.rs)。

### 3.1.6.4.5 配置处理

配置组件负责把输入变成插件可以使用的值，并回收解析期间创建的临时资源。比如更新一个存储路径时，需要知道改的是哪个实例、当前配置是什么、候选值能否解析。

`ConfigRequest` 记录这些信息，并标明当前是启动（`Apply`）、更新（`Update`）还是预览（`Preview`）。`ConfigValue` 保留原 Rust 类型身份及可选投影。解析经过 `InternalConfig` 控制链和插件准备逻辑，最后检查类型及投影是否匹配。

控制回调可以用 `ConfigNext` 继续后面的解析。它是一份弱引用的一次性调用：只能在创建它的线程上使用，也只能继续一次。重复使用、过期使用和跨线程使用都会被检查。

解析还记住当前线程正在处理哪个 `Fiber`。如果同一条解析链又进入这个实例，就返回 `Recursive`，防止同步解析不断调用自身。

`ConfigResolution` 同时保存解析结果和临时资源。资源组按需创建，预览阶段拒绝登记运行资源。生命周期接受结果时，通过 `commit` 接走资源组；拒绝、失败或取消时，通过丢弃流程关闭它。结果被直接释放时也会请求关闭。

配置组件负责“这个输入能否转换、解析资源怎样交接”。配置何时正式生效、是否继续原运行或重启，由生命周期结合配置版本和更新决策处理。

实现见 [configuration.rs](../crates/cordis/cordis-rs/src/configuration.rs)及[配置设计](#31610-配置设计必选)；行为用例见 [config_protocol.rs](../crates/cordis/cordis-rs/tests/config_protocol.rs)、[internal_config.rs](../crates/cordis/cordis-rs/tests/internal_config.rs)和 [configuration_live.rs](../crates/cordis/cordis-rs/tests/configuration_live.rs)。

### 3.1.6.4.6 服务管理

服务组件把三个步骤接起来：提供方在哪个位置发布服务，消费者实际绑定哪次发布，调用期间怎样保留提供方资源。

`ServiceStore` 在 `Catalog` 中保存声明、位置、候选和依赖索引；`Publication` 对应某一次发布，保存值及可用性；`ServiceBindings` 记住这次运行选中的发布。服务名称用于契约检查和诊断，具体位置还与运行域及 `Realm` 等信息关联。

生命周期请求解析依赖时，服务组件检查必需项和候选可用性，返回绑定或等待结果。发布、撤回和就绪状态改变后，按服务位置通知相关消费者，由各自 `Driver` 判断是否需要启动或退出。

业务方法和可用性检查在目录锁外执行。执行期间状态可能变化，返回后再核对发布身份和版本，避免继续使用过时判断。

消费者取得 `ServiceRef` 后，可以执行受保护的调用；需要持续保留时使用 `ServiceLease`。内部读写控制、调用来源追踪和实现切换也属于服务组件，`ServiceSlot` 提供单项服务切换的配套能力。

这些机制保护服务使用与生命周期的衔接。服务内部数据怎样加锁、一次业务操作是否具备事务性，由具体服务实现负责。算法见 [Service 原语](#31633-service服务怎样发布查找和调用)。

实现见 [service.rs](../crates/cordis/cordis-rs/src/service.rs)、[service/call.rs](../crates/cordis/cordis-rs/src/service/call.rs)；发布控制对象及其值更新、可用性刷新和撤回操作见 [resources/services.rs](../crates/cordis/cordis-rs/src/resources/services.rs)。行为用例见 [service_bindings.rs](../crates/cordis/cordis-rs/tests/service_bindings.rs)、[service_lifetimes.rs](../crates/cordis/cordis-rs/tests/service_lifetimes.rs)和 [control_primitives.rs](../crates/cordis/cordis-rs/tests/control_primitives.rs)。

### 3.1.6.4.7 事件管理

事件组件负责一次派发的完整过程：按类型找到处理者，按命名空间和路由筛选，再用选定模式执行。

`EventStore` 保存名称与类型、监听和检查索引；`Policy` 判断是否允许登记或派发；监听记录记住空间、位置、顺序和资源归属。初始化中的候选监听在提交后公开。

取得监听之后，`Dispatch` 按所选模式组织执行，`Invocation` 管理某一次回调的开始与结束，包括领取 `once`、设置执行归属、释放完成记录。目录筛选在内部同步范围内完成，用户处理函数在锁外执行。

各模式怎样处理返回值、失败和取消，见 [Event 原语](#31634-event监听登记范围选择与事件派发)。

监听撤回后停止接收新的调用，已经开始的处理按资源退出规则完成。只向单个会话派发时，优先让发送方和监听使用该会话独立的命名空间；在共享空间内按父子关系选择处理者时，使用事件范围和路由。具体例子和 `global` 监听规则见事件章节。

事件总线处理进程内协作。持久化、跨进程传输和重放由相应模块提供。

实现见 [event/store.rs](../crates/cordis/cordis-rs/src/event/store.rs)、[event/dispatch.rs](../crates/cordis/cordis-rs/src/event/dispatch.rs)；运行中的监听和检查登记见 [resources/listeners.rs](../crates/cordis/cordis-rs/src/resources/listeners.rs)。行为用例见 [event_subtree.rs](../crates/cordis/cordis-rs/tests/event_subtree.rs)、[prepared_dispatch.rs](../crates/cordis/cordis-rs/tests/prepared_dispatch.rs)和 [event_invocation.rs](../crates/cordis/cordis-rs/tests/event_invocation.rs)。

### 3.1.6.4.8 资源清理与受管任务

资源组件记录谁负责结束哪些工作，并让调用方等待真实关闭结果。`Generation` 保存开放与关闭状态、清理清单和完成屏障；`Effect` 保存一项清理动作及其结果；`ResourceGroup` 把相关资源作为一组管理；`OwnershipTree` 保存父子归属与显式转移。

运行资源与实例效果范围使用各自的容器。资源什么时候结束，要看实际登记到哪个容器，以及这个容器什么时候关闭。

登记和关闭通过同一门禁确定先后。关闭后到来的登记会失败；关闭前已经接收的资源由关闭流程负责。资源组初始化失败时，已经取得的部分也要清理；同一 `Effect` 收到多次关闭请求时，共享同一次结果。

服务、监听、子插件和自定义资源通过清理动作及完成屏障接入。关闭顺序、错误汇总和责任转移见 [Effect 原语](#31635-effect资源怎样登记和清理)。

框架管理的任务在首次执行用户 `Future` 前，就登记停止动作和完成状态。任务结束、取消和容器关闭，都通过这份任务记录协调。关闭时等待完成屏障，并用 `WaitGraph` 检查可能的相互等待。

定时器也把回调与清理接入这些规则。重启时分别按照运行容器和实例效果范围的关闭条件回收资源，避免遗留任务继续使用旧入口。

实现见 [effect.rs](../crates/cordis/cordis-rs/src/effect.rs)、[resources.rs](../crates/cordis/cordis-rs/src/resources.rs)、[resources/tasks.rs](../crates/cordis/cordis-rs/src/resources/tasks.rs)；行为用例见 [effect_scopes.rs](../crates/cordis/cordis-rs/tests/effect_scopes.rs)、[fiber_effect_scope.rs](../crates/cordis/cordis-rs/tests/fiber_effect_scope.rs)和 [tasks.rs](../crates/cordis/cordis-rs/tests/tasks.rs)。

### 3.1.6.4.9 异步调度：Microtasks

异步工作暂停后，总要有组件决定后面怎样继续。`Microtasks` 管理接入 Cordis 队列的后续执行，使用宿主 `Handle` 启动队列驱动任务。

内部队列接收登记、请求执行、完成和唤醒命令。驱动器保存按编号组织的 `Job`，以及先入先出的就绪队列。每个 `Job` 记住 `Future`、完成状态，并标记自己是否正在执行、已经入队或收到唤醒。

`start` 建立结果与完成通道，先在当前调用中尝试推进一次 `Future`，也就是执行一次 `poll`。后面需要继续时，`waker` 发出请求，队列按顺序安排。重复唤醒通过状态标记合并，避免同一工作反复入队。

用户 `Future` 的执行和析构在对应内部锁外发生。完成、执行失败和主动中止，通过结果通道、完成记录及 `Abort` 句柄协调。

先入先出规则覆盖接入这份队列的工作，宿主独立创建的 Tokio 任务继续按 Tokio 规则调度。队列命令使用无界通道，因此入口仍需根据业务负载控制并发和积压。

`Microtasks` 决定何时继续执行；下一节的 `Execution` 负责记住这段工作属于谁。

实现见 [microtask.rs](../crates/cordis/cordis-rs/src/microtask.rs)；队列顺序、唤醒与中止的行为用例见 [unit/microtask.rs](../crates/cordis/cordis-rs/tests/unit/microtask.rs)。

### 3.1.6.4.10 调用执行与异常边界

插件 A 调用服务 B，B 再触发事件，框架需要始终知道“谁发起了调用、谁正在处理”。`Execution` 保存这条调用关系，让异步代码暂停和恢复后仍能找到来源。

内部使用 Tokio 任务局部存储保存一条 `Frame` 链。每一帧记录父帧、是否有效，以及插件归属（`Owner`）、等待节点（`Node`）或回调（`Callback`）身份。进入插件、服务或事件处理时，按需要建立或继承这些记录。

查询当前归属或等待节点时，框架沿帧链寻找仍有效的记录。回调帧还记住具体监听发生标识，便于识别递归调用。工作转交 `Microtasks` 时保留所需调用链，离开范围后对应身份失效。

有了这些信息，等待检查就能理解“这个事件回调正在等待某插件关闭”，服务控制也能区分调用方和提供方。

执行代码还需要处理可捕获的 panic。`panic_boundary` 是一个无状态辅助函数，在指定同步调用处捕获可展开的 panic，并处理错误载荷自身析构时再次 panic 的情况。异步 `poll` 等位置由对应执行代码捕获失败，再转成操作错误。

这套处理受 Rust panic 策略约束。`panic=abort`、进程终止及已经发生的业务副作用，需要由宿主或业务恢复机制处理。具体回调的参数和返回规则继续由各原语定义。

实现见 [execution.rs](../crates/cordis/cordis-rs/src/execution.rs)、[panic_boundary.rs](../crates/cordis/cordis-rs/src/panic_boundary.rs)；行为用例见 [remote_invocation_context.rs](../crates/cordis/cordis-rs/tests/remote_invocation_context.rs)、[event_invocation.rs](../crates/cordis/cordis-rs/tests/event_invocation.rs)和 [control_primitives.rs](../crates/cordis/cordis-rs/tests/control_primitives.rs)。

### 3.1.6.4.11 等待关系检查：WaitGraph

当 A 等 B、B 又等 A 时，双方都无法完成。`WaitGraph` 把框架可见的实际等待画成图，用来发现这种循环。节点覆盖实例、资源范围、清理、回调、派发、租约和任务。

当前实现使用进程级 `Mutex<Graph>` 保存边和出边索引。节点身份可以区分各运行域中的对象，因此跨域调用产生的等待也能关联起来。

增加一条 `from → to` 等待前，`WaitEdge::enter` 从 `to` 沿已有关系查找，看看能否回到 `from`。能回到起点就说明将形成环，返回 `RecursiveWait`；目标没有出边时，可以直接判定这条新增边不会闭环。

已有的框架完成屏障和调用关系通过 `mandatory` 登记。它们加入后如果成环，就沿环找到可中断的主动等待，移除那条边，再在锁外发信号，让等待方返回错误。搜索用已访问集合避免重复遍历。

`WaitEdge` 持有自己的登记编号。等待结束或取消后，释放对应边，避免已经结束的等待继续影响判断。生命周期和资源接口把成环结果转换成各自的错误或报告。

检查只覆盖接入这份图的等待。业务锁、外部 `Future`，以及尚未产生实际等待的配置依赖，需要按对应机制分析。服务依赖检查与运行期等待检查的关系，见[依赖解析](#依赖解析与代次启动)及[服务依赖绑定](#依赖解析与撤回传播)。

实现见 [wait_graph.rs](../crates/cordis/cordis-rs/src/wait_graph.rs)；行为用例见 [unit/wait_graph.rs](../crates/cordis/cordis-rs/tests/unit/wait_graph.rs)、[task_waits.rs](../crates/cordis/cordis-rs/tests/task_waits.rs)和[混合等待](../crates/cordis/cordis-rs/tests/lifecycle/mixed_waits.rs)。

### 3.1.6.4.12 实例登记与发现：Registry

应用要查询或卸载插件，先要能找到实例。`Registry` 保存运行域内的实例表，内部结构是 `Mutex<BTreeMap<FiberId, Arc<Fiber>>>`。接收时加入，最终退出时移除。

表中的强引用保证调用方放下 `FiberHandle` 后，实例仍由框架管理。移除实例时，把对象拿出锁外再释放，避免插件对象的析构代码在注册表锁内执行。

`RegistryView` 提供按实例编号查找、列举，以及按 `PluginIdentity` 分组的入口，结果通过句柄或快照交付。`RuntimeSnapshot` 先取得实例集合，再逐个读取状态。

这些结果适合定位 `Pending` 和失败实例。读取多个实例时，它们仍可能继续运行，所以一次查询中的状态来自逐项采样。

批量移除时，先检查等待是否会成环，再向全部目标实例发出退出请求，最后逐项等待并汇总结果。先通知全部实例，可以让相互存在依赖的目标一起开始收尾。

具体状态变化和资源清理由各自 `Driver` 完成。`Registry` 提供查找与管理入口，日志和过程通知由下面两个组件提供。

实现见 [registry.rs](../crates/cordis/cordis-rs/src/registry.rs)；行为用例见 [registry_groups.rs](../crates/cordis/cordis-rs/tests/registry_groups.rs)和 [registry_removal.rs](../crates/cordis/cordis-rs/tests/registry_removal.rs)。

### 3.1.6.4.13 结构化日志：Logger

日志组件让插件使用统一名称和级别写日志，并在内存中保留有限数量的记录。运行域创建时发布 `LoggerService`，共享状态 `LoggerState` 保存序号、导出器、缓冲和导出失败次数。

每条记录带有时间、名称、级别、参数，以及能够取得的插件身份信息，方便把日志与实例关联。

写日志时，先形成记录并按规则更新缓冲，再取得导出器快照，在锁外同步调用。缓冲默认保存最近 1000 条，可以调整容量。某个导出器 panic 会计入失败，其他导出继续执行。

记录还会进入 `ObservationHub`，运行观察者可以按自己的过滤条件接收日志通知。

导出函数在写日志的调用路径上同步执行，所以远端发送、批量处理和重试需要适配器安排。插件登记的导出资源，也需要随所属生命周期撤销。

底座提供日志对象、本地记录和导出入口；产品观测系统通过这个入口接入自己的存储、查询和界面。

实现见 [logger.rs](../crates/cordis/cordis-rs/src/logger.rs)；行为用例见 [logger.rs](../crates/cordis/cordis-rs/tests/logger.rs)，运行事实来源见[可观测设计](#3167-可观测设计必选)。

### 3.1.6.4.14 运行事实分发：ObservationHub

观察者通常关心“刚才发生了什么”：插件启动了、服务撤回了，或一次派发结束了。`ObservationHub` 把这些运行事实交给订阅者。

它保存执行器、记录序号、订阅编号和订阅表。订阅包含过滤条件与异步回调；发布者提供事实内容，Hub 为记录编号并找出匹配的订阅。

发布时，先在锁内复制匹配的回调，再为各观察者分别启动 Tokio 任务。一个观察者处理很慢或返回错误，其他观察者仍可以独立处理。

订阅令牌通过弱引用找到 Hub。`unsubscribe` 撤销后，后续发布不再选中它；已经取得回调快照的工作仍可以完成。执行路径还记录已经访问的 Hub，同一路径再次进入相同 Hub 时停止递归导出，避免观察日志又不断触发观察。

序号记录本 Hub 的发布顺序，观察者什么时候处理完，由各自异步工作决定。当前实现为匹配回调创建任务，持久化投递、重放和积压上限需要接入方提供。

查询“现在有哪些实例、是什么状态”时使用 `Registry`；观察“运行中发生了哪些变化”时使用 `ObservationHub`。需要确认当前事实时，可以收到通知后再查询状态。

实现见 [observation.rs](../crates/cordis/cordis-rs/src/observation.rs)；过滤、撤销与递归导出的行为用例见 [unit/observation/tests.rs](../crates/cordis/cordis-rs/tests/unit/observation/tests.rs)。

### 3.1.6.4.15 宿主接入与配套归属

cordis-rs 通过 `Runtime::new(Handle)` 接收已有执行器。框架创建自己的实例、目录和资源管理状态，再通过 `context()` 向调用方提供根入口。需要挂载哪些插件、配置从哪里来，由调用方准备后交给框架。

挂载使用根 `Context`，或父插件的 `PluginRunContext`。前者把实例交给宿主管理，后者建立父级运行与子实例的清理关系。调用方可以保存句柄，也可以通过 `RegistryView` 查找已登记实例。挂载和依赖启动的具体步骤见 [Plugin 原语](#31631-plugin从挂载到退出的生命周期)。

执行器需要保持运行，直到插件退出和异步清理结束。释放 `Runtime` 句柄本身没有“应用全部关闭完成”的返回结果；需要确定收尾结果时，应等待相关实例的 `retire` 或 `dispose` 报告。最小接入代码见 [Runtime 架构](#31613-runtime-架构)。

还有一些配套代码扩展已有机制。它们按下表归入对应职责，可以据此从总体图继续找到具体实现。

| 实现或配套 | 所属职责与阅读位置 |
|---|---|
| 官方 Loader | 第一方加载插件与配置装配；用途、流程图和详细实现集中在 [3.6.1 官方加载器](#316361-官方加载器loader) |
| sdk/plugin、sdk/primitives | 五个原语的作者调用入口与类型适配，行为由对应原语实现承担 |
| sdk/hot_swap | 服务实现切换，归入[服务管理](#31646-服务管理)及 Service 原语 |
| sdk/effects、sdk/effect_body、sdk/disposable | 清理动作和组合入口，归入[资源清理](#31648-资源清理与受管任务) |
| sdk/reflection | Context 属性和服务访问的适配，归入上下文与服务管理 |
| sdk/validation | 配置输入校验，归入[配置处理](#31645-配置处理) |
| sdk/environment（可选 feature） | 环境与配置值准备，衔接宿主和配置加载 |
| timer（可选 feature） | 定时触发的受管回调与清理，归入资源和异步执行 |

表中列出的是 cordis-rs 自带的调用配套。它们与底层机制共享行为约束，启用方式和使用责任见 [3.6 内置插件与配套能力](#31636-内置插件与配套能力)，完整方法签名仍从统一 API 文档查阅。

### 3.1.6.4.16 并发与跨组件提交

| 同步对象 | 锁内确认什么 | 放到锁外执行什么 |
|---|---|---|
| `Catalog` 的互斥锁 | 服务和事件能否一起发布，以及目录更新和短状态提交 | 回调、通知和可能执行用户代码的候选析构 |
| `Fiber` 控制锁与状态锁 | 当前插件载荷、运行、终止标记和配置及状态版本 | 配置控制、初始化和资源清理 |
| `Generation` 登记门禁 | 是否允许新登记，登记编号，以及关闭先后关系 | 用户初始化和异步清理 |
| `Publication` 的值与读者记录 | 值版本、可用性证据，以及依赖和调用保留 | 可用性检查与服务业务方法 |
| `ListenerOccurrence`、`Effect` 的完成状态 | 谁领取 `once` 或清理，以及工作是否结束 | 用户回调、清理执行和异步完成等待 |

加锁是为了确认短时间内的状态和先后关系。用户回调、耗时清理及异步等待放在锁外，返回后再按目标身份和版本检查，确认期间没有发生影响结果的变化。组合加锁顺序沿用对应源码路径。

多个实例的快照也是逐个读取。如果业务需要它们在同一时刻共同提交，需要另行定义业务同步协议。

## 3.1.6.5 数据模型设计（必选）

### 3.1.6.5.1 存储形态与寿命

框架的管理状态保存在进程内：实例表记住插件，目录记住服务和监听，资源表记住清理动作。实例编号、类型、位置和版本共同确定一条记录的含义。

这些状态随当前进程使用。需要重启后恢复的业务数据，通过服务接入持久化组件；运行域编号、`TypeId`、共享引用和租约只用于本次进程，恢复业务时重新建立。下面列出阅读源码时需要关注的主要字段。

| 模型 | 阅读源码时关注的字段 | 这些字段说明什么 |
|---|---|---|
| 插件载荷 `PluginPayload` | `plugin: Arc<dyn ErasedPlugin>`；`input`、`base_input`；`dependencies`；`identity`；`codec` | 插件对象和输入一起保存，还原输入时必须匹配原 `Input` 类型 |
| 实例快照 `FiberSnapshot` | `FiberId`、`plugin_name`、`spawn_origin`、`FiberState`；`revision`、`config_revision`；可选 `GenerationId`；`missing_dependencies`、`failure` | 显示采样时的状态、缺失依赖和错误；等待或已结束实例可以没有当前运行 |
| 失败与退出结果 | `FiberFailure` 的失败代次及 `cause`；`DisposeReport` 的最终快照及 `Arc<[CleanupFailure]>` | 启动失败和清理失败分别保留，最终报告在实际退出后形成 |
| 上下文来源 `ContextView` | 编号、`parent`、`owner`、`base_url`、`depth` | 追踪视图从哪里派生；这些元数据本身不会延长运行权限 |
| 服务声明与位置 | `Declaration` 的名称、`TypeId`、类型名、种类；`ServiceKey` 的名称与 `Realm` | 同运行域中的名称与类型保持一致，位置同时关联服务类型和运行域 |
| 具体发布 `Publication` | `occurrence`、`owner`、`ServiceCell`、`available`、`availability_revision`、`readers` | 区分同一位置的不同发布，让可用性检查和资源保留对应正确对象 |
| 依赖绑定 `ServiceBindings` | `owner`、`declared`、`selected`、`active` | 记住本次运行声明了什么、实际选择了什么；释放时结束对应依赖保留 |
| 事件空间与位置 | `EventNamespace` 的运行域与空间编号；`EventScope` 节点的 `provenance`、`parent` | 空间用于分区，父链用于范围选择，来自其他运行域的标识会被拒绝 |
| 监听与执行记录 | `RawListener` 的名称、空间、编号、类型、位置、`owner`、`generation`、`kind`、选项和回调；`ListenerOccurrence` 的调用状态 | 一项登记对应独立身份、所属运行和处理角色，`once` 与尚未结束的调用在这份记录上协调 |
| 资源范围与清理 | `Generation` 的 `owner`、`gate`、`sealed`、取消信号、`barrier`、`result`；`Effect` 的一次性清理和 `attachment` | 开放时接收资源，关闭只启动一次，多方可以等待同一结果 |
| 任务句柄 `TaskHandle<T>` | 完成通知、`EffectHandle`、任务标识 | 返回 `Arc<T>` 或 `TaskError`，任务清理归创建它的运行管理 |

### 3.1.6.5.2 索引与一致性约束

索引用来快速回答具体问题：按编号找实例、按位置找服务、按事件名找监听，或沿等待关系检查是否成环。每份索引由所属组件更新。

| 索引或集合 | 内部结构 | 用它回答什么问题 |
|---|---|---|
| 实例表 `Registry.residents` | `BTreeMap<FiberId, Arc<Fiber>>` | 某个实例在哪里，目前有哪些实例 |
| 服务声明、公开与候选目录 | 按名称或服务位置组织的 `HashMap` | 类型是否匹配，当前位置哪些服务已公开，哪些仍在准备 |
| 依赖索引 `DependencyIndex` | 服务位置到弱订阅列表 | 一个服务变化后，需要通知哪些消费者 |
| 事件名称与监听索引 | 名称到 `TypeId`；名称和命名空间到有序登记 | 同名事件类型是否一致，这次派发有哪些监听可选 |
| 事件检查索引 | 类型化检查及全事件独立索引 | 登记和派发需要经过哪些检查 |
| 资源表 `Generation.entries` | 按登记编号组织的 `BTreeMap` | 这个范围有哪些资源，怎样按相反顺序关闭 |
| 等待图 `WaitGraph` | 节点、边和出边索引 | 新等待会不会绕回自身，能中断哪条主动等待 |

修改每类记录时，使用它所属的同步对象。还有三个需要记住的寿命规则：事件名称与类型关联保留到运行域结束；已关闭资源组一直保持关闭；状态版本与配置版本各自变化，检查配置是否提交时使用 `config_revision`。

## 3.1.6.6 接口设计（必选）

### 3.1.6.6.1 接口覆盖与统一入口

cordis-rs 对外提供 Rust 类型、trait 和方法。调用方在进程内创建运行域、挂载插件并使用这些能力；网络接口可以再调用相应 Rust 接口。

本节说明谁发起操作、输入怎样进入框架、何时算完成，以及错误由谁处理。完整签名、功能开关和逐项行为从[统一 API 文档](rust-cordis-api/index.html)查阅。

| 原语 | 使用入口与配套 | 谁负责调用 |
|---|---|---|
| Plugin | 插件定义、准备结果、实例句柄、配置引用、更新控制及实例查询 | 作者实现插件；宿主或父插件挂载和管理；`Driver` 推进生命周期 |
| Context | 运行域、上下文、运行上下文、视图、扩展值及位置选择 | 宿主创建运行域；插件使用框架交付的运行入口 |
| Service | 依赖声明、发布控制、服务引用、租约、读写控制和实现切换 | 提供方发布；消费者声明依赖并调用 |
| Event | 事件定义、监听、选项、检查、路由、派发快照和续链 | 接收方登记；发送方选择路由和模式 |
| Effect | 清理句柄、资源组、任务、取消、归属转移和可选定时器 | 资源创建者登记；主动关闭或所属范围退出时执行清理 |

### 3.1.6.6.2 Plugin 协议

插件作者实现 `Plugin`，宿主或父插件负责把定义与配置交给框架。`prepare` 把 `Config` 转成 `Input`，`inject` 生成依赖声明，`apply` 接收 `PluginRunContext` 与准备后的输入，返回可在线程间调度的异步结果。

| 调用阶段 | 输入与结果 | 失败时怎样处理 |
|---|---|---|
| 准备插件 | 输入插件和配置，得到可挂载的 `PreparedPlugin` | 准备失败直接返回错误，此时没有新增实例 |
| 挂载实例 | `ctx.plugin(plugin, config).await` 校验配置并启动，返回 `FiberHandle` | 插件运行上下文创建受父级管理的子实例；根上下文创建独立实例；启动错误保留 `FiberFailure` |
| 更新或重启 | 句柄接收操作，返回状态或更新结果 | 配置版本过期返回 `StaleChange`；更新错误区分提交前、提交后和结果未知 |
| 退出实例 | `retire` 或 `dispose` 等待并返回报告 | 递归等待返回 `RecursiveWait`；驱动停止返回 `DriverStopped`；逐项清理错误保留在报告中 |

接收、进入 `Active`、配置正式提交和最终 `Disposed` 是不同完成点。调用方按自己需要的结果查询或等待，避免仅凭收到句柄就开始使用业务能力。

### 3.1.6.6.3 Context 协议

宿主用 `Runtime::new(tokio::runtime::Handle)` 创建运行域，再通过 `context()` 取得根入口。插件在 `apply` 中使用框架交给它的 `PluginRunContext`，使登记资源和服务访问对应这次运行。

| 操作 | 输入与结果 | 需要检查什么 |
|---|---|---|
| 克隆上下文 | `clone()` 共享运行域和当前视图身份 | 保留原有访问约束，旧运行结束后相应权限仍失效 |
| 派生上下文 | 输入扩展值、服务位置、事件空间或路由，得到新视图 | 有来源限制的操作返回 `Result`，拒绝其他运行域标识或错误服务位置 |
| 恢复弱来源 | 从 `WeakContext` 尝试恢复上下文 | 原运行访问失效时返回 `None` |
| 登记资源 | 通过 `PluginRunContext` 使用服务、监听和清理入口 | 由所属运行检查是否仍允许登记 |

完成一次克隆或派生，只说明入口已经建立。具体服务是否可用、资源是否可登记，仍由后续操作检查。

### 3.1.6.6.4 Service 协议

提供方调用 `provide` 登记服务，消费者在依赖中声明相应类型，再通过 `get` 取得 `ServiceRef`。业务调用经过 `call` 或 `call_async`，需要长期保留资源时取得租约。

| 操作 | 输入与结果 | 主要错误与完成含义 |
|---|---|---|
| 发布 | `provide<S>(Arc<S>)` 返回 `ServicePublication<S>` 或资源错误 | `InvalidName` 表示名称无效，`TypeConflict` 表示名称类型冲突，`Duplicate` 表示位置重复，`DependencyCycle` 表示依赖成环；初始化中的候选在提交后可注入 |
| 查找 | `get<S>()` 返回 `ServiceRef<S>` | `Undeclared` 表示依赖未声明，`Missing` 表示未取得服务，`InactiveContext` 表示运行入口失效 |
| 调用 | 将业务闭包或方法参数交给服务引用，取得业务结果 | 开始时重新检查有效性，调用期间保留资源；业务自身错误按服务契约返回 |
| 控制和保留 | 更新可用性、经过读写控制，或取得绑定发布的租约 | 控制链保留分类错误；租约释放后，对应关闭等待才可能继续 |

具体调用参数由服务的业务类型决定。普通值快照、一次受保护调用和长期租约，各自提供不同的寿命保证。

### 3.1.6.6.5 Event 协议

接收方通过 `on` 或 `once` 登记 `Listener<E>`；发送方提供事件参数、路由和派发模式。事件类型 `E` 约束名称、参数和返回值，框架负责选择和执行匹配监听。

| 操作 | 输入与结果 | 主要错误与完成含义 |
|---|---|---|
| 登记监听 | `on<E>(Listener<E>)` 返回清理句柄 `EffectHandle` | 名称无效返回 `InvalidEventName`，类型冲突返回 `EventTypeConflict`；候选何时公开遵守当前运行的提交规则 |
| 选择范围 | 输入当前运行域的命名空间、事件位置与路由 | 其他运行域的标识返回 `ForeignRuntime`，范围选择还遵守 `global` 规则 |
| 派发事件 | 传入 `E::Args`，按模式取得同步结果、异步结果、回答或处理链结果 | 检查拒绝、模式与监听角色不匹配、回调错误分别报告；回调失败保留登记身份 |
| 执行 `once` | 实际执行时领取一次资格 | 查询与过滤不消耗资格，多份快照也只允许一份成功领取 |

五种模式的完成条件见 [Event 原语](#31634-event监听登记范围选择与事件派发)。尤其是 `emit`，返回时异步处理仍可能继续；需要等待本次处理结束时，选用对应等待型接口。

### 3.1.6.6.6 Effect 协议

资源初始化使用 `effect` 或 `effect_async`，返回关闭动作；已有资源只需补充关闭动作时使用 `defer`。独立结束一组资源或启动后台工作时，分别使用资源组与 `spawn_task`。主动关闭或所属资源范围退出时，框架执行这些动作，并提供可以等待的结果。

| 操作 | 输入与结果 | 主要错误与完成含义 |
|---|---|---|
| 登记清理 | 输入初始化逻辑或一次性关闭动作，取得组或句柄 | 资源范围已经关闭时返回 `GenerationClosed`，登记失败的已取得资源仍由调用方处理 |
| 运行任务 | 输入返回 `T` 的 `Future`，取得 `TaskHandle` | 任务在清理登记成功后执行，结果为共享值或取消、panic、执行器停止等错误 |
| 等待关闭 | 通过 `EffectHandle`、任务句柄或所属实例等待 | 重复请求共享实际结果；`CleanupFailure` 保存具体清理失败；递归等待受到检查 |
| 转移责任 | 输入唯一的清理或子插件归属凭据 | 检查运行域、当前归属、关闭状态和关系是否成环 |

发出关闭请求后，资源还需要时间完成收尾。取消自己的等待，也不会重新执行已经开始的清理。需要确认资源结束时，等待对应的最终结果。

## 3.1.6.7 可观测设计（必选）

### 3.1.6.7.1 当前事实来源与输出

#### 3.1.6.7.1.1 状态查询与日志入口

需要排查插件为什么没启动、谁撤回了服务、哪项清理失败时，框架提供三类信息：实例当前状态、结构化日志，以及运行过程中产生的通知。

创建运行域时会准备 `LoggerState`、`ObservationHub` 和内建 `LoggerService`。日志记录保存序号、时间、名称、级别、参数及可选 `FiberId`。插件编号只用于关联，日志缓冲通过它不会持有插件实例。

#### 3.1.6.7.1.2 日志输出

日志支持名称、级别、格式化、有限缓冲及导出函数。导出函数在写日志时同步调用；捕获到 panic 后累计 `failed_exports`。需要慢速磁盘或网络输出时，适配器可以用有界队列交给后台任务，同时处理队列积压。

#### 3.1.6.7.1.3 运行变化通知

运行通知覆盖实例接收、状态变化、移除、服务与监听变化、派发完成和日志。`ObservationHub` 按过滤条件为观察者分别安排异步回调，某个观察者很慢或出错时，主操作继续按自己的结果完成。

同一导出路径再次进入相同 Hub 会停止递归导出。通知采用尽力分发，需要确认事实时可以再查询当前状态；持久队列和无损重放由接入方提供。

#### 3.1.6.7.1.4 采集方式与输出责任

| 想了解什么 | 从哪里取得 | 接入时怎样使用 |
|---|---|---|
| 插件状态和失败 | `FiberSnapshot`、`InternalPlugin`、`InternalStatus`、观察记录 | 用实例编号、版本和运行编号定位，收到通知后可回查当前状态 |
| 服务与监听变化 | `InternalService`、目录元数据、监听元数据、观察记录 | 变化时刷新；需要完整账本时定期与目录核对 |
| 日志与导出失败 | `LoggerService`、`LogRecord`、导出函数、`failed_exports` | 使用框架缓冲与格式化，适配器处理脱敏及磁盘或远端保存 |
| 调用来自哪里 | 调用和定义上下文、`TraceContext`、`Traceable` | 按显式来源接入追踪，调用方组织 span、采样和网络上报 |
| 有多少实例仍在等待 | 按状态分组的运行时快照、`missing_dependencies` | 采集方确定查询周期和告警阈值 |
| 当前有多少监听 | `event_listeners` | 采样目录，跨命名空间汇总由采集方组织 |
| 业务延迟、吞吐和错误率 | 调用入口计时及业务结果 | 插件或调用方定义统计口径；当前观察记录没有通用操作耗时 |

接入观测后端时，需要控制积压、限制输出量，并处理敏感数据。记录中只保留排查需要的信息，避免携带完整配置、凭据、敏感事件参数，以及会延长实例寿命的多余强引用。

可靠审计和持久上报使用明确的存储协议。观测后端故障不会改变已经提交的插件状态。

实现入口：[logger.rs](../crates/cordis/cordis-rs/src/logger.rs)、[observation.rs](../crates/cordis/cordis-rs/src/observation.rs)、[event/internal.rs](../crates/cordis/cordis-rs/src/event/internal.rs)。

## 3.1.6.8 DFX设计（必选）

本节说明性能、并发、可靠性和可维护性等工程质量要求。重点看框架已经提供什么，以及接入方还需要在哪些条件下验证。

| 维度 | 框架怎样处理 | 还需要关注什么 |
|---|---|---|
| 性能 | 按服务位置、事件名称和空间查找，只通知相关依赖；共享引用减少复制 | 分别测量监听数、依赖数、处理链深度与并发负载，业务回调耗时单独统计 |
| 并发一致性 | 服务与监听一起发布，登记与关闭共用门禁，配置检查版本，异步返回后复核 | 覆盖发布、关闭、更新与取消同时发生的情况，多实例查询按逐项采样理解 |
| 可靠性 | 清理只执行一次，初始化候选有回收路径，失败保留分类，关闭可以等待 | 清理错误汇总后仍要处理，执行器需要保持运行直到收尾完成 |
| 恢复 | 服务变化后重查依赖，重启或配置更新可以重新执行初始化 | 内存状态随新 `apply` 重建，跨进程业务恢复依赖持久化服务 |
| 内存和资源 | 弱引用避免目录与运行域循环持有，日志使用有限缓冲 | 长期持有派发快照、`EventNext` 或租约会延后资源回收；框架没有通用硬内存配额 |
| 调度与负载 | 队列安排相关后续执行，任务通过显式登记接入清理 | 部分队列和命令通道无界，调用方需要控制并发、积压和入口流量 |
| 类型和输入 | 配置准备与依赖校验，名称类型检查，服务位置检查，事件检查保持类型 | 用户代码仍可能写外部系统，同进程插件需要遵守信任与取消约定 |
| 等待 | 分别检查服务依赖、资源归属和实际等待图 | 业务锁、原生线程及外部系统等待由对应模块分析 |
| 故障处理 | 在指定准备、回调和清理位置捕获可展开 panic，并返回分类错误 | `panic=abort`、进程崩溃、系统终止及不返回的原生代码由执行环境处理 |
| 维护 | 五个原语按职责展开，公开签名由源码生成，测试与生产代码分目录 | API 或行为变化时，同步行为审查、模块说明、生成结果和回归 |

性能结果需要和测量场景一起阅读：一次 API 调用的耗时、完整业务吞吐和长时间运行内存，回答的是不同问题。测量程序位于 `scripts/cordis_api_audit/performance_compare.py`；每次运行需记录工具链、特性、源码基线与场景。历史测量结果保存在忽略目录或 CI 制品，不随本 MR 提交。

上下文、命名空间和服务位置帮助组织同一进程中的访问。插件仍在进程内运行，代码隔离和权限限制需要相应执行环境。原生加载器的构建兼容与信任检查，具体见加载器章节。

## 3.1.6.9 资产兼容设计（必选）

插件能够继续编译，只是兼容检查的一部分。配置格式、事件参数、执行顺序和退出行为发生变化，也可能要求使用方调整代码。这里按受影响对象说明需要一起保持的约定。

| 哪类内容变化 | 需要核对什么 | 怎样确认兼容 |
|---|---|---|
| Rust 接口 | 关联类型、`Send/Sync`、错误类型、可见性和功能开关 | 同时检查编译与行为，方法名相同也可能有不同执行语义 |
| 事件契约 | 名称、Rust 类型、参数和结果、模式、默认路由及公开时机 | 使用方共享契约并验证派发时序，同名不同类型仍会冲突 |
| 服务与配置参数 | 字段、必填要求、枚举分支及可用性判断 | 提供方和调用方一起检查新旧输入及错误处理 |
| 配置文件和业务数据 | 配置转换器、加载树和业务存储格式 | 对应模块维护版本与迁移；进程内编号和引用在恢复时重新建立 |
| 运行规则 | 状态变化、依赖触发重跑、`Keep`、`once`、回答判定、清理及取消 | 重跑相关时序与生命周期回归 |
| 原生插件映像 | 编译器、依赖版本及加载协议 | Rust 动态对象受构建兼容约束，按加载器检查结果重编译和挂载 |
| 调用方对外接口 | 如何把框架状态转换成界面或网络结果 | 保留等待、配置提交、业务完成和清理错误之间的区别 |

## 3.1.6.10 配置设计（必选）

### 3.1.6.10.1 构建与运行配置

配置分两类：Cargo 功能开关在编译时决定包含哪些配套；插件配置、事件路由和日志选项在相应接口调用时生效。下表分别说明默认值和生效时机。

| 配置项 | 控制什么 | 当前默认值 | 什么时候生效 |
|---|---|---|---|
| Cargo `default` | 默认启用哪些可选模块 | 空集合 | 编译时确定 |
| Cargo `loader` | [3.6.1 官方加载器](#316361-官方加载器loader)使用的配置树、加载计划和运行中条目管理 | 关闭 | 启用功能后重新编译 |
| Cargo `timer` | 框架管理的计时功能 | 关闭 | 编译时启用相应 Tokio 计时依赖 |
| Cargo `environment` | dotenv 与变量展开工具 | 关闭 | 编译后由调用方显式使用加载工具 |
| Cargo `loom-tests` | 并发模型验证入口 | 关闭 | 测试构建时使用 |
| `Plugin::Config`、`Input` | 插件自己的配置和准备输入 | 插件定义 | 启动时准备，更新通过审核后形成新配置版本 |
| `UpdateDecision` | 保留当前运行或重启 | 没有当前控制结果时走重启路径 | `Keep` 还需依赖要求兼容 |
| `EventRouting` | 一次派发覆盖哪些监听位置 | `Broadcast` | 通过派生上下文影响相应派发 |
| `EventNamespace`、`EventScope` | 事件空间与空间内位置 | 根入口使用空间 0 和根位置 | 创建或派生后使用，标识来源需要匹配运行域 |
| `ListenerOptions` | `global`、`priority`、`once`、`prepend` | 依次为 `false`、`0`、`false`、`false` | 每次登记时固定，参与选择、排序和一次性领取 |
| `LoggerConfig` | 可选日志名称与级别 | 未设置时继承现有规则 | 日志上下文与导出器共同决定有效输出 |
| 日志缓冲容量 | 内存中保存多少条日志 | 1000 条 | `set_buffer_size` 立即调整，超限淘汰旧记录，0 关闭缓冲 |
| `LogExporterOptions` | 颜色、长度、级别映射和格式器 | `colors=0`、`max_length=10240`、两个空映射 | 登记导出器时使用，后端输出由适配器负责 |

### 3.1.6.10.2 配置更新与资源提交

一份配置从输入到生效，需要经过解析、审核和提交。`ConfigValue` 保存原类型对象及显式投影，`ConfigCodec` 负责解析原始输入并提供只读表示，同时检查结果是否对应插件的 `Input`。

配置控制按预览、启动和更新阶段执行，通过内部配置处理链组织。解析期间创建的候选资源进入配置资源组，随结果一起接受或丢弃。

预览只取得解析结果，目标实例的配置和资源保持原状态。实际更新通过当前运行的控制回调，并核对配置版本后，才替换 `PluginPayload`；候选被拒绝或失效时，关闭它的资源组。

`Keep` 提交新的准备输入，已有 `ConfigRef` 可以读取最新配置；需要重新运行时，先结束旧配置关联的资源，再用新输入初始化。配置提交成功与新运行启动成功分别确认。

日志环境变量、依赖等待超时、全局限流和熔断等策略，需要调用方使用框架入口组合。cordis-rs 当前内核没有约定这些产品配置的名称、默认值或阈值；它们的生效方式由接入方明确。

## 附录 A 实现与验证依据

### A.1 可运行示例

| 目的 | 源码与命令 |
|---|---|
| 宿主执行环境、运行域、挂载与关停 | [design_runtime_architecture.rs](../crates/cordis/cordis-rs/examples/design_runtime_architecture.rs)；`cargo run --locked -p cordis-rs --example design_runtime_architecture` |
| 准备、启动和正常退出 | [design_minimal_plugin.rs](../crates/cordis/cordis-rs/examples/design_minimal_plugin.rs)；`cargo run --locked -p cordis-rs --example design_minimal_plugin` |
| 五组原语的常用组合 | [design_plugin_primitives.rs](../crates/cordis/cordis-rs/examples/design_plugin_primitives.rs)；同名 cargo example |
| 实例和运行代次 | [design_plugin_lifecycle.rs](../crates/cordis/cordis-rs/examples/design_plugin_lifecycle.rs)；同名 cargo example |
| 父级挂载、子级重启与级联清理 | [design_child_plugins.rs](../crates/cordis/cordis-rs/examples/design_child_plugins.rs)；`cargo run --locked -p cordis-rs --example design_child_plugins` |
| 父级运行期间整体替换子实例 | [design_child_replacement.rs](../crates/cordis/cordis-rs/examples/design_child_replacement.rs)；`cargo run --locked -p cordis-rs --example design_child_replacement` |
| 每会话独立事件空间 | [design_session_events.rs](../crates/cordis/cordis-rs/examples/design_session_events.rs)；同名 cargo example |
| Subtree / TargetAndAncestors | [design_event_routing.rs](../crates/cordis/cordis-rs/examples/design_event_routing.rs)；同名 cargo example |

正文片段分别演示宿主接入、提供服务或使用服务，完整类型与运行环境在对应示例文件中。每行右侧注释说明具体操作，正文继续解释执行过程、错误和资源寿命。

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
