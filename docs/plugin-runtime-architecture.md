# cordis-kernel 运行时设计

## 1. 文档目标

本文是 CodeAgent 自研 `cordis-kernel` 的主设计与 Rust 实现依据，定义生命周期、资源所有权、并发提交规则和公共 API。运行时使用应用提供的 Tokio 执行器，服务端启动入口与运行插件直接依赖本 crate。

本文只描述插件运行时的核心语义。具体协议、存储、调度、配置和进程管理能力属于可选扩展，不属于核心架构。

### CodeAgent 实现归属

`kernel/cordis-kernel/` 直接按本文实现自研版本。Kernel、动态插件管理器、Worker / WASI Host 和存储通过各自的内建插件接入。Cargo 包名为 `cordis-kernel`。服务端直接使用本包。模块关系见 [CodeAgent 开发视图](codeagent-architecture.md#372-开发视图)。

运行时包拥有单 Fiber 生命周期、资源登记和就绪观察。服务端启动入口负责注册清单、启动配置、持有跨 Fiber 的控制句柄并按依赖协调排空和关停。业务插件之间通过公开 Service 协作。应用编排选择并固定 Turn 能力，管理插件发布动态路由，宿主负责实际实例。`Fiber` 代次用于进程内资源生命周期，产品软件版本和可恢复调用绑定由应用层管理。

## 2. 系统定位

插件运行时为应用提供以下能力。

- 准备和加载插件
- 按服务依赖启动插件
- 追踪插件的运行状态
- 发布和解析服务
- 通过事件进行类型化通信
- 按作用域控制事件可达性
- 为资源分配明确的清理责任
- 在同一运行身份上更新插件
- 在必要时以新的运行身份替换插件
- 提供只读的运行时观察结果

运行时不负责定义具体业务。业务能力通过 Plugin 和 Service 接入。

## 3. 核心设计原则

### 3.1 插件行为与运行身份分离

Plugin 是可复用的行为定义。Fiber 是该行为的一次运行身份。一个 Plugin 可以有多个 Fiber，一个 Fiber 只属于一个运行时代。

### 3.2 生命周期控制权显式交付

Runtime 负责维护已准入 Fiber 的一致性。应用通过 FiberHandle 控制某个非根 Fiber。句柄交付表示准入已完成，应用用 `dispose` 明确请求结束 Fiber。丢弃句柄只释放持有的引用，已交付的 Fiber 持续驻留直至显式终止。

### 3.3 上下文是 Runtime 的视图

Context 是对同一个 Runtime 的轻量视图。Context 携带当前 Fiber 和几个相互独立的语义轴，不代表通用的父子容器层级。

### 3.4 依赖按精确位置解析

Service 通过 ServiceName 和 ServiceRealm 的组合定位。服务缺失时不回退到其他 Realm。这样可以使服务隔离、多租户和资源边界具有可验证的语义。

### 3.5 观察不驱动协议

日志和运行时观察只报告已经发生的协议事实。观察者不能否决生命周期提交，不能触发回滚，也不能替代完成信号。

### 3.6 资源必须有所有者

每个资源登记都必须同时登记对应的清理责任。资源注册、清理和手动释放之间需要保持单次归属，避免资源可见但无人负责清理。

## 4. 总体架构

```mermaid
flowchart TD
    App[应用] --> Runtime[Runtime]
    Runtime --> Root[根 Fiber]
    Runtime --> Registry[Registry]
    Runtime --> Services[Service Store]
    Runtime --> Events[Event Store]
    Runtime --> Logger[Logger]
    Runtime --> Observe[Observation Hub]
    App --> Context[Context View]
    Context --> Spawn[Plugin Spawn]
    Spawn --> Plugin[Plugin]
    Plugin --> Fiber[Fiber]
    Fiber --> Effects[Generation-owned Effects]
    Context --> Scope[Event Scope]
    Context --> Realms[Service Realms]
    Loader[可选 Loader Plan] --> Spawn
    Timer[可选 Timer] --> Effects
```

核心由 Runtime、Context、Fiber、Service、Event、Registry、Effect、Logger 和 Observation 组成。Loader 和 Timer 是可选的叶子能力，不能反向改变核心生命周期语义。

## 5. Runtime 与 Context

### 5.1 Runtime

Runtime 是一个完整的运行时实例，拥有共享状态及永久根归属。根 Fiber 由根 Context 和根 Scope 表示。只有已准入的插件 Fiber 分配控制句柄，并计入 Registry 和运行时驻留快照。

Runtime 负责：

- 维护 Registry
- 维护 Service publication
- 维护 Event listener
- 分配 Fiber 和 ServiceRealm 的内部身份
- 维护日志和观察状态
- 协调生命周期提交和依赖收敛

Runtime 不应自动拥有所有应用组件的销毁责任。应用通过 FiberHandle 显式组织跨 Fiber 的生命周期。

Runtime 不提供全局 shutdown，也不因 Context 或 FiberHandle 被丢弃而级联销毁所有 Fiber。应用需要自行保存 FiberHandle，并按应用策略执行终止和等待。

### 5.2 Context

Context 是 Runtime 的不可变视图。它包含：

| 组成 | 作用 |
|---|---|
| current Fiber | 标记当前操作的归属和资源注册者 |
| isolate | 为每个 Service 选择 ServiceRealm |
| Scope | 决定 Scoped Event 的可达范围 |
| intercept | 叠加 Service 的局部配置 |

Context 的派生操作只修改明确指定的轴。派生历史不产生额外的生命周期、授权、服务 fallback 或事件路由含义。

```mermaid
flowchart TD
    R[Runtime] --> C0[根 Context]
    C0 --> C1[改变 isolate]
    C0 --> C2[改变 Scope]
    C0 --> C3[增加 intercept]
    C1 --> C4[只改变 Service placement]
    C2 --> C5[只改变 Event reachability]
    C3 --> C6[只改变 Service configuration]
```

### 5.3 Service isolation

`isolate` 是 ServiceName 到 ServiceRealm 的映射。

```text
(ServiceName, ServiceRealm) → Service publication
```

每次派生可以：

- 为一个 Service 创建新的私有 Realm
- 将多个 Context 显式映射到同一个 Realm
- 保持其他 Service 的映射不变

ServiceRealm 是 Runtime 内部的不透明位置身份。它不具有父子层级、文本名称或 fallback 规则。

### 5.4 Event Scope

Scope 只控制 Event 的可达性。Scoped Event 通常可以到达目标 Scope、自身祖先 Scope 和全局监听器，但不会到达兄弟或后代 Scope。

Scope 不代表：

- Fiber 父子关系
- Service placement
- 生命周期所有权
- 授权关系
- Context hierarchy

## 6. Plugin、PreparedPlugin 与 Fiber

### 6.1 Plugin

Plugin 是可复用的行为定义，至少包含：

- Plugin identity
- Source configuration 类型
- Runtime input 类型
- Prepare error 类型
- Apply error 类型
- Service dependency 声明
- Apply 行为

Plugin 的 apply 行为只能通过提供的 Context 使用运行时能力。

### 6.2 PreparedPlugin

插件进入生命周期之前，先完成输入准备。

```mermaid
flowchart LR
    Config[Source configuration] --> Prepare[Plugin.prepare]
    Prepare -->|失败| PrepareError[准备错误]
    Prepare -->|成功| Input[Prepared input]
    Input --> Seal[PreparedPlugin]
    Seal --> Spawn[Context.spawn]
    Spawn --> Admission[生命周期准入]
```

prepare 阶段不应创建 Fiber、发布 Service、注册 Event、创建 Effect 或产生 Registry residency。只有 spawn 的准入阶段才可以创建运行时生命周期状态。

### 6.3 Fiber

Fiber 是一个插件运行时代的生命周期对象。Fiber 保存：

- Fiber identity
- Plugin identity
- 当前状态
- 当前有效 input
- 当前依赖目标
- 当前 generation
- 资源清理责任
- 失败信息
- Registry residency

Fiber 状态包括：

```text
Loading → Active | Pending | Failed | Unloading
Active → Unloading
Pending | Failed → Loading | Unloading
Unloading → Loading | Pending | Disposed
```

Unloading 表示代次清理或终止收尾。终止请求使 Fiber 在清理后进入 Disposed，依赖丢失进入 Pending，重新应用则进入 Loading。`Failed` 只能在失败 generation 完成回滚后公开。`Disposed` 只能在终止清理和 Registry unlink 完成后公开。

Failed Fiber 会停留在当前 SemanticTarget 上。同一目标的重复通知不会自动重试，只有显式 restart 或目标真正发生变化时才允许再次进入加载流程。

### 6.4 FiberHandle

FiberHandle 是应用控制一个非根 Fiber 的句柄。

主要操作包括：

- `ready` 等待当前稳定状态
- `wait_state` 被动等待状态发布
- `restart` 使用当前已提交 input 重新应用
- `update` 提交新的 PreparedChange，并保留 Fiber identity
- `era_swap` 结束旧 Fiber，再创建新的 Fiber identity
- `dispose` 结束 Fiber 并等待终止清理

生命周期仲裁器推进已提交目标的收敛。`ready` 等待该目标稳定，`wait_state` 按 revision 等待状态更新。

FiberHandle 不等于 Fiber 的所有权。Runtime 和 Registry 负责保持已准入 Fiber 的驻留，应用负责保留需要控制的 FiberHandle。

普通 spawn 不建立跨 Fiber 的生命周期父子关系。spawn origin 只记录创建来源，不产生子 Fiber 自动跟随父 Fiber 销毁的规则。

## 7. 生命周期与收敛

### 7.1 准入

spawn 依次完成：

1. 校验 PreparedPlugin
2. 分配 Fiber identity
3. 建立 spawn origin
4. 解析依赖和服务目标
5. 发布 Registry residency
6. 运行 apply 或进入 Pending
7. 等待当前目标稳定
8. 交付 FiberHandle，或清理未交付的 Fiber

准入可在当前目标稳定为 Active、Pending 或 Failed 时交付句柄。提交前取消释放准备输入。提交后由框架负责将句柄交付给仍在等待的调用方，或自动终止未交付的 Fiber。

### 7.2 Service convergence

依赖不是一次性查找结果，而是 Fiber 的 SemanticTarget 的一部分。

```mermaid
sequenceDiagram
    participant Provider as Service provider
    participant Store as Service store
    participant Index as Dependency index
    participant Fiber as Dependent Fiber
    participant Apply as Apply generation

    Provider->>Store: 发布或撤回 Service
    Store->>Index: 记录精确 Realm 变化
    Index->>Fiber: 找到受影响 Fiber
    Fiber->>Fiber: 重建 SemanticTarget
    alt 依赖完整
        Fiber->>Apply: 启动或重新应用
        Apply-->>Fiber: Active
    else 依赖缺失
        Fiber->>Apply: 清理当前 generation
        Apply-->>Fiber: Pending
    end
```

Fiber 需要收敛到当前目标，而不是只响应单次通知。服务在 apply 或 unload 期间发生变化时，最终结果必须基于最新目标重新计算。

### 7.3 生命周期仲裁

每个 Fiber 有一个逻辑生命周期仲裁器。

- 同一 Fiber 同时只推进一个生命周期操作
- restart、update、dispose 和 provider drift 必须串行化
- provider drift 可以合并到最新目标
- terminal closing 后拒绝新的未提交操作
- 仲裁器不应跨用户回调或任意 await 持有操作系统锁

## 8. Service 与依赖

### 8.1 Service

Service 是带语义名称的运行时能力。Service publication 至少包含：

- ServiceName
- ServiceRealm
- Service value
- 发布 Fiber
- 可选的有效性检查
- publication occurrence
- 对应的 generation-owned cleanup

### 8.2 InjectSpec

InjectSpec 声明 Fiber 启动所需的 Service。它是生命周期前置条件，不是构造函数参数，也不是通用对象查找。

依赖满足时，Fiber 可以执行 apply。依赖缺失时，Fiber 进入稳定 Pending，并记录缺少的 Service。

### 8.3 Service intercept

intercept 是 Service 所有的配置层。多个 Context 的 intercept 按确定顺序叠加，由 Service 自己解释和合并。

intercept 不承担：

- Event middleware
- Service isolation
- 生命周期控制
- 授权
- 事件路由

## 9. Event 与 Scope

### 9.1 Event

Event 是 Runtime 内的类型化通信契约，包含：

- Event name
- Args 类型
- Output 类型
- Listener compatibility contract
- Routing 方式

同一 Runtime 中，同名 Event 应绑定兼容的契约。

### 9.2 Listener role

监听器角色决定其完成语义。

| 角色 | 作用 |
|---|---|
| Observer | 接收通知，不产生查询答案 |
| Responder | 返回查询结果或明确未响应 |
| Mapper | 转换 waterfall payload |
| Around | 包裹后续处理并控制进入和退出 |

### 9.3 Dispatch

运行时只需要少量稳定的 dispatch 原语：

- 有序通知
- 并行通知
- 查询与响应
- 带必需尾部的 waterfall

每次 dispatch 都显式携带 Routing。Listener registration 是一个可被 claim 的 occurrence。移除、once 消费和调用之间必须竞争同一个 occurrence，确保回调最多按规则执行一次。

```mermaid
sequenceDiagram
    participant Emitter as Event emitter
    participant Store as Event store
    participant Scope as Scope router
    participant Listener as Listener occurrence
    participant Callback as Callback

    Emitter->>Store: dispatch(Event, Routing, args)
    Store->>Scope: 计算可达 Scope
    Scope->>Listener: 检查角色与路由资格
    Listener->>Listener: claim occurrence
    Listener->>Callback: 调用并等待完成
    Callback-->>Emitter: 返回完成结果或失败
```

## 10. Effect 与资源清理

### 10.1 Generation ownership

每次 apply 创建一个 generation。资源在 generation 打开期间登记，由该 generation 拥有清理责任。在 Loading 阶段登记的 Service 和监听是候选，apply 成功后统一对外可见。

```text
Fiber
└── Generation
    ├── Service publication
    ├── Event listener
    ├── Timer operation
    ├── Cooperative task
    ├── Logger exporter
    └── Pure effect
```

使用其他 Fiber 的资源不会转移清理责任。资源总是在登记它的 generation 关闭时被清理。

### 10.2 Gated publication

资源注册必须是原子的。

```text
检查 generation gate
→ 登记资源 occurrence 和对应 cleanup
→ Active 代次立即发布，Loading 代次在 apply 成功时发布
→ 释放内部同步
→ 发送观察信号
```

如果 generation 已关闭，资源和 cleanup 都不能发布。如果注册与关闭并发，最终只能有两个结果之一：关闭获胜且资源不可见，或注册获胜且恰好有一个 cleanup。

### 10.3 清理规则

generation 关闭时：

- 领取所有尚未释放的资源
- 按逆提交顺序清理
- 清理失败被隔离和记录
- 继续清理后续资源
- 等待终止屏障完成
- 不因调用者取消等待而停止框架拥有的清理

手动 dispose 和自动 cleanup 竞争同一个精确 claim。胜出的路径执行一次清理，失败的路径不能重复清理。

## 11. 更新与替换

### 11.1 同 Fiber update

```mermaid
flowchart LR
    Change[PreparedChange] --> Policy[Update control]
    Policy -->|否决或预提交失败| Keep[保留旧 input 和 generation]
    Policy -->|允许| Commit[提交新 input]
    Commit --> Close[关闭旧 generation]
    Close --> Apply[应用新 generation]
    Apply --> Same[保留 Fiber identity]
    Apply --> Failed[新 generation Failed]
```

update 具有以下语义：

- 输入必须是已准备且一次性的候选值
- 预提交否决不会改变当前配置
- 提交后新配置成为权威配置
- apply 失败属于新的生命周期结果
- Fiber identity 和 Scope 保持不变。新输入的依赖声明发生变化时，重新计算精确 Service 依赖边

Update control 只能由框架在 update 操作中调用。消费者可以注册控制策略，但不能把它当作普通 Event 主动 dispatch。era replacement 不经过同 Fiber update control。

### 11.2 Era replacement

Era replacement 是 identity-breaking 操作。

1. 提交结束旧 Fiber 的操作
2. 完整关闭旧 generation
3. 解除旧 Fiber 的 Registry residency
4. 创建新的 Fiber identity
5. 在同一事件父作用域创建新的 Scope，并重算依赖边
6. 重新解析并应用插件
7. 交付新的 FiberHandle
8. 让受影响依赖者收敛到最终目标

旧 Fiber 未完成终止前，不应创建新的 successor Fiber。

## 12. Registry residency

Registry 负责 Runtime 对 Fiber 的强驻留和可寻址性。Registry residency 不等于：

- 应用拥有 Fiber 生命周期
- FiberHandle 的存在
- Plugin 的父子关系
- Scope 继承
- Service 依赖

Registry 需要保证：

- 已准入 Fiber 在终止 unlink 前保持驻留
- 同一 Fiber 只有一个有效 residency claim
- successor 可复用同一插件名称，但拥有独立 FiberId 与驻留记录
- 旧 claim 的释放不会误删新 allocation
- 用户对象析构不在 Registry 同步区间内执行

## 13. Loader Plan

Loader 是可选的声明式加载层，不是 Runtime Service，也不是长期自更新的配置拥有者。

```mermaid
flowchart LR
    Source[声明式 source] --> Builder[LoadPlanBuilder]
    Builder --> Validate[校验并冻结]
    Validate --> Plan[不可变 LoadPlan]
    Plan --> Resolver[同步 PluginResolver]
    Resolver --> Prepared[PreparedPlugin]
    Prepared --> Spawn[Context.spawn]
    Spawn --> Outcome[每个 entry 一个 LoadOutcome]
```

Loader Plan 需要支持：

- 不透明 EntryId
- EntryGroup 的结构化排序
- 插件 key 和 source config
- disabled 条件
- Service dependency declaration
- Service placement policy
- 同步 target resolution
- 每个 entry 的独立结果
- 已获取 FiberHandle 的交付和回滚

Loader 的结构关系只负责加载顺序，不代表 Fiber parenthood、Service Realm、Scope ancestry 或生命周期 ownership。

一次 LoadPlan 执行是 partial operation。某个 entry 失败不会把已经完成的其他 entry 自动回滚为一个整体事务。Loader 只对已经取得但尚未交付的 FiberHandle 执行反向、尽力完成的交付回滚。

## 14. Logger 与 Runtime Observation

### 14.1 Logger

Logger 是 Runtime 的基础观察能力，不必作为普通 Service 参与依赖收敛。

Logger 负责：

- Runtime-local 序号
- 通道和严重级别
- 过滤
- exporter registration
- exporter 隔离
- 递归安全
- attempt-all fan-out

Exporter 的失败不能改变 Runtime 生命周期协议。

### 14.2 Observation

Observation 只记录已经提交的协议事实。可观察记录包括：

- Fiber residency
- Fiber state
- Service visibility
- Listener registration
- Event dispatch completion

Observation 不拥有：

- veto
- rollback
- lifecycle completion
- durable audit
- replay
- ordering authority

Runtime snapshot 是当前状态的只读视图，不承诺全局线性化瞬间。

Observation delivery 是脱离源 Fiber 的 best-effort、parallel、attempt-all 分发。观察分发失败或缺少可用执行器时，不改变已经提交的生命周期、Service、Event 或清理结果。

## 15. 失败、取消与并发

### 15.1 失败边界

生命周期结果和错误至少分为：

- prepare failure
- resolver failure
- dependency pending（稳定状态，不属于错误）
- apply failure
- update veto
- cleanup failure
- terminal disposal failure
- Loader handoff failure

错误应保留操作、Plugin、Fiber、generation 和 Service dependency 的上下文。

### 15.2 取消规则

提交前取消不改变 Runtime 状态。提交后取消只能放弃调用者等待，不能停止框架拥有的生命周期完成工作。

### 15.3 自等待拒绝

Fiber 不得等待自身的 ready、wait_state、restart、update、era swap 或 dispose。系统应在提交前拒绝这种递归等待，避免生命周期死锁。等待图记录 Fiber、资源清理和各次事件回调。若回调等待或关闭屏障加入时形成环，运行时用 `RecursiveWait` 结束环中可中断的等待。已提交的生命周期操作与清理职责继续执行。

### 15.4 同步区间

同步区间只保护内部 bookkeeping。以下行为不能发生在锁或关键区间内：

- 用户回调
- await 或 future poll
- 资源清理
- 观察分发
- 用户对象析构
- 重新进入 Runtime

## 16. 架构不变量

1. Context 派生只改变明确指定的语义轴。
2. Service resolution 只访问精确的 ServiceRealm。
3. Service isolation 与 Event Scope 相互独立。
4. Plugin prepare 不创建生命周期状态。
5. 只有已准入的 Fiber 才能拥有 Registry residency。
6. 每个已提交资源恰好有一个 cleanup owner。
7. generation 关闭后不能再接收新资源。
8. update 保留 Fiber identity。
9. era replacement 创建新的 Fiber identity。
10. Registry residency 不等于应用生命周期所有权。
11. Event listener 的 claim 保证 occurrence 的单次消费语义。
12. Observation 不改变 Runtime 协议结果。
13. 提交后取消不能阻止框架完成已提交操作。
14. 用户代码和析构不能在内部同步区间执行。
15. Loader 的结构关系不推导生命周期和服务关系。

## 17. 可选扩展边界

领域能力、时间调度、声明式加载、存储、进程管理、指标和追踪都可以建立在本架构之上，但不属于核心运行时。

扩展必须通过 Plugin、Service、Event、Effect 和 Context 语义接入，不应修改核心对象之间的所有权关系。

## 18. 典型场景

### 18.1 插件启动

```text
Plugin.prepare
→ PreparedPlugin
→ Context.spawn
→ Service target resolution
→ Active 或 Pending
→ FiberHandle delivery
```

### 18.2 服务出现

```text
Service publication
→ exact Realm update
→ dependent Fiber discovery
→ target recomputation
→ apply
→ Active
```

### 18.3 服务消失

```text
Service withdrawal
→ dependent Fiber discovery
→ generation cleanup
→ Pending
```

### 18.4 配置更新

```text
new source input
→ prepare
→ precommit policy
→ commit
→ generation replacement
→ same Fiber identity
```

### 18.5 插件替换

```text
era swap request
→ old Fiber disposal
→ new Fiber allocation
→ fresh Scope and dependency edges
→ new FiberHandle
```

## 19. Rust 公共接口

`cordis-kernel` 在 `kernel/cordis-kernel/` 实现，运行模块直接依赖本 crate。公开接口使用本 crate 定义的 Rust 类型。内部 Registry、调度队列、锁、执行任务和类型擦除容器保持私有。下面是接口签名与行为规范，业务插件及应用装配以此为准。

### 19.1 Runtime、Plugin 与准备输入

```rust
use std::future::Future;

pub trait Plugin: Send + Sync + 'static {
    type Config: Send + Sync + 'static;
    type Input: Send + Sync + 'static;
    type PrepareError: std::error::Error + Send + Sync + 'static;
    type ApplyError: std::error::Error + Send + Sync + 'static;

    fn name(&self) -> &str;
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError>;
    fn inject(&self, input: &Self::Input) -> InjectSpec;
    fn apply(
        &self,
        ctx: ApplyContext,
        input: &Self::Input,
    ) -> impl Future<Output = Result<(), Self::ApplyError>> + Send;
}
```

| 接口 | 输入及返回 | 行为 |
|---|---|---|
| `Runtime::new(executor: tokio::runtime::Handle) -> Runtime` | 接收应用提供的 Tokio 句柄 | 建立独立的 Registry、根 Context 及默认 Service Realm。应用须保持执行器运行至所有插件清理完成 |
| `Runtime::context(&self) -> Context` | 返回根 Context 的只读归属视图 | 可派生 Scope、Realm、拦截配置并发起挂载。资源登记需要有效 ApplyContext |
| `Runtime::snapshot(&self) -> RuntimeSnapshot` | 返回只读状态 | 包含 Fiber 标识、状态、当前代次及缺失依赖等摘要。采样不推进生命周期 |
| `PreparedPlugin::prepare(plugin, config) -> Result<PreparedPlugin<P>, PrepareError<P>>` | 消费配置，持有插件与准备后的输入 | 运行 `prepare` 和依赖声明，校验名称和依赖描述。准备值只能提交一次 |
| `Context::spawn(prepared).await -> Result<FiberHandle, LifecycleError>` | 消费准备值 | 启动并等待首次收敛。Active、Pending 或 Failed 都可交付句柄，准入或交付失败通过错误返回 |

`Plugin::apply` 可使用 `async fn` 实现。运行时只在内部队列和类型擦除边界封装可发送 Future。插件名称可被多个实例使用。FiberId 和运行时内部记录用于区分实例，应用可在注册清单按产品身份限制重复挂载。

### 19.2 Fiber 控制与状态观察

| 接口 | 行为 |
|---|---|
| `FiberHandle::id()`、`state()` | 返回进程内 FiberId 和最新 FiberSnapshot。快照包含状态、revision、当前 GenerationId、缺失依赖和错误摘要 |
| `ready().await` | 等待已提交操作及最新依赖目标收敛，返回 Active、Pending、Failed 或 Disposed 的稳定快照 |
| `wait_state(after_revision).await` | 被动等待 revision 增加。已终止时返回最终快照；调用方按 revision 处理可能合并的中间状态 |
| `restart().await` | 保留 FiberId，按当前已提交输入重跑 apply。旧代次清理后启动新代次 |
| `prepare_update::<P>(config)` 与 `update(change).await` | 以原插件实例准备候选，并绑定 FiberId 和当前配置 revision。提交时校验类型与配置 revision，经更新控制批准后更换输入，保留 FiberId |
| `era_swap(prepared).await` | 终止旧 Fiber 并等待清理，随后准入 successor 并返回新 FiberHandle。旧句柄仍指向已终止对象 |
| `dispose().await` | 请求终止并等待关闭屏障。并发或重复终止共享终态，清理错误随终止报告返回 |

公开返回类型约定如下。生命周期操作以 `LifecycleError` 表示无法提交或完成。准入、更新和重启后稳定的 `Failed` 由快照表示。终止清理中的单项失败由 `DisposeReport` 汇总，成功进入 `Disposed` 后仍保留报告。

```rust
impl FiberHandle {
    pub async fn ready(&self) -> Result<FiberSnapshot, LifecycleError>;
    pub async fn wait_state(&self, after_revision: u64)
        -> Result<FiberSnapshot, LifecycleError>;
    pub async fn restart(&self) -> Result<FiberSnapshot, LifecycleError>;
    pub fn prepare_update<P: Plugin>(&self, config: P::Config)
        -> Result<PreparedChange<P>, PrepareUpdateError<P>>;
    pub async fn update<P: Plugin>(&self, change: PreparedChange<P>)
        -> Result<FiberSnapshot, LifecycleError>;
    pub async fn era_swap<P: Plugin>(&self, prepared: PreparedPlugin<P>)
        -> Result<FiberHandle, LifecycleError>;
    pub async fn dispose(&self) -> Result<DisposeReport, LifecycleError>;
}
```

`FiberSnapshot` 至少包含 `fiber_id`、`plugin_name`、`state`、单调递增的 `revision`、`config_revision`、可选 `generation_id`、缺失依赖列表和最近失败摘要。`DisposeReport` 包含最终快照与该次终止清理错误。ID 是绑定 Runtime 实例的进程内不透明值。

FiberHandle 可克隆，丢弃任意句柄均无生命周期副作用。旧句柄在 Disposed 后仍可读取终态。可查询状态与命令控制按句柄归属校验。PreparedChange 在被提交或拒绝后消费，同一份准备值不能被重放。

### 19.3 Service、Event 与资源登记

```rust
pub trait Service: Send + Sync + 'static {
    const NAME: &'static str;
}

pub trait Event: Send + Sync + 'static {
    const NAME: &'static str;
    type Args: Clone + Send + Sync + 'static;
    type Output: Send + Sync + 'static;
}
```

| 接口 | 契约 |
|---|---|
| `InjectSpec::require::<S>()`、`optional::<S>()` | 将类型化依赖声明绑定到 Context 对该 Service 所选择的 Realm。缺失必需依赖进入 Pending。可选依赖的出现、撤回或替代触发重新收敛 |
| `ApplyContext::on_update(control)` | 为自身 Fiber 登记代次所属的更新控制。控制器按登记顺序执行，可在提交前拒绝候选。没有控制器时允许更新 |
| `Context::new_realm::<S>()`、`with_realm::<S>(realm)` | 创建私有 Realm 或将派生视图明确映射到同一位置。跨 Runtime 或 Service 类型不匹配的 Realm 被拒绝 |
| `Context::try_service::<S>() -> Result<Arc<S>, ServiceLookupError>` | 精确读取当前可见的发布。已取得的 Arc 可仍存活，生命周期敏感操作通过 Service 的关闭检查或应用执行租约拒绝旧调用 |
| `Context::child_scope()`、`with_scope(scope)` | 创建子作用域或切换派生视图。禁止引用其他 Runtime 的 Scope |
| `Context::with_intercept::<S>(config)` | 派生 Service 局部配置，Service 负责在固定顺序解释结果 |
| `ApplyContext::provide::<S>(Arc<S>)` | 登记代次所属服务，返回可主动撤回的资源句柄 |
| `ApplyContext::listen::<E>(options, listener)` | 登记 Observer、Responder、Mapper 或 Around 监听器，设置路由作用域、优先级及 Once 策略 |
| `ApplyContext::observe(filter, observer)` | 登记随当前代次清理的只读观察。Loading 代次未公开前和退役后的记录可丢弃 |
| `ApplyContext::effect(cleanup)` | 登记一次性异步清理，返回 `EffectHandle`。清理接收一次调用机会，并将结果交给代次清理报告 |
| `ApplyContext::is_cancelled()`、`cancelled().await` | 读取或等待当前代次撤销信号。终止、重启、更新或依赖漂移需要结束旧代次时通知回调 |
| `EffectHandle::dispose().await` | 领取指定 occurrence 的清理，或等待已领取的清理完成。重复调用取得同一结果 |
| `Context::emit::<E>()`、`emit_parallel::<E>()`、`query::<E>()`、`waterfall::<E>()` | 各操作显式接收 Routing 与事件参数。waterfall 还接收必需终端回调 |

同一 Runtime 中，首次成功登记的 Service 或 Event 名称与 Rust TypeId 绑定，随后同名登记必须使用相同类型。Service 和 Event 分别维护名称空间。Service 以 `(ServiceName, ServiceRealm)` 唯一定位，每个位置只允许一个发布。Event 以名称和 Rust 类型匹配，角色与 dispatch 方式不匹配时不参与。需要向多个消费者广播的 Args 由运行时克隆，Output 仅由对应查询或 waterfall 使用。

返回的资源句柄绑定精确 occurrence。显式释放与代次关闭竞争同一清理权，丢弃资源句柄保留代次的清理责任。ApplyContext 可派生服务和作用域视图，代次身份及注册权限保持不变。过期上下文登记资源返回 `GenerationClosed`。已开始且由框架等待的回调必须接收代次取消信号，注册发起异步任务时应把取消与等待登记为其清理动作。

## 20. 内部模块与并发实现约束

| 模块 | 内部职责 |
|---|---|
| `runtime`、`context` | 创建 Runtime、根 Context 与派生轴，校验各类句柄归属，持有执行器入口 |
| `plugin`、`lifecycle` | 准备输入、Fiber 控制、更新和终止，维护同一 Fiber 的串行操作与状态观察 |
| `registry` | 强驻留、Fiber 身份和精确 unlink。保存可用于查询的状态摘要 |
| `service` | 类型化发布、Realm 解析和反向依赖索引，按精确位置通知受影响 Fiber |
| `event` | Event 类型登记、Scope 路由、监听 occurrence 和派发 |
| `effect` | 代次登记闸门、清理领取、逆序清理与关闭屏障 |
| `observation` | 状态快照、协议事实、日志过滤及观察分发 |
| `loader` | 可选加载计划及按 entry 的交付。计划解析与业务插件包管理由调用层组织 |

### 20.1 状态、提交与取消

| 操作或事件 | 线性化点 | 稳定结果 |
|---|---|---|
| spawn 准入 | 写入 Fiber 驻留及首个依赖目标 | Active、Pending 或 Failed。调用方在取得控制权前取消时由运行时负责清理未交付实例 |
| Service 发布、撤回 | 对精确位置提交 occurrence 或条件撤回 | 提交后通知索引。重复通知合并到最新目标，不重复应用同一个失败目标 |
| apply 成功 | 同步确认代次仍有效且目标未漂移，公开资源并发布 Active revision | 目标变化时清理本次候选并重新收敛 |
| apply 失败 | 完成候选代次清理，确认错误仍对应当前目标 | Failed。同一目标可通过显式 restart 重试 |
| update | 更新控制通过后提交新输入与配置 revision | 新输入成为权威，旧代次退出后运行新输入。apply 失败保留新输入和 Failed 状态 |
| dispose | 将终止请求写入仲裁器并关闭接纳 | 等待代次清理并解除驻留后发布 Disposed。重复调用读取相同终态 |
| era swap | 旧 Fiber 接受终止请求 | 旧 Fiber 清理后创建新身份。旧实例一旦终止，候选失败由调用方根据结果决定后续装配 |

Service 发布和监听登记在 Loading 代次内先登记为候选，供该代次记录清理责任。只有 apply 成功且依赖目标仍有效时，对其他 Fiber 一并可见。运行时在提交前检查整个候选集合的发布冲突。任一冲突使候选整体回滚，保留既有发布。Active 代次中的后续登记在同一提交区间发布 occurrence 和清理责任。重复发布同一位置、类型不匹配或注册时关闭闸门，均以显式错误拒绝。

SemanticTarget 使用当前配置 revision、依赖位置和实际发布 occurrence 形成可比较快照。检测到变更后，仲裁器在短同步区间领取工作，锁外执行用户回调，回锁时核对 revision 与代次后提交。任何清理、Future 轮询、日志导出和用户对象析构都在锁外运行。生命周期回调通过任务上下文携带当前运行操作身份，嵌套调用可形成等待关系时在提交前拒绝自等待和已知的等待环。

调用 Future 在提交前取消时释放未提交输入。提交后运行时保有操作与清理任务。运行时通过一次性交付回执区分已准入和已接管。若 spawn 或 era swap 的新句柄尚未被接管，回执随等待 Future 丢弃会触发新 Fiber 的终止。旧 Fiber 已提交的终止继续完成。update、restart 和 dispose 的等待者退出后，框架继续推进本次已提交的结果。

### 20.2 派发、终止及错误

`Routing::Scoped(scope)` 按目标 Scope、祖先、全局监听收集候选。`Routing::Global` 只选择全局监听。候选按优先级降序、注册序号升序稳定排序。有序通知按序尝试，通知错误记录在结果中。并行通知等待已启动分支并按候选顺序汇总。查询按序调用 responder，首个明确响应结束查询，首个 responder 错误中止查询，全部未响应返回空结果。waterfall 顺序执行 Mapper，由 Around 包裹后续，必需终端缺失时拒绝派发。普通监听可处理多次不同派发，Once 监听在回调前领取唯一 occurrence。注销和领取并发时，注销阻止尚未领取的回调，已领取回调按登记的取消与结束约束收束。

终止请求提交时立即封闭代次登记闸门并触发取消。仲裁器可在运行 apply 期间接收终止或依赖变更信号，清理任务在同一 Fiber 内串行推进。进入关闭流程时先撤回对外可见的 Service 与监听，再在锁外等待受管回调收束并领取逆序清理。通过 Effect 登记的后台任务在各自清理动作中取消并等待。单项错误被记录，其他资源继续清理。生命周期完成信号须等待相应清理屏障。应用的停机预算由服务端执行，预算超限时报告未完成状态，由进程监督策略处理。

| 错误类别 | 调用方可据此采取的动作 |
|---|---|
| 无效标识、来源不匹配、类型冲突、重复发布 | 修正装配描述后重新请求 |
| `GenerationClosed`、终止中、失效的 PreparedChange | 重新获取当前对象或版本，旧上下文停止登记 |
| 更新拒绝、自等待或可检测的等待环 | 退回调用方重新编排，无提交状态变化 |
| apply 失败 | 读取 Failed 快照，记录来源错误，按显式 restart 或依赖变化重新执行 |
| 清理失败或任务 panic | 保留操作、Fiber、代次和来源错误并继续框架负责的其他清理。使用 panic unwind 时隔离用户任务 panic，panic abort 由进程监督处理 |

服务端关停先关闭接纳、排空 Turn，再按依赖反向顺序对自己持有的 FiberHandle 调用 `dispose`，最后释放 Runtime 与执行器。若启动或装配被取消，服务端装配对象将已挂载句柄交接给执行器逆序清理，并持有本机实例锁直到收尾。Runtime 单体存活期间，根 Context 的销毁或 FiberHandle 的丢弃均不会触发全局关停。

## 21. 实现测试场景

测试通过可控通知、屏障及受控 Tokio 时钟驱动并发顺序，并断言状态及清理次数。

- 同一插件产生两个独立 Fiber。丢弃一个句柄后仍驻留，显式终止后才解除对应驻留。
- 必需 Service 缺失时 Pending。同一 Realm 发布使其 Active，撤回后回到 Pending；其他 Realm 的同名发布不影响目标。
- apply 失败时，候选对其他 Fiber 不可见，清理完成后才观察到 Failed。并发依赖漂移使旧候选清理后收敛至最新目标。
- update 保留 FiberId，配置冲突在提交前拒绝，已提交配置的 apply 失败保留新配置。era swap 等待旧资源清理后产生新 FiberId。
- 提交前取消不留状态。提交后取消等待仍可观察到终态。接收方未接管的启动句柄触发运行时清理。
- Scope 路由、Once 竞争和注销与调用并发符合消费次数约定。清理失败不影响其他资源收尾，自等待在提交前报错。
