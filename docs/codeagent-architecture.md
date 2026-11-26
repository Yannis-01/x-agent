# CodeAgent 架构设计

本文定义 CodeAgent 的 Agent 内核、插件扩展、运行时协作、多消费端接入、持久化恢复和上游特性接入方案。它是目标架构设计，不代表现有代码已实现全部能力。



## 1. 文档说明

### 1.1 目的

本文描述 CodeAgent 平台的目标系统架构，作为模块划分、接口设计、实现评审和后续扩展的共同依据。设计目标是以最简 Agent 内核维持通用执行闭环，其余模型、工具、会话、策略、执行和接入能力通过插件或插件组合提供。

### 1.2 范围

本文覆盖服务端插件宿主、Agent Kernel、插件接口与管理、会话和任务状态、事件与恢复、客户端协议、消费端接入及部署边界。具体 UI 视觉设计、某个 Provider 的完整实现、云基础设施选型和产品功能需求不在本版范围内。

### 1.3 目标读者

面向架构师、Runtime/插件开发者、消费端开发者、平台运维和安全评审人员。

### 1.4 术语

| 术语 | 定义 |
|---|---|
| Kernel | 最小 Agent 内核，维持输入、模型请求、能力调用、结果回传和结束状态的执行闭环。 |
| Plugin | 通过宿主公开接口注册或提供能力的组件。 |
| Plugin Host | 管理插件发现、初始化、能力注册、调用路由和卸载的运行时。 |
| Turn | 一次处理输入的执行单位，包含零到多次模型请求和工具调用，直到完成、失败或取消。 |
| 持久事实 | 可用于恢复会话/任务的已提交数据，例如消息、工具结果和审批决定。 |
| 实时事件 | 面向在线观察的增量信号，例如 token chunk、心跳和进度。 |
| 消费端 | TUI、Web、Desktop、Welink、Pet 等通过协议使用 Agent 服务的应用。 |
| Cordis Runtime | 进程内 Rust 插件运行时。由 CodeAgent 在 `cordis-kernel` 自研实现。负责 Plugin / Fiber、Service、Event 和运行代次资源清理。 |
| 动态插件管理器 | 由 `cordis-kernel` 托管的 `PluginManagerPlugin`，在应用层负责插件包校验、版本、容器选择和能力路由。动态能力通过 Worker 或 WASI 宿主接入。 |
| 插件运行容器 | 承载动态插件代码的边界，可为 WASM Runtime 或独立 Worker 进程；不等同于 Cordis Fiber。 |

## 2. 架构目标与约束

### 2.1 架构目标

- 保持 Kernel 小而稳定，降低新增能力对核心循环的影响面。
- 通过版本化插件接口接入 Provider、Tool、Context、Policy、Storage、Executor、Orchestration 和 Protocol 能力。
- 支持多个同级消费端连接同一服务端实例，并保持一致的会话与执行状态。
- 明确插件生命周期、调用治理、事件语义和持久化恢复责任。
- 允许上游 Agent 的独立能力通过插件或 Adapter 快速引入；核心语义变化走正式架构演进。

### 2.2 非目标

- 不将任意第三方插件视为可信代码；隔离等级需按部署和威胁模型确定。
- 不因支持多客户端连接就默认具备多租户、跨实例调度或高可用能力。
- 不允许插件绕过宿主访问控制并直接改写其他模块的权威状态。
- 不要求首版同时实现所有插件类别；模块可按产品需求分阶段落地。

### 2.3 关键约束

| 约束 | 设计要求 |
|---|---|
| Kernel 边界 | 只保留执行闭环和最小 Plugin API，不绑定 UI、具体 Provider、数据库或执行环境。 |
| 插件兼容 | 插件声明 ID、版本、依赖和所需宿主 API 版本；不兼容时拒绝加载或显式降级。 |
| 权限边界 | 所有具副作用的调用经过宿主授权与策略检查。 |
| 状态一致性 | 权威持久化由可信内建状态插件按契约实现；状态迁移和恢复协调由应用层拥有；插件私有数据与平台会话事实分开。 |
| 故障处理 | 插件失败需隔离、报告并按能力关键性决定继续、回滚或终止 Turn。 |
| 接入协议 | 消费端依赖公开协议；客户端 SDK 是可选封装，不是服务端实现依赖。 |
| Rust 插件形态 | 可信内建能力可静态编译；第三方动态插件由管理器装载，优先使用独立进程或 WASM；不默认使用 Rust 动态库 ABI。 |

### 2.4 基线技术决策

目标基线为 **`cordis-kernel` + 最小 Agent Kernel + 可替换能力插件 + 单服务端多消费端**。服务端运行模块直接作为可信插件接入 `cordis-kernel`。动态插件由内建管理插件校验，交给 WASI 或 Worker 宿主运行。应用编排持有 Session、Turn 协调和恢复，消费端通过公开协议接入，可选用 SDK。

`PluginManagerPlugin` 负责签名和兼容校验、选版、路由与升级回滚。Worker Host 和 WASI Host 负责实例生命周期、健康与隔离，通过版本化宿主协议暴露能力。`cordis-kernel` 提供进程内插件生命周期与类型化协作。原生 Rust 动态库共享服务端权限和地址空间，Rust Trait 对象也无法提供稳定跨库 ABI，因此默认采用 Worker 或 WASI 分发第三方插件。

插件运行时的核心语义、生命周期状态、Fiber、Service、Event、Effect、Loader Plan 及资源清理规则见 [插件运行时架构设计](plugin-runtime-architecture.md)。本文件负责 CodeAgent 的产品级插件形态、应用层协调、动态插件管理、状态持久化和消费端接入。

### 2.5 架构决策过程与方案对比

本架构的选择优先满足四个条件：Agent 核心保持精简；可信内建能力保留 Rust 类型安全和 Cordis 生命周期管理；第三方插件具备可替换、可隔离的装载边界；单服务端多消费端下，Turn、持久化事实和插件版本行为保持一致。对比的是职责和运行模型，不要求所有能力都实现为独立插件。

| 决策点 | 备选方案 | 取舍与未选原因 | 采用方案 |
|---|---|---|---|
| 插件运行时 | 继续依赖上游 `cordis-core`；自研进程内核心；自研完整 Plugin Host | 上游依赖已有可用实现，演进受上游 API 约束。自研核心可独立演进，需要验证生命周期和并发语义。完整 Host 还需承担包管理、外部容器和产品策略，范围更大。 | 直接实现自研 `kernel/cordis-kernel/`，以其公开 API 作为统一入口。服务端直接使用自研运行时 |
| 插件代码分发 | 全部静态编译；Rust 动态库；独立进程；WASM | 静态编译易治理但不能独立安装第三方代码；Rust trait ABI 不稳定且进程内隔离弱；进程外需维护 RPC；WASM 需定义宿主 ABI 和能力边界 | 可信内建静态编译；第三方插件优先独立进程或 WASM，统一通过版本化协议接入 |
| 动态管理器归属 | Cordis Runtime 内；应用层；独立控制平面服务 | 放进 Cordis 会把签名、分发、权限策略和进程监督塞入通用运行时；独立控制平面对单服务端基线过重 | 应用层的 `PluginManagerPlugin` 由 `cordis-kernel` 直接托管，发布管理和路由 Service，由 Worker / WASI Host 执行外部实例操作 |
| 内置插件替换 | 所有内置实现固定；所有实现均可被任意插件替换；逐插件声明 | 全固定限制 Provider/存储等后端选择；全部开放会让安全关键策略和状态契约失去控制 | 逐插件由代码配置声明可替换性和允许实现集合；运行时只能在声明集合中选择并校验兼容性 |
| 状态与持久化 | 应用层直接绑定数据库；Cordis Runtime 保存权威状态；可信内建存储插件 | 直接绑定数据库降低后端可替换性；Cordis 是进程内运行时，不能提供崩溃恢复持久性 | 可信内建 Rust 插件提供类型化持久化能力。应用层拥有状态机、事务编排和恢复协调 |
| 服务端与消费端 | 每种客户端自带 Agent Runtime；客户端直连插件；共享服务端协议 | 客户端各自运行会造成状态分叉；直连插件绕过服务端权限和执行所有权 | 服务端持有执行事实和能力路由；TUI、Web、Desktop、Welink、Pet 等通过公开协议连接，SDK 可选 |
| 插件升级 | 停机替换；蓝绿；灰度；滚动；进程内热补丁 | 停机有中断；灰度需版本固定和观测；滚动要求多副本；原生热补丁依赖 ABI/卸载安全 | 蓝绿作为默认，灰度作为可选增强；多副本时再考虑滚动；资源或兼容性受限时停机；不默认使用原生热补丁 |

这些决策相互约束：动态管理器可以管理不同容器，但不能取代 Cordis 对进程内 Rust Plugin 的生命周期管理；可替换插件必须维持稳定 Service 契约；存储插件提供持久化实现，但不能获得应用层状态机控制权；插件升级时活动 Turn 固定版本，恢复时按持久化版本信息续跑或显式迁移。

## 3. 系统上下文与架构总览

### 3.1 系统上下文

CodeAgent 服务端为消费端提供 Agent 执行能力。消费端提交输入、控制操作并订阅事件；服务端管理执行状态，调用模型与工具插件，并通过存储、执行环境及外部服务完成任务。

### 3.2 架构原则

服务端运行模块统一由 `cordis-kernel` 托管，业务依赖使用类型化 Service。执行内核保留最小循环和控制规则，应用编排负责为每个 Turn 装配能力。进程入口、公共契约和协议类型为运行模块提供启动与编译边界。

### 3.3 核心架构方向：最简内核，插件化其余能力

CodeAgent 采用**最简 Agent 内核 + 插件化能力层**。内核只负责维持 Agent 执行所必需的机制：接收规范化输入、维护当前消息上下文、请求模型、识别模型输出、按需调用已注册能力、将结果交回模型并产出完成/失败/取消结果。以可用的模型接口作为最小运行输入，模型后端、工具、记忆和生产存储由能力接口接入。服务端运行模块作为 Cordis 插件发布能力，消费端通过公开协议调用。

Kernel 定义模型、工具等执行端口及预算、取消和错误语义。`cordis-kernel` 定义 Plugin 生命周期和 Service 发现，应用装配负责能力选择和版本固定。可信授权、状态和恢复插件通过公共契约协作，所有副作用均经过宿主授权。

这种边界比固定的“Runtime + 多个核心服务层”更偏向 Pi 的可复用内核与 DeepSeek Harness 的能力组合方式：内核尽量长期稳定，新增产品能力优先以插件交付；当发现多个插件都需要同一机制时，再将其抽象成 Plugin API，而不是立即扩张内核职责。

### 3.4 架构原则

1. **服务端拥有执行事实**：turn、工具副作用、审批结果和可恢复会话状态由服务端权威管理；消费端断线不自动取消任务。
2. **消费端同级、协议为边界**：TUI、Web、Desktop、Welink、Pet 等都是同级消费端，通过稳定协议接入。客户端 SDK 可选，负责封装连接、认证、请求和事件续订，不复制 Agent Runtime。
3. **可复用内核与显式编排分离**：Agent Runtime 实现模型循环和工具调用；编排器管理 turn 生命周期、并发、取消、恢复、子 Agent 与 workflow。
4. **扩展可组合，关键控制不可旁路**：Provider、工具、检索和上下文来源通过受控扩展点组合；权限、执行所有权和会话状态迁移由服务端控制。
5. **事实、实时信号和执行协调分别建模**：持久事件用于恢复和审计，实时事件用于消费端呈现，协调状态记录任务所有权及恢复方式。
6. **先做单服务端闭环**：一个服务端实例支持多个消费端连接；多租户、集群调度和高可用需另外设计，不能从多连接能力推导。

### 3.5 系统逻辑视图

目标架构以 `cordis-kernel` 为服务端进程内插件底座。凡拥有独立运行职责的服务端模块，均直接实现并运行于 `cordis-kernel` 的插件接口。进程入口负责创建 Runtime、读取启动配置并注册插件。公共契约、协议类型和纯工具库作为编译期依赖。多个消费端通过公开协议连接同一个服务端。

```mermaid
flowchart TB
  Clients["TUI / Web / Desktop / Welink / Pet"]
  subgraph Server["CodeAgent 服务端进程"]
    Boot["启动入口 · 创建 Runtime 并注册内建插件"]
    Runtime["cordis-kernel · Plugin / Fiber / Service / Event"]
    subgraph Builtins["直接运行在 cordis-kernel 上的可信内建插件"]
      Edge["接入插件 · 监听 / 请求接纳 / 停机"]
      App["应用编排插件 · Session / Turn / 恢复"]
      Kernel["KernelPlugin · 模型循环 / 工具调用 / 预算 / 取消"]
      Policy["授权插件 · 权限 / 风险 / 审批"]
      Model["模型 Provider 插件"]
      Tool["工具与执行器插件"]
      Memory["上下文与记忆插件"]
      Store["状态与持久化插件"]
      Manager["PluginManagerPlugin · 校验 / 选版 / 路由 / 升级回滚"]
      WorkerHost["Worker Host 插件"]
      WasiHost["WASI Host 插件"]
    end
    GuestWasi["第三方 WASI 组件 · 沙箱"]
    Boot --> Runtime
    Runtime -. 托管 .-> Edge
    Runtime -. 托管 .-> App
    Runtime -. 托管 .-> Kernel
    Runtime -. 托管 .-> Policy
    Runtime -. 托管 .-> Model
    Runtime -. 托管 .-> Tool
    Runtime -. 托管 .-> Memory
    Runtime -. 托管 .-> Store
    Runtime -. 托管 .-> Manager
    Runtime -. 托管 .-> WorkerHost
    Runtime -. 托管 .-> WasiHost
    Edge -->|会话与执行请求| App
    App -->|注入已选定的能力集合| Kernel
    App -->|状态读写与恢复| Store
    App -->|选择并固定动态能力版本| Manager
    App -->|选择 Provider| Model
    App -->|选择工具| Tool
    App -->|装配上下文| Memory
    Kernel -->|授权与审批| Policy
    Manager -->|实例与健康管理| WorkerHost
    Manager -->|实例与健康管理| WasiHost
    WasiHost -->|WASI 组件接口| GuestWasi
  end
  Clients -->|公开协议| Edge
  WorkerHost -->|版本化 IPC| GuestWorker["第三方 Worker 进程"]
```

虚线表示运行时托管，实线表示请求、Service 协作或宿主协议。应用编排把 Provider、工具、上下文等能力绑定到执行请求，Kernel 通过这些接口完成 Turn，插件管理器的管理接口由应用侧调用。工具副作用仍须通过授权门禁和受控执行路径。

`cordis-kernel` 是 CodeAgent 自研运行时。插件直接使用本包的 Plugin、Context、Service 和 Event 接口，行为与公共 API 以 [cordis-kernel 运行时设计](plugin-runtime-architecture.md) 为准。运行时 Cargo 包名为 `cordis-kernel`，源码目录为 `kernel/cordis-kernel/`。

#### 最小 Agent Kernel 与能力装配

`agent-loop` 中的执行核心可以独立实例化。提供输入和一个可用的模型接口后，即使没有工具、记忆、动态插件管理或持久化插件，也能构建基础上下文、调用模型、返回文本结果，并处理预算、取消与超时。独立测试可注入确定性的模型实现。在 Cordis 中可单独挂载 `TextKernelPlugin`。它发布只注入模型的纯文本服务，工具仍由默认空端口拒绝。服务端通过 `KernelPlugin` 发布带授权与持久化依赖的 `KernelService`，两种装配共用同一个执行核心。

| 能力 | 最小运行行为 | 服务端插件装配 |
|---|---|---|
| 模型 | 注入一个显式配置的可用模型实现 | 选择一个兼容的 Provider，可配置替换 |
| 工具 | 空工具目录，完成纯文本 Turn | 根据能力标识增加工具及执行适配，派发前通过统一授权 |
| 上下文与记忆 | 使用输入及必要的对话上下文 | TurnRunner 组装历史、输入和检索结果。记忆检索及排序可扩展，整体上下文构建器属于后续目标 |
| 策略与审批 | 未获得授权的副作用一律拒绝 | 可信授权插件统一做最终决策，插件可增强风险规则和审计 |
| 状态与恢复 | 独立执行可由调用方持有内存状态 | 生产通过可信存储插件提供持久化和恢复能力，存储未就绪时停止接纳依赖该能力的请求 |

应用编排为单选能力选择一个实现，为可组合能力明确顺序，并在 Turn 开始时固定选定实现及版本。能力替换和增强遵守代码配置、契约兼容与权限约束。新路由供后续 Turn 使用，在途执行按既定绑定排空。Kernel 保留模型循环、响应决策、工具调度、预算和取消的控制权。

配置了模型的本机服务通过 `SchedulerPlugin` 托管调度任务。插件发布就绪后，应用交付已经装配的静态模型、回环在线路由或原生 Worker 路由。主存储停止接纳或插件退役时，调度器停止领取新 Turn 并收束已开始的持久写入。服务停机和插件卸载共用同一排空结果。超时的实际任务继续持有数据目录实例锁，直至该任务结束。

#### 动态插件管理的插件化

`agent-plugin-manager` 提供 `PluginManagerPlugin`，由服务端启动入口作为可信内建插件注册，直接由 `cordis-kernel` 托管。它通过 `PluginManagerService` 向应用层提供包校验、启停、选版、能力路由、升级和回滚。Worker Host、WASI Host 作为同级插件负责实例创建、隔离、健康检查和清理，第三方代码在对应宿主边界执行。管理器自身的生命周期由 `cordis-kernel` 管理，软件版本随服务端发布。最小 Kernel 可以在未装配管理器时运行。

### 3.5.1 代码模块设计

代码模块按源码目录组织。本次将执行循环 crate `agent-kernel` 更名为 `agent-loop`，Cargo 依赖及 Rust 导入需同步更新；稳定 Service 名称不变。策略规则的公共 DTO 由领域契约拥有，`decide` 通过插件的 `PolicyRuleExt` 提供，调用方需显式导入该 trait。目录职责与 crate 归属见 [开发视图](#372-开发视图)。

| 目录 | 模块职责 |
|---|---|
| `docs/` | 架构、详细设计、接口契约和决策记录 |
| `app/` | 服务启动、公开 API 与组合根；负责选择、装配和消费插件服务 |
| `plugins/` | 八个业务域的能力实现，包括 Agent Loop、会话、授权、调度、动态插件管理、Worker/WASI 托管及持久化 |
| `kernel/` | 与 CodeAgent 业务无关的 Cordis 通用运行时 |
| `clients/` | 消费端和客户端 SDK。TUI 与 Web 连接同一个服务端 |
| `commons/` | 对外契约，以及本机凭据、签名包验证、活动计数和健康窗口等通用基础设施 |

策略规则与强制授权门禁统一归入 `plugins/agent-permissions-and-security/`；插件管理器归入 `plugins/tools-and-extensions/`，Worker、WASI 和执行适配归入 `plugins/infrastructure/`。公共服务接口统一放在 `commons/contracts/`，`app/` 通过这些接口装配和调用插件。

#### 3.5.1.1 插件能力与物理 Crate 实例

`agent-plugins-*` 不再作为一个待实现的总括模块。每类可替换能力对应独立
crate。目标由各模块直接实现 `cordis_kernel::Plugin`，通过类型化 Service 发布能力。第三方能力由 `PluginManagerPlugin` 与宿主桥接。

| 能力类别 | 物理 Crate | 当前状态 | 责任边界 |
|---|---|---|---|
| Provider | `agent-plugins-model` | 已落地 | 回环 OpenAI-compatible 文本模型、用量和错误规范化 |
| Provider 扩展 | `agent-plugins-provider-*` | 后续新增 | 各供应商独立 Crate，不能把供应商 SDK 写入 Kernel |
| Tool | `agent-plugins-tool` | 原生工具门禁已接入生产 | Tool Schema 描述、目录注册和显式处理器适配，副作用必须经过 Gateway 和 Executor |
| Memory / Retrieval | `agent-plugins-memory` | 已接入生产 | SQLite FTS5 Unicode61 记忆读写，按主体、工作区和会话检索，返回有预算限制的引用候选 |
| Policy 规则包 | `agent-plugins-policy` | 支持可信代码配置，默认未启用 | 风险规则建议实现，最终权限门禁仍由 `agent-capability-gateway` 强制 |
| Policy / Capability Gateway | `agent-capability-gateway` | 已落地 | 权限白名单、风险判断、审批绑定、过期和撤销 |
| Storage 适配 | `agent-storage-sqlite` | 已落地 | SQLite、事件、快照、备份、恢复、FTS5、消息和 Turn |
| Storage 扩展 | `agent-plugins-storage-*` | 后续新增 | 其它后端必须实现相同 Storage Trait 和恢复语义 |

各 crate 按实现需要依赖公共契约或基础设施。工具门禁和规则建议均有独立插件入口，前者用于生产，建议规则可由可信装配显式启用。运行模块通过公共契约协作。`agent-loop` 的执行核心使用能力端口，`KernelPlugin` 负责运行时接入。
新增插件 Crate 时，必须同步更新 Workspace、详细设计索引、依赖图和测试矩阵。

逐行 TUI 位于 `clients/tui`，通过 `agent-client-sdk` 访问公开协议。
Web 工作台位于 `clients/web`。Desktop、Welink 和 Pet 标记为**后续版本实现**，
可使用 `agent-client-*` 或 `clients/<name>` 独立拆分。

逻辑组件与物理 crate 使用一对多映射。设计中的 `agent-plugin-host` 逻辑职责目前由
`agent-worker-host`、`agent-executor` 和 `agent-wasm-host` 共同承载。Capability Gateway 已作为独立安全边界
落地为 `agent-capability-gateway`，供服务端和后续应用协调代码复用。

`agent-contracts` 只放跨 crate 稳定语义，不作为通用 `Any`/JSON 插件总线。Cordis Service 用于运行时能力依赖，Cordis Event 用于进程内类型化通知；持久事实和客户端续订事件由 状态/事件服务负责。网络边界使用版本化 DTO，不直接暴露内部 Rust 类型。

公共 Trait、应用层入口、Kernel 方法和客户端 API 见 [详细设计与接口契约](detailed-design-and-contracts.md) 与 [客户端与交互](client-and-interaction.md)。

### 3.5.2 可信内建 Rust 插件

#### 定义与信任边界

可信内建 Rust 插件是由 CodeAgent 项目维护源码、纳入服务端构建与发布、经过项目代码评审和依赖管理的进程内插件。它们静态编译进服务端，不通过插件包动态下载代码；运行时可以按 Profile 启用或停用已编译插件。这里的“可信”表示来源与发布链受项目控制，不代表插件可绕过授权、审批或资源限制，也不代表它具备独立的内存安全或故障隔离边界。

#### 内置插件清单

| 内置插件 | 主要职责 | 典型 Service / 能力 | 打包后是否可替换 | 关键边界 |
|---|---|---|---|---|
| Model Provider | 对接模型服务，适配请求、流式响应、用量和错误 | `ModelProvider` | 是，按代码配置开放替换 | 密钥由 Secret 能力注入；Provider 不负责 Turn 状态迁移 |
| 基础工具 | 提供文件、搜索、命令等可调用工具 | `ToolCatalog` / `ToolExecutor` | 按插件/工具逐项配置 | 所有副作用经过策略授权；工具 schema 校验不等于授权 |
| 上下文构建 | 组装提示词、会话历史和任务上下文 | TurnRunner 上下文组装、`MemoryService` | 当前可扩展检索和排序，整体构建器为后续目标 | 会话事实由持久化服务管理 |
| 检索与记忆 | 提供检索、记忆读写和上下文压缩能力 | `Retrieval` / `MemoryStore` | 是，按代码配置开放替换 | 持久化格式与迁移由对应存储契约负责 |
| 策略与审批 | 评估权限、预算和审批要求 | `Policy` / `Approval` | 首版不可被动态插件替换；后续若开放扩展必须新增安全 ADR | 最终调用门禁由服务端强制执行，插件不能自我授予权限 |
| 会话存储适配 | 实现会话、消息和分支的持久化 | `SessionCreator`、`SessionBranchWriter`、`SessionMessageReader` 等 | 当前按已装配的能力接口接入，整库替换为后续目标 | 生产默认由 SQLite 保证事务一致性 |
| 任务状态存储适配 | 保存 Turn、调用账本和 checkpoint | `TurnAdmissionStore`、`TurnLifecycleStore` 及独立审批、检查点和账本接口 | 当前按已装配的能力接口接入，整库替换为后续目标 | 恢复状态机与任务重新排队由应用层负责 |
| 执行器适配 | 接入受控本机执行后端 | `ExecutionBackend` | 首版仅本机；容器/远端属于后续扩展 | 高风险或不可信执行应落到独立容器/进程边界 |
| 观测与审计 | 输出日志、指标、追踪及审计记录 | `StorageTelemetryService`、`ToolTelemetryService`、持久审计 | SQLite 写事务和工具调用指标可在内部启动装配中注入出口。统一日志、追踪与审计替换接口为后续目标 | 持久审计沿用业务事务及脱敏规则 |

表中插件均随服务端产品包一起构建发布。“是否可替换”由代码中的插件描述/注册配置在打包时决定，定义该插件是否允许被另一个实现替代及允许的实现范围；运行时配置只能在代码开放的替换集合中选择，不能把不可替换插件改成可替换，也不能绕过接口兼容、权限和版本校验。替换指替换该插件的实现或后端，不代表从已发布包中移除其代码或动态加载任意 Rust 二进制。不同产品包可以通过代码配置形成不同的可替换能力集合。

内置清单描述目标能力。应用编排、授权门禁、动态插件管理和恢复协调的职责由各自的可信插件承接。插件身份与可替换性独立，关键安全门禁仍按代码策略启停和替换。可信存储插件直接由 `cordis-kernel` 托管。Session 创建、Turn 接纳与生命周期转换、持久事件读取及快照捕获均通过各自的类型化服务接入。SQLite 提供默认事务实现，并在隔离前复核恢复证据。存储边界见 [存储契约](detailed-design-contracts-protocols.md#43-store-traits)。

#### Cordis 接入与生命周期

内建插件通过明确的 Rust `Plugin` 实现和类型化契约接入 Cordis。插件用 `InjectSpec` 声明 Service 依赖；由 Cordis 管理 Fiber 创建、依赖收敛、Event 注册以及 apply generation 所拥有资源的清理。`ServiceRealm` 用于精确选择 Service 槽位，`Scope` 控制 Event 可达范围；二者均不能替代用户授权或安全隔离。Plugin/Fiber 的运行生命周期也不等同于插件软件版本管理。

应用启动时，`agent-server` 在 Rust 代码中按依赖顺序显式准备和挂载内建插件，Profile 决定可选能力及配置，Cordis 根据 `InjectSpec` 收敛依赖。Cordis Loader 是可选的进程内声明式装配工具。动态插件管理器另行生成签名包依赖和路由计划。停用或关闭时，应用层停止相关能力接纳新请求，等待或取消在途调用，再显式 dispose 对应 Fiber。Cordis 清理已登记的代次资源，数据库写入和命令执行等外部副作用由应用层协调。

#### 实现约束

- 默认最小权限：只通过注入的 Service 获取能力，不直接依赖全局进程状态。
- 插件错误使用明确的错误类型和故障策略；非关键插件可禁用并报告，关键依赖缺失则阻止相关能力启动。
- 长期任务、订阅和后台任务必须归属于明确 Fiber generation，并通过 Cordis 的资源注册机制管理。
- 插件配置与持久状态分开版本化；升级时由应用层执行迁移或拒绝不兼容配置。
- 所有副作用工具接受服务端授权、预算、超时、取消和审计约束；插件声明权限仅表达需求，不自动获得权限。

### 3.6 模块树

```text
CodeAgent
├─ 消费端与公开协议
└─ 服务端启动入口
   └─ cordis-kernel · 进程内插件运行时
      ├─ 接入插件 · 监听、请求接纳、停机
      ├─ 应用编排插件 · Session、Turn、恢复、能力绑定
      ├─ KernelPlugin · 最小 Agent 执行闭环
      ├─ 可信能力插件 · Provider、Tool、Memory、Policy、Storage
      ├─ PluginManagerPlugin · 安装、选版、路由、升级和回滚
      └─ 宿主与执行插件 · Worker Host、WASI Host、Executor
```

第三方 Worker 和 WASI 组件经宿主协议接入。公共契约和数据类型为各模块提供共享编译接口。源码目录、现有 crate 和规划模块见 [开发视图](#372-开发视图)。

### 3.7 4+1 视图模型

4+1 视图用于从不同角度描述同一套 CodeAgent 架构。逻辑视图说明职责和依赖关系，开发视图说明代码组织，进程视图说明运行时协作，物理视图说明部署位置，场景视图用典型请求验证这些视图能够闭合。

#### 3.7.1 逻辑视图

运行时托管关系、插件间协作及第三方隔离边界见 [§3.5 系统逻辑视图](#35-系统逻辑视图)。开发与评审时分别检查以下路径。

| 路径 | 组件顺序 | 职责与状态归属 |
|---|---|---|
| 启动与生命周期 | 启动入口 → `cordis-kernel` → 各插件 | Runtime 按依赖就绪情况管理 Fiber、Service、Event 和代次资源 |
| 请求与执行 | 消费端 → 接入插件 → 服务端路由 → 应用编排插件 → KernelPlugin | Edge 托管监听、代次接纳和停机。服务端组装 Axum 路由、认证和订阅入口。应用编排管理 Session、排队与可恢复状态 |
| 能力装配 | 应用编排 → 内建能力 Service 或 PluginManagerService → Turn 能力接口 | 应用层选择并固定版本，Kernel 通过明确接口调用 |
| 动态实例 | PluginManagerPlugin → Worker Host / WASI Host → 第三方组件 | 管理器负责选版与路由，宿主负责实例和隔离 |
| 恢复与事件 | Recovery → 存储契约与调用账本 → 应用状态机 → 客户端事件投影 | 存储保存持久事实，应用协调重建。Cordis Event 用于进程内通信 |

#### 3.7.2 开发视图

CodeAgent 以 `agent-server` 作为生产装配入口，以 `agent-app` 承担应用编排，以 `agent-loop` 承担模型与工具调用循环。跨模块稳定类型和公共接口见 [详细设计与接口契约](detailed-design-and-contracts.md)。

下图列出现有源码目录。根 `Cargo.toml` 管理已实现的 Rust crate。共享的数据库迁移、协议文件、Schema 和工具脚本分别位于根目录的 `migrations/`、`commons/contracts/proto/`、`commons/contracts/schemas/` 和 `scripts/`。

```text
CodeAgent/
├─ app/agent-server/                        # 进程启动、bootstrap、本机资源及协议接入
├─ plugins/                                # 按八个业务领域组织实现
│  ├─ context-management/                  # 会话、上下文及记忆
│  ├─ model-management/                    # 模型后端
│  ├─ tools-and-extensions/                # 工具及扩展包管理
│  ├─ execution-and-scheduling/            # Agent Loop、协调、恢复及调度
│  ├─ interfaces-and-services/             # 传输、持久事件读取及通知接入
│  ├─ agent-permissions-and-security/      # 最终授权、审批及策略
│  ├─ infrastructure/                      # 配置、存储、身份、维护与执行隔离
│  └─ observability/                       # 业务观测出口
├─ commons/
│  ├─ contracts/                           # L0 领域端口、Service、wire、Proto 及 Schema
│  ├─ agent-local-credentials/             # 本机凭据基础设施
│  ├─ runtime-activity/                    # 通用活动租约
│  ├─ runtime-health/                      # 通用健康窗口
│  └─ plugin-package/                      # 有界签名包验证基础设施
├─ kernel/cordis-kernel/                    # 通用 Cordis 框架的唯一实现
├─ clients/                                # SDK、TUI、Web 等消费端
├─ codeagent-plugin-tutorial/               # Cordis 框架教程和示例
└─ docs/                                   # 架构与详细设计
```

当前 26 个实现 crate 通过 package.metadata.codeagent 记录领域和逻辑职责，业务规划中的 28 个逻辑位置不等于实现 crate 数量。对外 HTTP 和原始事件 DTO 放在 commons/contracts/wire，SDK 通信实现仍放 clients/agent-client-sdk。完整目录、契约归属和可执行依赖规则见[插件目录与依赖边界](plugin-boundaries.md)。宿主可依赖实现构造器完成装配；插件间生产依赖统一指向公共契约。


##### 模块详细职责

以下按实际物理归属说明职责；业务逻辑视图、L0 契约与 Rust crate 不要求一一对应。

###### `app/`｜进程装配与协议接入

| 模块 | 详细职责 | 协作边界与状态 |
|---|---|---|
| `agent-server` | 启动和关闭本机服务，装配内核、状态存储、授权门禁和各类运行时。提供身份认证、HTTP API、SSE / WebSocket 事件传输及运维管理入口，接入 Turn 调度、恢复和副作用派发。 | 当前生产装配入口。把请求交给应用协调器和对应能力，向客户端提供快照与事件。 |

###### `plugins/`｜八个业务领域

| 业务域 | 模块 | 详细职责 | 协作边界与状态 |
|---|---|---|---|
| `agent-permissions-and-security` | `agent-approval` | 持久审批端口。 | 代次与资源由插件所有，通过公共端口协作。 |
| `agent-permissions-and-security` | `agent-capability-gateway` | 在能力调用前评估调用上下文、权限、风险和审批要求。处理审批与调用绑定、有效期和撤销，输出可执行、待审批或拒绝的决策。 | 生产授权门禁。规则包提供风险建议，服务端依据 Gateway 决策控制派发。 |
| `agent-permissions-and-security` | `agent-plugins-policy` | 封装可独立演进的风险规则实现，将工具调用特征转换为风险评估建议。 | 可信 Rust 启动器可显式装配规则，默认发行入口使用基础授权。规则可提高审批门槛或拒绝，最终授权归 `agent-capability-gateway`。 |
| `context-management` | `agent-plugins-memory` | 提供基于 SQLite FTS5 的记忆写入和检索，按主体、工作区和会话约束范围，按预算输出引用候选。 | 生产由 `SqliteMemoryPlugin` 通过 `MemoryService` 向 `TurnRunner` 提供能力。动态 `memory.rank` 接入候选排序。 |
| `context-management` | `agent-sessions` | 会话创建、分支、生命周期、删除、导出及读取端口。 | 代次与资源由插件所有，通过公共端口协作。 |
| `context-management` | `agent-turn-storage` | Turn 上下文、原子迁移和快照端口。 | 代次与资源由插件所有，通过公共端口协作。 |
| `execution-and-scheduling` | `agent-app` | 维护 Session 内存状态、Turn 串行队列和状态转换。处理 Turn 的入队、出队、暂停、恢复与取消，向服务端返回转换结果。 | 已实现并由服务端使用。服务端负责将协调结果接入持久化、外部请求和事件发布。 |
| `execution-and-scheduling` | `agent-background` | 后台维护、刷新、通知投递及监督的生命周期。 | 代次与资源由插件所有，通过公共端口协作。 |
| `execution-and-scheduling` | `agent-effects` | 副作用账本、产物派发、证明和排空。 | 代次与资源由插件所有，通过公共端口协作。 |
| `execution-and-scheduling` | `agent-loop` | 执行单个 Turn 的模型与工具调用循环，管理执行状态、停止条件、预算和用量，通过执行端口请求模型及工具能力。 | 本 crate 提供原生 `KernelPlugin`。执行核心支持独立文本模式，生产通过 `KernelService` 注入能力。Session 队列、审批决策与持久化由对应服务端插件处理。 |
| `execution-and-scheduling` | `agent-recovery` | 根据持久化状态生成恢复计划，识别待恢复或需要人工处理的 Session 与 Turn，并重建应用内存状态和队列。 | 服务恢复使用 `RecoveryService`。只读诊断由独立的 `RecoveryEvidenceService` 提供，故障与脱敏映射由应用侧处理。 |
| `execution-and-scheduling` | `agent-scheduler` | 调度任务的启动、停止及排空。 | 代次与资源由插件所有，通过公共端口协作。 |
| `infrastructure` | `agent-config` | 解析 YAML Profile，校验字段、插件配置和参数约束，比较配置变更，区分原地更新、重启等生效方式，并生成可发布的配置快照。 | 已实现。应用层决定何时激活或回滚配置，持久化由 SQLite 模块承担。 |
| `infrastructure` | `agent-executor` | 提供受控执行适配，处理本机 Worker 进程的启动、隔离资源、终止与回收，并衔接调用结果和副作用校验。 | 已实现本机执行相关适配。接收已完成授权的执行请求。 |
| `infrastructure` | `agent-identity` | Core 本机设备、令牌、nonce 与 CSRF。 | 代次与资源由插件所有，通过公共端口协作。 |
| `infrastructure` | `agent-maintenance` | 维护确认、停写、排空、快照及恢复接纳。 | 代次与资源由插件所有，通过公共端口协作。 |
| `infrastructure` | `agent-storage-sqlite` | 实现 Session、消息、Turn、领域事件、审批与调用账本的持久化，维护事务和事件序列。提供迁移、快照、备份、WAL 归档、恢复扫描与附件清理所需的存储操作。 | 生产通过 `PersistenceService` 装配 `SqliteStore`。恢复计划、定时调度和副作用派发由应用侧负责。 |
| `infrastructure` | `agent-wasm-host` | 使用 Wasmtime 加载经验证的 WASM / WASI 插件，建立宿主调用环境，约束插件可用资源，执行能力调用及健康探测。 | 已有生产接线。插件是否获准安装、启用和访问能力由应用层判定。 |
| `infrastructure` | `agent-worker-host` | 建立 Worker 本机通信和调用会话，处理握手、健康、截止时间、取消、故障分类及 Worker 断连后的调用状态。 | 已有生产接线。底层进程创建、资源限制和终止由执行器适配。 |
| `interfaces-and-services` | `agent-edge` | 本机传输的生命周期。 | 代次与资源由插件所有，通过公共端口协作。 |
| `interfaces-and-services` | `agent-events` | 持久事实读取与对外事件接入。 | 代次与资源由插件所有，通过公共端口协作。 |
| `interfaces-and-services` | `agent-notifications` | 对外通知收件箱端口。 | 代次与资源由插件所有，通过公共端口协作。 |
| `model-management` | `agent-plugins-model` | 将内核的统一模型请求转换为 OpenAI-compatible 请求，处理流式响应，归一化文本、工具调用、用量和错误。 | 已接入生产。应用层装配模型适配器并提供调用所需配置与凭据。 |
| `observability` | `agent-observability` | 工具及存储度量出口。 | 代次与资源由插件所有，通过公共端口协作。 |
| `tools-and-extensions` | `agent-plugin-manager` | 管理插件 Manifest、签名及兼容性校验、依赖解析、安装记录和版本状态。为能力路由选择版本，协调候选版本切换、排空、回滚与撤销。 | 生产由 `PluginManagerPlugin` 直接挂载，Worker / WASI Host 承担实例与调用执行。 |
| `tools-and-extensions` | `agent-plugins-tool` | 提供独立的工具描述和目录实现，维护工具名称、输入 Schema 和显式处理器绑定。 | 生产通过 `ToolGatewayPlugin` 绑定既有门禁。工具目录也可作为独立 Service 发布，调用仍经过授权及执行路径。 |

###### `commons/`｜公共契约与通用基础设施

| 模块 | 详细职责 | 协作边界与状态 |
|---|---|---|
| `agent-contracts` | 定义跨 crate 共享的标识、DTO、事件、错误、调用上下文和公共 Trait，包括 Session、任务状态及事件存储接口。 | 已实现。为内核、应用、插件与消费端共享业务语义，传输适配由相应协议模块提供。 |
| `agent-service-contracts` | 定义不携带具体实现的进程内 Service 句柄。 | 消费者依赖 L0，实例和代次由插件持有。 |
| `agent-wire` | 公共 HTTP 请求、错误和原始事件 DTO。 | 只依赖 serde/serde_json；宿主投影与 SDK 策略留在各自适配层。 |
| `agent-runtime-activity` | 共享接纳租约、暂停代次和排空机制。 | 通用机制，不依赖业务实现。 |
| `agent-runtime-health` | 共享健康窗口、基线和熔断机制。 | 通用机制，不依赖插件或服务端。 |
| `agent-plugin-package` | 有界 ZIP、摘要及 Ed25519 验证，私有字段保护验证结果。 | 通用机制；信任根选择、安装及路由归管理器。 |
| `agent-local-credentials` | 封装本机系统凭据库访问、短期设备令牌和受管服务凭据的读写，处理平台差异。 | 已实现，为客户端与服务端共用的本机适配。客户端读取凭据，服务端的启动与管理入口也使用此 crate 存取凭据。 |

###### `kernel/`｜通用 Cordis 框架

| 模块 | 详细职责 | 协作边界与状态 |
|---|---|---|
| `cordis-kernel` | 自研进程内运行时，实现 Plugin 准备与 Fiber 生命周期、类型化 Service 注册与依赖收敛、Event 作用域与分发，以及运行代际资源的归属、取消和清理。 | 已实现。服务端启动入口和运行插件直接依赖本包。 |

###### `clients/`｜消费端与接入支持

| 模块 | 详细职责 | 协作边界与状态 |
|---|---|---|
| `agent-client-sdk` | 为 Rust 消费端封装公开 API、认证、会话与 Turn 操作、审批、事件订阅与续订，以及插件和维护操作。 | 已实现，TUI 使用 SDK。Web 可直接按公开协议接入。 |
| `tui/`（`agent-client-tui`） | 提供逐行终端交互，发送请求、展示模型输出和事件，支持会话选择、Turn 控制和审批操作。 | 已实现，通过 SDK 连接服务端。 |
| `web/` | 提供浏览器工作台，展示会话、消息、Turn、审批和服务状态，处理浏览器连接认证、事件订阅及断线恢复。 | 已实现，通过 HTTP API 和 SSE / WebSocket 连接服务端。 |
| `desktop/` | 规划为桌面工作台，负责窗口交互、会话展示、系统通知以及审批和状态入口。 | 后续版本实现，通过公开协议接入，可选用 SDK。 |
| `welink/` | 规划为 Welink 消费端，将会话入口、消息、状态和审批通知适配到 Welink 交互。 | 后续版本实现，接入契约沿用服务端公开协议。 |
| `pet/` | 规划为轻量桌面伴随界面，展示运行状态和通知，并提供进入会话或处理待办的快捷入口。 | 后续版本实现，会话与 Turn 状态由服务端维护。 |

##### 关键编译依赖

下表根据当前 Cargo 清单列出工作区内的普通/构建依赖（包含可选的 Cordis 接入），不列外部库或测试夹具。插件通过 commons/contracts 协作，组合根选择具体实现。

| 源模块 | 工作区内直接依赖 |
|---|---|
| `agent-app` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-approval` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-background` | `agent-service-contracts`、`cordis-kernel` |
| `agent-capability-gateway` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-client-sdk` | `agent-contracts`、`agent-local-credentials`、`agent-wire` |
| `agent-client-tui` | `agent-client-sdk`、`agent-contracts`、`agent-local-credentials` |
| `agent-config` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-contracts` | 无 |
| `agent-edge` | `agent-edge-contracts`、`agent-runtime-activity`、`cordis-kernel` |
| `agent-edge-contracts` | `agent-runtime-activity`、`cordis-kernel` |
| `agent-effects` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-events` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-executor` | `agent-contracts`、`agent-plugin-package`、`agent-service-contracts`、`agent-worker-host-contracts`、`agent-worker-protocol`、`cordis-kernel` |
| `agent-identity` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-local-credentials` | 无 |
| `agent-loop` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-maintenance` | `agent-contracts`、`agent-runtime-activity`、`agent-service-contracts`、`cordis-kernel` |
| `agent-notifications` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-observability` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-plugin-manager` | `agent-contracts`、`agent-plugin-package`、`agent-runtime-health`、`cordis-kernel` |
| `agent-plugins-memory` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-plugins-model` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-plugins-policy` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-plugins-tool` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-recovery` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-runtime-activity` | 无 |
| `agent-runtime-health` | `agent-contracts` |
| `agent-plugin-package` | `agent-contracts` |
| `agent-scheduler` | `agent-service-contracts`、`cordis-kernel` |
| `agent-server` | `agent-app`、`agent-approval`、`agent-background`、`agent-capability-gateway`、`agent-config`、`agent-contracts`、`agent-edge`、`agent-edge-contracts`、`agent-effects`、`agent-events`、`agent-executor`、`agent-identity`、`agent-local-credentials`、`agent-loop`、`agent-maintenance`、`agent-notifications`、`agent-observability`、`agent-plugin-manager`、`agent-plugins-memory`、`agent-plugins-model`、`agent-plugins-policy`、`agent-plugins-tool`、`agent-recovery`、`agent-runtime-activity`、`agent-scheduler`、`agent-service-contracts`、`agent-sessions`、`agent-storage-sqlite`、`agent-turn-storage`、`agent-wasm-host`、`agent-wire`、`agent-worker-host`、`agent-worker-host-contracts`、`agent-worker-protocol`、`cordis-kernel` |
| `agent-service-contracts` | `agent-contracts`、`agent-runtime-activity`、`cordis-kernel` |
| `agent-sessions` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-storage-sqlite` | `agent-contracts`、`agent-runtime-activity`、`agent-service-contracts`、`cordis-kernel` |
| `agent-turn-storage` | `agent-contracts`、`agent-service-contracts`、`cordis-kernel` |
| `agent-wasm-host` | `agent-contracts`、`agent-plugin-package`、`agent-runtime-health`、`cordis-kernel` |
| `agent-wire` | 无 |
| `agent-worker-host` | `agent-contracts`、`agent-runtime-health`、`agent-service-contracts`、`agent-worker-host-contracts`、`agent-worker-protocol`、`cordis-kernel` |
| `agent-worker-host-contracts` | `agent-contracts`、`agent-service-contracts`、`agent-worker-protocol`、`cordis-kernel` |
| `agent-worker-protocol` | 无 |
| `cordis-kernel` | 无 |

TUI 和 SDK 对服务端、存储等实现的引用仅用于集成测试。

##### 自研 Cordis 运行时

目标依赖为 `agent-server` 启动入口和各运行插件直接依赖 `cordis-kernel`。运行时包提供 Plugin / Fiber、类型化 Service、Event 和代次资源清理接口。本包直接按自研最终态实现。运行时提供单 Fiber 生命周期和资源登记，服务端负责持有句柄、协调全局排空和按依赖关停。

运行时的状态、并发和接口定义以主设计为准。`agent-loop` 提供 `KernelPlugin`，通过类型化依赖取得授权与存储，执行核心可独立实例化。[插件运行时架构设计](plugin-runtime-architecture.md)

##### 当前生产接线

- **静态能力 crate** 随服务端构建，由启动入口挂载。默认记忆插件从 SQLite 取得存储并发布 `MemoryService`。TurnRunner 按 `MemoryRetrieval` 契约调用，同一服务槽可由受信任实现替换。
- **运行插件** 由服务端启动入口直接挂载到自研运行时。SQLite、授权与 Kernel 使用类型化依赖，应用编排、配置、恢复、动态管理和宿主也发布各自 Service。服务端从运行时装配已验证事件读取、Session 创建、Turn 接纳和生命周期、快照捕获能力。默认实现由 SQLite 提供事务、迁移和损坏证据复核。
- **动态插件** 由 `agent-plugin-manager` 管理包、版本和能力路由。独立进程由 `agent-worker-host` 托管，通过 `agent-worker-protocol` 交互，WASI 插件由 `agent-wasm-host` 托管。以记忆能力为例，动态扩展点 `memory.rank` 接入候选排序，FTS5 检索与存储仍由内建实现承担。

目标中的服务端运行模块直接定义 Cordis 插件入口。新增插件 crate 时定义接口、配置、错误与权限声明。动态插件通过版本化宿主协议声明能力、调用 ID、截止时间、取消、幂等和健康状态。持久化插件状态需定义迁移入口。

#### 3.7.3 进程视图

下图表示目标进程边界。可信 Rust 插件在服务端进程内直接由 `cordis-kernel` 托管。第三方原生插件使用独立 Worker 进程，第三方 WASI 组件在服务端内的 Wasmtime 沙箱运行。多个消费端连接同一服务端，断线时 Turn 由服务端按自身状态继续协调。

```mermaid
flowchart TB
  Clients["消费端进程 · TUI / Web / Desktop / Welink / Pet"]
  subgraph Server["CodeAgent 服务端进程"]
    Runtime["cordis-kernel"]
    Edge["接入插件"]
    App["应用编排插件"]
    Kernel["KernelPlugin"]
    Builtins["可信能力插件 · Policy / Storage / Provider / Tool / Memory"]
    Manager["PluginManagerPlugin"]
    WorkerHost["Worker Host 插件"]
    WasiHost["WASI Host 插件"]
    GuestWasi["第三方 WASI 组件 · Wasmtime 沙箱"]
    Runtime -. 托管 .-> Edge
    Runtime -. 托管 .-> App
    Runtime -. 托管 .-> Kernel
    Runtime -. 托管 .-> Builtins
    Runtime -. 托管 .-> Manager
    Runtime -. 托管 .-> WorkerHost
    Runtime -. 托管 .-> WasiHost
    Edge --> App --> Kernel
    Manager --> WorkerHost
    Manager --> WasiHost --> GuestWasi
  end
  Clients -->|公开协议| Edge
  WorkerHost -->|本机 IPC| Worker["独立 Worker 进程"]
```

进程内插件共享服务端地址空间。管理插件处理选版、蓝绿切换和路由，宿主插件负责 Worker / WASI 实例的启动、健康和资源清理，`cordis-kernel` 负责这些可信插件的进程内生命周期。

进程之间的边界采用以下通信关系。

| 通信关系 | 方式 | 主要内容 | 失败处理 |
|---|---|---|---|
| 消费端到服务端 | HTTP 回环、WebSocket、SSE | 请求、控制命令、事件、快照和游标 | 重连、续订、幂等去重；远程部署需升级为 HTTPS/WSS |
| 应用层到 Cordis | Rust 调用和异步 Future | spawn、update、restart、dispose、Service lookup | 返回结构化生命周期错误 |
| 应用层到 Worker | 版本化 RPC | capability call、health、cancel、state migration | 超时、重启、熔断、版本回退 |
| 应用层到 WASM | Host ABI 或 WASI 适配 | 受限能力调用、资源配额和模块状态 | 限额终止、模块替换、状态恢复 |
| 插件到存储 | Service 接口 | 事实追加、快照、账本和迁移 | 事务失败、重试或恢复暂停 |

进程视图中的并发边界也需要固定。每个 Turn 由一个协调器持有执行租约，模型流、工具调用和审批等待属于该 Turn。插件调用带有取消令牌和 deadline。插件 Worker 的重启不能直接改变 Turn 状态，必须由应用层根据调用账本决定重试、对账或将 Invocation 标记为 `OutcomeUnknown`。

#### 3.7.4 物理视图

物理视图描述首版单用户本机部署拓扑。服务端绑定本机回环地址，消费端与服务端同机连接。持久化插件访问 SQLite 和用户数据目录。容器或远端执行环境属于后续扩展，启用前需要新增执行器隔离、凭据委托和网络安全设计。

```mermaid
flowchart LR
  subgraph Node[服务端节点]
    S[CodeAgent Server]
    R[Cordis Runtime]
    B[内建 Rust 插件]
    M[插件管理器]
    W[WASM / Worker]
  end
  subgraph Data[持久化资源]
    DB[(SQLite 数据库)]
    FS[(文件 / 对象存储)]
    LOG[(SQLite 事件与审计表)]
  end
  subgraph Exec[执行资源]
    Local[本机执行环境]
    Container[后续容器执行环境]
    Remote[后续远端执行环境]
  end
  Clients[本机消费端] -->|HTTP 回环 / WebSocket / SSE| S
  S --> R --> B
  S --> M --> W
  B --> DB
  B --> FS
  B --> LOG
  B --> Local
  W --> Container
  W --> Remote
```

首版物理拓扑以单服务端实例为边界，多个消费端共享同一会话和执行事实。增加多实例后，需要补充任务租约、实例间事件传输、插件 Worker 放置和存储一致性设计。

物理部署按信任和资源边界划分。

| 部署单元 | 默认部署 | 资源与权限 | 版本策略 |
|---|---|---|---|
| 服务端进程 | 用户本机或服务器节点 | 访问公开端口、可信配置和内建插件 | 与 CodeAgent 主版本一起发布 |
| 可信内建插件 | 服务端进程内 | 共享进程权限和地址空间 | 随服务端打包，按代码配置决定可替换性 |
| WASM 插件 | 服务端节点内沙箱 | 能力白名单、内存、CPU 和时间配额 | 模块版本独立，可蓝绿替换 |
| Worker 插件 | 独立进程或容器 | 独立 OS 身份、文件和网络权限 | Worker 版本独立，可蓝绿或灰度切换 |
| 状态存储 | 数据库、文件或对象存储 | 由状态插件访问，应用层控制事务和迁移 | schema 版本与插件版本分开管理 |
| 执行环境 | 本机节点（首版）；容器或远端节点（后续） | 按工具策略授予文件、网络和进程权限 | 执行器协议独立演进 |

物理视图的高可用和扩展边界需要记录实例归属。单实例模式下，服务端直接持有 Turn 租约。多实例模式下，必须增加协调存储或租约服务，使同一 Turn 同时只有一个活动执行者。事件游标、任务状态和插件版本信息必须放在实例重启后仍可读取的存储中。

#### 3.7.5 场景视图

场景视图用关键运行场景验证四个视图之间的关系。

| 场景 | 参与组件 | 关键流程 | 一致性要求 |
|---|---|---|---|
| 新建 Turn | 消费端、接入层、应用层、Kernel、Provider | 请求准入 → 创建 Turn → 组装上下文 → 模型循环 → 提交结果 | Turn 状态和消息事实由服务端持有 |
| 工具调用 | Kernel、Tool Service、Policy、Executor、Event | Schema 校验 → 授权/审批 → 执行 → 记录结果 → 继续循环 | 副作用必须有调用账本和幂等键 |
| 内建插件启动 | 应用层、Cordis、Plugin、Service | prepare → spawn → Service 解析 → Fiber Active/Pending | 依赖缺失时不能发布为可用 |
| 动态插件升级 | 插件管理器、旧 Worker、新 Worker、路由 | 校验 → 启动新版本 → 健康检查 → 切换新调用 → 排空旧调用 | 活动 Turn 固定原插件版本，可回切 |
| 服务端重启恢复 | 应用层、状态插件、事件存储、插件管理器 | 读取快照和事实 → 重建状态机 → 检查调用账本 → 重新排队 | 未知副作用不得盲目重放 |
| 多消费端协作 | 多消费端、接入层、应用层、事件服务 | 多端订阅 → 权限校验 → 游标续传 → 控制操作 | 服务端保持唯一执行事实 |

场景视图中的业务状态迁移由应用层负责，运行时资源和进程内插件生命周期由 Cordis 负责，动态插件版本和容器状态由插件管理器负责，持久化读写由可信内建状态插件负责。

新建 Turn 的时序如下。

```mermaid
sequenceDiagram
  participant C as 消费端
  participant G as Gateway
  participant A as 应用层
  participant S as State Services
  participant K as Kernel
  participant P as ModelProvider
  C->>G: submit input + idempotency key
  G->>A: authenticate and admit
  A->>S: append turn accepted fact
  A->>K: create execution context
  K->>P: model request
  P-->>K: stream response
  K-->>A: normalized output or tool call
  A->>S: commit result and execution ledger
  A-->>G: event projection and turn outcome
  G-->>C: stream event / snapshot cursor
```

动态插件蓝绿升级的时序如下。

```mermaid
sequenceDiagram
  participant M as Plugin Manager
  participant Old as Old Worker
  participant New as New Worker
  participant R as Route Table
  participant A as Application
  M->>M: verify package, protocol, permissions
  M->>New: start candidate version
  New-->>M: health and capability report
  M->>R: route new calls to New
  A->>Old: finish pinned in-flight calls
  A->>A: observe error rate and health threshold
  alt upgrade succeeds
    M->>Old: drain and stop
  else upgrade fails
    M->>R: route new calls back to Old
    M->>New: stop candidate
  end
```

服务端恢复场景需要从持久事实重建运行状态。应用层先读取快照和增量事件，再检查未完成调用的账本阶段。无副作用调用可以重试，有副作用调用需要查询幂等键或外部状态，无法确认结果时进入人工或对账流程。Cordis Runtime 在恢复过程中重新创建进程内 Fiber 和 Service publication，不能单独提供进程退出前的内存状态。

## 全量架构图

下图展开 [§3.5 系统逻辑视图](#35-系统逻辑视图) 的目标架构。标注「托管」的虚线表示 Cordis 生命周期关系，其余连线表示业务请求、能力装配或宿主协议。应用编排为每个 Turn 选定能力，Kernel 使用注入的接口执行。

```mermaid
flowchart TB
  subgraph Consumers[消费端：同级]
    TUI[TUI]
    WEB[Web]
    DESKTOP[Desktop]
    WELINK[Welink]
    PET[Pet]
    OTHER[其他消费端]
  end
  subgraph Client[客户端接入层]
    TUIA[TUI 适配器]
    WEBA[Web 适配器]
    DESKA[Desktop 适配器]
    WELINKA[Welink 适配器]
    PETA[Pet 适配器]
    SDK[可选客户端 SDK：连接 / 认证 / 请求 / 流 / 重连]
    CPLUG[客户端扩展：界面组件 / 端侧交互]
  end
  subgraph Contract[服务端契约]
    API[版本化 API：请求 / 响应 / 错误 / 幂等 / 能力发现]
    AUTHAPI[认证协议：身份 / 凭据刷新 / 设备]
    EPROTO[事件协议：ID / 顺序 / 游标 / 续订 / 快照]
    TRANSPORT[实时传输：WebSocket / SSE / 其他]
  end
  subgraph Server[Agent 服务端：单实例支持多消费端连接]
    START[服务端启动入口 · 创建 Runtime 并注册内建插件]
    CORDIS[cordis-kernel · Plugin / Fiber / Service / Event]
    PM[PluginManagerPlugin · 校验 / 选版 / 路由 / 升级回滚]
    PMS[PluginManagerService · 已就绪的动态能力路由]
    WH[Worker Host 插件]
    WASIH[WASI Host 插件]
    WASIGUEST[第三方 WASI 组件 · 沙箱]
    subgraph Edge[服务端接入层 · Edge 插件与 HTTP 路由]
      AUTH[认证授权：用户 / 设备 / 工作区 / 会话 / 操作]
      CONN[连接管理：注册 / 心跳 / 断开 / 恢复]
      ROUTER[请求路由与能力协商]
      LIMIT[限流与资源配额]
    end
    subgraph Orch[应用编排插件]
      ADMIT[请求准入：校验 / 接纳 / 排队 / 打断]
      COORD[Turn 协调器：状态机 / 所有权 / 并发]
      LEASE[执行租约：取消 / 超时 / 断线策略]
      TASK[后台任务与恢复入口]
      BIND[Turn 能力装配：选实现 / 组合 / 固定版本]
      WAIT[Turn 暂停等待审批]
      COMMIT[提交 Turn 状态 / 结果 / 执行记录]
      SUB[子 Agent：分派 / 并发限制 / 汇总（后续）]
      WF[Workflow：步骤 / 分支 / 重试 / 检查点（后续）]
    end
    subgraph Runtime[KernelPlugin · 单个 Turn 执行与能力接口]
      CTX0[执行上下文：工作区 / 身份 / 配置快照 / 取消 / 预算]
      PORTS[本轮类型化能力接口]
      DEFAULTS[最小执行默认：基础上下文 / 空工具目录 / 注入可用模型]
      CONTEXT[组合输入 / 历史 / 可选检索结果]
      COMPACT[上下文窗口管理与可选压缩]
      PLAN[构造请求：已选模型 / 参数 / 工具 / 格式 / 预算]
      MODEL[模型调用端口与流消费]
      NORMAL[流事件标准化：文本 / 工具调用 / 用量 / 结束原因]
      DECIDE[响应决策：最终回答 / 工具 / 继续 / 错误]
      VALIDATE[工具调用校验：名称 / 参数 schema / 约束]
      DISPATCH[工具调度：顺序或受控并发 / 超时 / 幂等]
      RESULT[结果处理：规范化 / 截断 / 附件 / 错误]
      BUDGET[循环预算：步数 / token / 时间 / 费用 / 并发]
      RETRY[错误恢复：分类 / 重试 / 降级 / 未知副作用]
      FINAL[执行结果：完成 / 失败 / 取消]
    end
    subgraph Extensions[服务端扩展装配]
      REG[扩展发现与清单：版本 / 能力声明]
      CONFIG[profile / bundle / 优先级 / 冲突规则]
      LOADER[加载 / 初始化 / 卸载 / 失败回滚]
      ISOLATE[信任与隔离：内建可信 / 第三方隔离 / 权限]
      CAP[受控扩展点与替换规则：Provider / Tool / Context / Retrieval / Executor]
      HOOK[生命周期钩子：输入 / 请求 / 工具前后 / Turn]
    end
    subgraph Services[可信插件发布的能力 Service]
      PROVIDERS[模型 Provider]
      TOOLS[工具目录与 schema]
      EXEC[执行器：本机（首版）；容器/远端（后续）]
      MEMORY[检索与记忆]
      POLICY[授权插件：允许 / 拒绝 / 等待审批]
      APPROVAL[审批状态与调用绑定]
      SECRETS[凭据与密钥存储]
      PLATFORM[平台服务：文件 / Git / 进程 / 网络 / PTY]
    end
    subgraph State[权威状态与持久化恢复]
      SESSION[会话状态：消息 / 分支 / 元数据]
      TASKSTATE[任务与 Turn 状态]
      EXECLOG[执行记录：模型 / 工具 / 审批 / 幂等键]
      EVENTLOG[持久事件日志：可恢复事实 / 版本]
      SNAPSHOT[状态快照与客户端投影]
      STORE[存储接口：数据库 / 文件 / 对象存储]
      RECOVER[恢复管理器：重启 / 续跑 / 未知副作用]
    end
    subgraph Delivery[事件分发]
      CLASS[事件分类：持久事实 / 实时信号]
      BUS[内部事件通道]
      SUBS[授权订阅与会话广播]
      CURSOR[游标 / 顺序 / 去重 / 续传]
      SNAPAPI[快照读取与重新同步]
    end
    subgraph Observe[可观测性与审计]
      TRACE[关联追踪：请求 / 会话 / Turn / 调用]
      METRIC[延迟 / 用量 / 资源 / 错误指标]
      AUDIT[身份 / 审批 / 权限 / 副作用审计]
      REDACT[敏感数据脱敏与访问控制]
    end
  end
  subgraph External[外部系统]
    MODELHOST[模型服务]
    OS[操作系统与工作区资源]
    REMOTE[MCP / 外部 API / 后续远端工具]
    GUEST[第三方 Worker 进程]
  end

  START --> CORDIS
  CORDIS -. 托管 .-> Edge
  CORDIS -. 托管 .-> Orch
  CORDIS -. 托管 .-> Runtime
  CORDIS -. 托管 .-> PM
  CORDIS -. 托管 .-> WH
  CORDIS -. 托管 .-> WASIH
  CORDIS -. 托管 .-> PROVIDERS
  CORDIS -. 托管 .-> TOOLS
  CORDIS -. 托管 .-> EXEC
  CORDIS -. 托管 .-> MEMORY
  CORDIS -. 托管 .-> POLICY
  CORDIS -. 托管 .-> STORE
  CORDIS -. 托管 .-> Delivery
  CORDIS -. 托管 .-> Observe
  Edge -->|经授权的管理请求| PMS
  PM -->|发布类型化 Service| PMS
  PM -->|实例操作与健康检查| WH
  PM -->|实例操作与健康检查| WASIH
  WH -->|版本化 IPC| GUEST
  WASIH -->|WASI 组件接口| WASIGUEST

  TUI-->TUIA
  WEB-->WEBA
  DESKTOP-->DESKA
  WELINK-->WELINKA
  PET-->PETA
  OTHER-->SDK
  TUIA-->SDK
  WEBA-->SDK
  DESKA-->SDK
  WELINKA-->SDK
  PETA-->SDK
  CPLUG-.端侧扩展.->TUIA
  CPLUG-.端侧扩展.->WEBA
  CPLUG-.端侧扩展.->DESKA
  CPLUG-.端侧扩展.->WELINKA
  CPLUG-.端侧扩展.->PETA
  SDK-->API
  TUIA-.可直接实现协议.->API
  WEBA-.可直接实现协议.->API
  DESKA-.可直接实现协议.->API
  WELINKA-.可直接实现协议.->API
  PETA-.可直接实现协议.->API
  API-->AUTH
  AUTHAPI-->AUTH
  API-->ROUTER
  API-->LIMIT
  AUTH-->CONN-->ROUTER-->ADMIT
  LIMIT-->ADMIT
  EPROTO-->CURSOR
  TRANSPORT-->SUBS

  ADMIT-->COORD
  COORD-->LEASE
  COORD-->TASK
  COORD-->BIND
  BIND -->|读取动态路由| PMS
  BIND -->|选择内建 Provider| PROVIDERS
  BIND -->|装配工具与执行器| TOOLS
  BIND -->|组合上下文能力| MEMORY
  BIND -->|注入已选实现| PORTS
  BIND --> CTX0
  DEFAULTS -. 最小运行配置 .-> PORTS
  COORD-->SUB
  COORD-->WF
  LEASE-->TASKSTATE
  TASK-->RECOVER
  SUB-->COORD
  WF-->COORD

  CTX0-->CONTEXT-->COMPACT-->PLAN-->MODEL-->NORMAL-->DECIDE
  DECIDE-->|最终回答|FINAL
  DECIDE-->|工具调用|VALIDATE-->POLICY
  POLICY-->|拒绝|RESULT
  POLICY-->|需要审批|WAIT
  WAIT --> APPROVAL
  APPROVAL -->|审批后复核| POLICY
  POLICY-->|允许|DISPATCH-->EXEC-->RESULT-->CONTEXT
  CONTEXT-->|继续|PLAN
  DECIDE-->BUDGET
  BUDGET-->|可继续|PLAN
  BUDGET-->|耗尽或取消|FINAL
  MODEL-->|模型或传输错误|RETRY
  EXEC-->|工具失败或结果未知|RETRY
  RETRY-->|可恢复|PLAN
  RETRY-->|终止|FINAL
  FINAL-->COMMIT
  COMMIT-->SESSION
  COMMIT-->TASKSTATE
  COMMIT-->EXECLOG

  REG-->CONFIG-->LOADER-->ISOLATE-->CAP
  CAP -->|限定可替换或增强的能力| BIND
  HOOK-.受控钩子.->CONTEXT
  HOOK-.受控钩子.->PLAN
  HOOK-.受控钩子.->DISPATCH
  HOOK-.观察事件.->BUS

  DISPATCH -->|派发已授权的工具调用| PORTS
  MODEL -->|调用已选模型| PORTS
  VALIDATE -->|读取已选工具目录| PORTS
  CONTEXT -->|读取可选上下文能力| PORTS
  PORTS -->|内建实现| PROVIDERS
  PORTS -->|内建实现| TOOLS
  PORTS -->|内建实现| MEMORY
  PORTS -->|已固定的宿主调用| WH
  PORTS -->|已固定的宿主调用| WASIH
  PROVIDERS-->MODELHOST
  PROVIDERS-->SECRETS
  EXEC-->SECRETS
  EXEC-->PLATFORM
  EXEC-->REMOTE
  PLATFORM-->OS

  SESSION-->STORE
  TASKSTATE-->STORE
  SESSION-->EVENTLOG
  TASKSTATE-->EVENTLOG
  EXECLOG-->EVENTLOG
  EVENTLOG-->SNAPSHOT
  EVENTLOG-->RECOVER
  SNAPSHOT-->SNAPAPI
  RECOVER-->TASKSTATE
  SESSION-->CLASS
  TASKSTATE-->CLASS
  EXECLOG-->CLASS
  CLASS-->BUS-->SUBS-->CURSOR-->EPROTO
  SNAPAPI-->API

  ROUTER-->TRACE
  COORD-->TRACE
  MODEL-->TRACE
  LOADER-->TRACE
  COORD-->METRIC
  MODEL-->METRIC
  AUTH-->AUDIT
  POLICY-->AUDIT
  EXEC-->AUDIT
  ISOLATE-->AUDIT
  TRACE-->REDACT
  METRIC-->REDACT
  AUDIT-->REDACT
```

### 消费端与服务端契约

```mermaid
flowchart LR
  subgraph Clients[同级消费端]
    TUI[TUI]
    WEB[Web]
    DESKTOP[Desktop]
    WELINK[Welink]
    PET[Pet]
  end
  ADAPTER[各端适配器]
  SDK[可选客户端 SDK]
  API[版本化 API]
  EVENTS[事件协议<br/>游标 / 续传 / 快照]
  AUTH[认证与能力协商]
  SERVICE[共享 Agent 服务端<br/>多连接]
  Clients --> ADAPTER --> SDK --> API --> AUTH --> SERVICE
  SERVICE --> EVENTS --> SDK
  ADAPTER -.也可直接实现协议.-> API
```

### 服务端入口与执行编排

```mermaid
flowchart TB
  CONN[连接管理 / 心跳 / 恢复]
  ROUTE[工作区与会话路由]
  ADMIT[请求准入<br/>幂等 / 排队 / 打断]
  COORD[Turn 协调器<br/>状态机 / 并发控制]
  LEASE[执行租约与取消]
  TASK[后台任务与恢复入口]
  SUB[子 Agent 协调]
  WF[Workflow 编排]
  CONN --> ROUTE --> ADMIT --> COORD
  COORD --> LEASE
  COORD --> TASK
  COORD --> SUB
  COORD --> WF
```

### Agent Runtime 执行链

```mermaid
flowchart LR
  BIND[应用编排 · 选择并固定能力] --> CTX[KernelPlugin · 类型化执行上下文]
  CTX --> BUILD[基础上下文与可选记忆]
  BUILD --> COMPACT[压缩 / 窗口管理]
  COMPACT --> PLAN[请求规划]
  PLAN --> MODEL[调用本轮已选 Provider]
  MODEL --> NORMAL[事件标准化]
  NORMAL --> DECIDE{响应决策}
  DECIDE -->|回答| FINAL[执行结果]
  FINAL --> COMMIT[应用编排 · 提交 Turn]
  DECIDE -->|工具调用| VALIDATE[工具校验]
  VALIDATE --> POLICY[可信授权插件]
  POLICY -->|拒绝| RESULT[结果处理]
  POLICY -->|需要审批| WAIT[应用编排 · 挂起并记录审批]
  WAIT -->|审批决定后复核| POLICY
  POLICY -->|允许| DISPATCH[工具调度与执行]
  DISPATCH --> RESULT
  RESULT --> BUILD
  DECIDE --> BUDGET[预算 / 取消 / 超时]
  BUDGET -->|继续| PLAN
  BUDGET -->|终止| FINAL
  MODEL -.错误.-> RECOVERY[错误分类与恢复]
  DISPATCH -.错误或结果未知.-> RECOVERY
  RECOVERY -->|可恢复| PLAN
  RECOVERY -->|结束| FINAL
```

### 扩展、持久化与事件

```mermaid
flowchart TB
  CORDIS[cordis-kernel]
  MANAGER[PluginManagerPlugin]
  HOST[Worker / WASI Host 插件]
  TRUSTED[内建能力插件]
  STORE[可信存储插件]
  APP[应用编排插件]
  CORDIS -. 托管 .-> MANAGER
  CORDIS -. 托管 .-> HOST
  CORDIS -. 托管 .-> TRUSTED
  CORDIS -. 托管 .-> STORE
  CORDIS -. 托管 .-> APP
  MANAGER -->|校验与选版| HOST
  HOST -->|实例就绪| ROUTES[动态能力路由]
  MANAGER -->|发布| ROUTES
  ROUTES --> BIND[按 Profile 选择并固定 Turn 能力]
  TRUSTED -->|发布类型化 Service| BIND
  APP --> BIND
  APP -->|通过存储契约提交| STORE
  STORE --> STATE[会话 / 任务 / 执行记录]
  STATE --> LOG[持久事实事件日志]
  LOG --> SNAP[快照与恢复]
  STATE --> CLASSIFY{事件分类}
  CLASSIFY -->|事实| LOG
  CLASSIFY -->|实时信号| BUS[实时事件通道]
  BUS --> SUB[授权订阅]
  SUB --> CURSOR[游标与断线续传]
  CURSOR --> CLIENT[消费端]
  SNAP --> CLIENT
```

这些分层图是全量图的展开视图，分别突出客户端边界、服务端编排、Runtime 控制流和扩展/状态路径；它们补充全量图，不替代全量图。

### 分层职责与依赖方向

| 层 | 主要职责 | 依赖规则 |
|---|---|---|
| 消费端 | TUI、Web、Desktop、Welink、Pet 的交互与展示 | 通过 SDK 或公开协议访问服务端，不依赖内部运行时 |
| 客户端适配与 SDK | 平台适配、认证、连接、请求、事件续订与重连 | SDK 依赖协议，不实现 Agent loop 或持有权威会话状态 |
| 服务端契约 | API、事件、身份、错误、版本和幂等语义 | 独立于服务端框架和消费端实现 |
| 连接与访问控制 | 认证、授权、连接管理、路由、限流和能力协商 | 请求和事件订阅均按身份与资源校验 |
| 运行时编排 | 请求准入、Turn 生命周期、执行所有权、并发、取消和恢复 | 唯一负责会话执行状态迁移 |
| Agent Runtime | 上下文、模型请求、响应决策、工具调用、预算和错误恢复 | 依赖能力接口，不绑定 UI 或具体存储 |
| 服务端能力与扩展 | Provider、工具、检索、记忆、策略和执行器 | 通过受控接口注册，不绕过授权或执行所有权 |
| 状态与基础设施 | 会话/任务存储、事件日志、快照、文件、进程和网络 | 明确副作用、幂等与恢复语义 |
| 事件与可观测性 | 持久事实、实时流、追踪、指标与安全审计 | 对外发布前执行授权及敏感数据策略 |

### 模块职责与边界

| 模块 | 主要职责 | 不负责 | 关键接口/产物 |
|---|---|---|---|
| Server Edge | 认证、授权、连接登记、请求路由、限流和能力协商 | Agent 推理、工具实现 | API 请求上下文、身份声明、连接 ID |
| Plugin Catalog / Resolver | 发现插件、校验清单、解析依赖/冲突/版本，生成加载计划 | 运行时调用与业务状态 | Plugin Manifest、Resolved Plugin Plan |
| `cordis-kernel` | Plugin 准备、Fiber 生命周期、Service 注册、Event 与资源清理 | 产品级包选版与路由 | Plugin / Context / Service / Event |
| `PluginManagerPlugin` | 包校验、候选选版、路由、升级和回滚 | Fiber 资源清理与宿主实例执行 | `PluginManagerService`、能力路由 |
| Plugin Registry | 按能力类型和作用域索引插件，处理能力选择与版本 | 插件加载与部署 | Capability Descriptor、Provider/Tool Registry |
| Invocation Gateway | 统一调用插件，应用权限、超时、取消、并发和错误策略 | 定义业务授权策略 | Invocation Request/Result、Call Context |
| Agent Kernel | 管理单次执行闭环及与能力接口的交互 | Session 数据库、UI、具体模型协议 | Kernel Input、Model Request、Capability Call、Outcome |
| Capability Plugins | 提供模型、工具、上下文、策略、状态、执行、编排等能力 | 修改 Kernel 私有状态 | 按 Plugin API 暴露的能力接口 |
| Session / Task State | 保存消息、任务状态、执行记录和可恢复事实 | 实时传输协议 | State API、Event Record、Snapshot |
| Event Delivery | 将持久事实和实时信号分流、授权订阅、续传和快照同步 | Agent 决策 | Event Envelope、Cursor、Snapshot |
| Infrastructure Adapters | 对接数据库、文件系统、OS、容器、远端环境和外部 API | Agent 策略 | Storage/Executor/Provider adapter |

### 插件子系统设计

插件包通过 Manifest 描述 `plugin_id`、版本、宿主 API 兼容区间、能力类型、依赖、冲突、配置 schema、权限声明和入口模块。加载流程先完成静态校验与依赖解析，再按拓扑顺序初始化；注册失败时按反向顺序撤销已完成的副作用。卸载先停止新调用，再取消/排空活动调用，最后释放资源和注册项。

插件作用域至少区分全局、工作区和会话。作用域决定实例复用、配置覆盖、凭据可见性和卸载时机。插件应尽量无状态；需要持久状态时使用带插件 ID 与 schema 版本的独立命名空间，并提供迁移/清理策略。

内建运行模块直接实现 `cordis_kernel::Plugin` 并发布类型化 Service。第三方插件包由 `PluginManagerPlugin` 和 Worker / WASI Host 协作装配。能力调用通过 Invocation Gateway 统一执行：授权 → 配额/超时检查 → 插件调用 → 输出/错误校验 → 轨迹和审计记录。插件声明的权限是上限申请，不等于自动授权；实际授权由部署策略和请求主体共同决定。

### Plugin API 最小契约

| 契约面 | 最小内容 |
|---|---|
| Manifest | ID、插件版本、宿主 API 版本、能力、依赖、冲突、配置和权限声明 |
| Lifecycle | 初始化、能力贡献、运行期健康状态、关闭和清理；每步失败可回滚 |
| Invocation | request ID、主体/作用域、输入、deadline、取消信号、trace context |
| Result | 结构化输出、错误类别、可重试提示、用量/耗时和副作用状态 |
| Events | 事件类型、作用域、持久性、顺序语义和消费者权限 |
| State | 插件私有 namespace、schema 版本、迁移和删除策略 |
| Compatibility | 语义化版本、宿主 API 兼容区间、弃用与升级规则 |

### Agent Runtime 组件职责

| 组件 | 职责 |
|---|---|
| 执行上下文 | 固定工作区、身份、配置快照、取消信号和本轮预算。 |
| 上下文构建与压缩 | 合并系统提示、历史、输入、记忆和检索内容，管理窗口、摘要与引用。 |
| 模型请求规划 | 选择 Provider、模型、参数、工具集和输出格式，分配 token、时间及费用预算。 |
| 模型流客户端 | 处理 Provider 认证、协议、超时和流式传输。 |
| 流事件标准化 | 将各 Provider 的文本、思考、工具调用、用量和结束原因转换成内部统一事件。 |
| 响应决策器 | 判断响应是最终回答、工具调用、继续生成还是错误。 |
| 工具调用校验 | 验证工具存在、参数符合 schema、调用符合当前运行上下文。 |
| 权限与审批 | 决定允许、拒绝或等待审批，记录决定并支持授权消费端响应。 |
| 工具调度与执行器 | 管理有序或受控并发调用，首版选择本机环境，后续扩展容器或远端环境。 |
| 结果处理 | 规范化结果、错误和附件，限制输出大小并记录副作用状态。 |
| 循环与预算控制 | 检查步数、token、时间、费用、并发、取消和上下文限制。 |
| 错误恢复 | 分类处理限流、超时、Provider/工具失败和未知副作用；区分模型重试与工具重试。 |
| Turn 提交 | 保存消息、调用、审批、用量和结束状态，发布事件并释放执行权。 |

### 一次 Turn 的运行路径

1. 服务端认证消费端身份，检查工作区和会话权限，并按幂等键识别重复请求。
2. 请求准入按会话策略接受、排队、拒绝或打断输入；协调器创建 Turn 并取得执行租约。
3. Runtime 固定执行上下文，组装系统提示、历史、输入、记忆和检索结果，必要时压缩上下文。
4. 请求规划器选择模型、参数、工具和预算；模型适配器调用 Provider 并输出标准化流事件。
5. 响应决策器判断是否完成或调用工具。工具调用先校验，再经过权限与审批策略。
6. 获准调用由调度器选择执行器；结果被规范化、限长并记录，之后返回上下文继续循环。
7. 每一步检查取消、预算、超时、并发和恢复策略；最终提交 Turn 状态、会话事实和执行轨迹。
8. 服务端向有权限的消费端广播实时事件。断线消费端先读取快照，再使用持久事件 cursor 补齐领域事实。实时 Token 和进度信号不保证断线续订。

### 扩展、事件与恢复

服务端扩展提供 Provider、工具、检索、上下文来源或受控策略；客户端扩展只负责消费端 UI 和交互。两类扩展分别定义清单、版本兼容、权限、生命周期、失败回滚和卸载清理。第三方服务端扩展是否进程隔离取决于信任模型；权限、审批和执行所有权始终由服务端控制。

用户输入、已提交消息、工具结果、审批决定和任务结束状态属于可恢复的**持久事实**；token 增量、心跳和短期进度属于**实时信号**。事件协议定义 ID、顺序、游标、保留期、去重和快照语义。事件回放用于重建状态，不重放工具副作用。

工具执行按可能中断设计。服务端可能在外部操作完成后、结果落盘前崩溃。执行记录保存幂等键及调用阶段；恢复时仅自动重试安全调用，不可判定结果的调用进入“结果未知”状态，交由工具策略或人工确认。

请求追踪、性能指标、用量统计和安全审计分别定义保留与访问权限。提示词、文件内容、凭据和工具输出应有脱敏或禁止记录策略，并以请求、会话、Turn、模型调用、工具调用和扩展调用 ID 关联。

### 接口与数据契约

#### 内部接口

- `KernelPort`：提交输入、继续执行、请求能力和返回 Outcome。
- `PluginHostPort`：发现能力、调用能力、查询注册信息。
- `StatePort`：追加持久事实、读取快照和恢复任务。
- `EventPort`：发布持久事件或实时信号，并支持授权订阅。
- `PolicyPort`：对主体、资源、动作和参数作出允许/拒绝/需审批决定。
- `ExecutorPort`：提交执行请求、查询状态、取消任务和获取产物。

接口采用版本化结构数据，错误至少区分 `validation`、`permission_denied`、`not_found`、`timeout`、`cancelled`、`unavailable`、`rate_limited`、`queue_full`、`resource_exhausted`、`conflict`、`internal` 和 `side_effect_unknown`。不得把供应商 SDK 对象、UI 对象或数据库 ORM 类型泄漏到 Kernel API。

#### 数据所有权

| 数据 | 权威拥有者 | 持久化要求 |
|---|---|---|
| Turn 与任务状态 | 可信内建持久化服务提交接纳、状态转换和检查点，应用层拥有状态机 | 状态迁移可审计、可恢复 |
| 会话消息与分支 | 可信内建持久化服务通过独立命令和查询提供 | 追加事实优先，支持快照和版本迁移 |
| 插件私有配置/数据 | 对应插件 namespace | 单独 schema 版本和删除策略 |
| 实时 token/进度 | 应用层 Event Delivery | 可丢失或重建，不作为唯一恢复依据 |
| 工具副作用记录 | Execution/Task state | 记录幂等键、阶段和结果未知状态 |

### 安全架构

1. 插件遵循最小权限：文件范围、网络目的地、进程启动、密钥访问和资源配额分别声明。
2. 所有有副作用能力经 Invocation Gateway 与 Policy 插件授权；工具 schema 校验不替代权限检查。
3. 内建可信插件可按部署选择进程内运行；外部插件根据风险使用进程/容器隔离。隔离模式及其强度属于部署决策，不能仅依赖声明。
4. 凭据由 Secret Provider 注入短期调用上下文，不进入模型可见内容、普通日志或插件 manifest。
5. 审计记录主体、插件 ID/版本、会话/Turn、动作、决策和副作用阶段；提示词、文件内容和凭据采用明确脱敏策略。

### 可靠性与故障处理

- 插件启动失败：阻止依赖它的能力启用；若为非关键插件，可按 profile 策略禁用并报告健康状态。
- 单次插件调用失败：分类为可重试、不可重试、权限拒绝或未知副作用；由调用方按策略处理，不能让插件自行无限重试。
- 超时/取消：Host 传递 deadline 与 cancellation token；执行器必须尽可能停止子进程并回收资源。
- 服务端崩溃恢复：由状态插件恢复已提交事实；未提交的实时信号允许丢失；未知副作用调用进入 reconciliation，不盲目重放。
- 插件热卸载/升级：停止新调用，排空或取消在途调用，执行状态迁移，再切换注册；失败时回滚到上一个可用版本。

### 可观测性与运维

每次请求建立 trace，关联 client request、会话、Turn、插件调用、模型请求和执行任务。基础指标包括插件加载耗时/失败率、调用延迟与错误率、超时/取消数、事件积压、模型用量、执行资源及恢复结果。健康检查区分宿主健康、插件健康和外部依赖健康；插件异常不得被折叠成单一 Agent 错误。

### 16. 扩展运行模式：热加载、隔离与恢复

本节定义如何在可信内建 Rust 插件与第三方动态插件并存的基线上扩展热加载、隔离和恢复。三项能力彼此相关，但不能合并成一个“插件开关”：热加载解决版本切换，隔离解决故障与信任边界，恢复解决进程或连接中断后的执行连续性。`cordis-kernel` 管理进程内插件 Fiber。`PluginManagerPlugin` 管理动态版本和路由，Worker / WASI Host 管理外部实例、协议与清理。

#### 16.1 热加载与版本切换

可信内建插件按 Profile 和关键能力约束启停。第三方动态插件由随服务端发布的 `PluginManagerPlugin` 协调 Worker 或 WASI Host 装载。热加载按能力边界分级：

| 模式 | 加载对象 | 能力 | 约束 |
|---|---|---|---|
| 运行时启停 | 已编译 Rust Plugin | 当前进程启用、禁用、重启 Fiber | 无需动态 ABI；依赖变化须重算加载计划 |
| 进程外热升级 | 独立插件进程或服务 | 替换进程、协议版本协商、健康检查、流量切换 | 插件状态迁移由插件协议显式定义 |
| 沙箱模块热替换 | WASM 等稳定运行时模块 | 受限能力下加载新模块并回滚版本 | 需定义 ABI、资源上限、宿主调用权限和状态迁移 |
| 原生动态库 | Rust/C ABI 动态库 | 进程内替换机器码 | Rust trait ABI 不稳定；除非采用明确稳定 ABI 和严格兼容约束，不作为默认方案 |

##### 决策过程与方案对比

插件升级方案按以下因素评估：服务是否需要持续可用、是否允许新旧版本并存、插件是否有本地状态、在途 Turn 能否固定旧版本、运行环境是否支持多个实例、以及故障后是否能快速回滚。CodeAgent 的目标是单服务端连接多个消费端；插件升级不应要求重启整个服务端，也不能让活动 Turn 在执行中切换到行为不同的插件版本。因此默认需要先启动并验证候选版本，再切换新调用，同时保留旧版本处理在途调用和回滚的能力。

| 方案 | 可用性 | 回滚能力 | 资源成本 | 状态/调用要求 | 适用判断 |
|---|---|---|---|---|---|
| 停机升级 | 切换期间插件不可用 | 中；通常需重新启动旧版本 | 低 | 必须中断或排空调用；适合无状态或可恢复插件 | 仅在无法并行运行、资源不足或状态不兼容时采用 |
| 蓝绿切换 | 切换中由旧版本继续服务 | 高；路由可切回旧版本 | 中高；短时运行双版本 | 新旧状态需兼容或外置；在途调用固定旧版本 | **默认方案**；适合单 Worker 和 WASM 模块的版本替换 |
| 灰度切换 | 新旧版本同时服务，可逐步放量 | 高；可停止放量并回切 | 高；需维持多版本和分流观测 | 必须按用户/工作区/会话固定版本；指标需能按版本区分 | 蓝绿稳定后，对高影响插件逐步验证新版本 |
| 滚动替换 | 多副本下持续服务 | 中；已替换实例需逐个回退 | 中 | 要求多副本兼容、状态外置且请求可跨实例路由 | 仅用于多 Worker 部署；单副本没有实际收益 |
| 原地替换/热补丁 | 理论上可减少实例资源 | 低 | 低至中 | 依赖稳定 ABI、代码卸载安全和严格状态协调 | 不作为 Rust 插件默认方案；复杂度与风险不符合当前基线 |

决策结论：蓝绿切换在不中断服务、版本可验证、回滚简单和实现复杂度之间最适合当前目标，因此作为默认升级策略；灰度是基于蓝绿增加的风险控制手段，不替代版本固定和回滚；滚动替换依赖未来的多副本部署，不纳入单服务端基线；停机升级保留为资源或兼容性受限时的降级方式；原生动态库原地热替换因 ABI 与卸载风险不采用。

**默认升级方案：蓝绿切换。** `PluginManagerPlugin` 协调宿主启动候选实例。候选通过签名、宿主协议、依赖、权限和健康检查后发布新路由。后续 Turn 可以选择新版本，在途 Turn 沿用固定版本，宿主在旧版本排空后停止实例。切换期间若新版本健康检查失败或关键错误率超过阈值，路由回切旧版本并停止新版本。单副本服务也使用此逻辑，但需为短时双实例预留资源；资源不足时降级为停机升级并明确维护窗口。

灰度发布作为蓝绿方案上的可选扩展：按用户、工作区或会话固定分配版本，逐步提高新版本流量；禁止同一个 Turn 的后续调用漂移到另一个插件版本。滚动替换适用于多个 Worker 副本；停机升级仅用于无法并行运行或状态不兼容的插件。状态优先外置并保持向后兼容；必须迁移时先执行可回滚迁移，迁移失败则保留旧版本和旧数据。活动 Turn 固定其插件版本集合，直到完成或显式 checkpoint 后迁移。

进程内插件更新采用**应用层管理的软件版本切换**，不能将其误认为 Cordis 内建的代码热替换能力：Cordis `Fiber` 的 restart/update/era swap 管理的是已构造 Plugin 行为的运行生命周期与 apply generation，不负责重新装载 Rust crate 机器码或协调多插件发布。应用层应先校验新版本与宿主 API/依赖，再构造候选插件并完成 prepare；进入切换屏障后停止旧版本接收新调用，对旧调用等待至排空期限，超时后按策略取消；新版本通过健康检查后由路由/Service 装配层切换流量，再显式 dispose 旧 Fiber。切换失败时撤销候选 Fiber 并恢复旧路由。状态迁移必须先写入可回滚的版本化状态，不能在旧实例尚可能继续执行时原地改写共享状态。Cordis 对 generation-owned 清理的保证只覆盖其管理的资源，不会自动回滚插件对外部系统产生的副作用。

应用编排在 Turn 开始时固定能力实现和软件版本。进程内调用持有对应 Service 代次，动态调用持有对应宿主实例与路由绑定。进程重启后根据持久化的软件版本与配置摘要重建绑定。执行中的 Turn 默认继续使用开始时确定的兼容版本集合；只有显式支持 checkpoint 与重绑定的能力，才允许恢复时选择新版本。插件依赖升级形成一组兼容版本，作为应用层的原子发布单元校验和切换。Cordis Loader 的 LoadPlan 可用于声明式装配和依赖解析，但不能据此推断具备下载代码、热替换二进制、事务性多插件切换或持久化恢复能力。

#### 16.2 插件隔离等级

插件信任模型决定隔离边界。Rust 静态链接插件与服务端进程共享地址空间，Cordis 生命周期管理不提供内存安全隔离或权限沙箱。按风险选择以下等级：

| 隔离等级 | 插件形态 | 故障影响 | 适用场景 |
|---|---|---|---|
| L0 可信内建 | 静态链接、进程内 Cordis Plugin | panic 可能影响进程；共享进程权限 | 自有、审计过的核心插件 |
| L1 受限进程内 | 静态链接，宿主门面收敛权限、限制并发/时间/内存预算 | 可隔离调用错误，无法防止恶意代码访问进程内存或绕过门面 | 可信团队插件，降低误用风险 |
| L2 独立进程 | RPC 插件 Worker，独立 OS 身份与文件/网络权限 | Worker 可崩溃重启；宿主保留权威状态 | 第三方原生插件、易崩溃工具、强依赖隔离 |
| L3 沙箱运行时 | WASM 等受限执行环境 | 由运行时约束系统调用与资源 | 需要更强可移植性和能力白名单的扩展 |

所有等级统一经过宿主 Capability Gateway：鉴权、参数 schema 校验、预算、超时、取消和审计。L0/L1 的门面是架构约束而非安全边界；不可信插件必须放到 L2/L3。跨进程协议需携带调用 ID、插件及协议版本、主体/工作区上下文、deadline、取消信号、幂等键和结构化错误；凭据采用短期、按能力发放的委托，不把服务端主凭据交给 Worker。

#### 16.3 任务与服务端恢复

恢复能力分为连接恢复、进程恢复和副作用对账三层。Cordis 可提供进程内 Fiber 状态、生命周期控制、Service 依赖收敛和资源清理；它不是持久化任务队列或事件日志，进程退出后 Fiber/Registry 状态不能单独承担恢复。因此持久化协调状态、执行账本及恢复扫描由可信内建状态/持久化插件和应用层共同实现。插件提供持久化 Service，应用层负责恢复扫描、状态机推进和任务重新排队：

1. **客户端断线**：Turn 仍由服务端协调器持有；客户端凭会话和事件游标重连，先读取快照，再续订游标之后的持久事件。实时 token/心跳可缺失或重建，不作为恢复依据。
2. **服务端进程重启**：协调器从已提交的 Turn 状态、消息事实、checkpoint 和执行账本恢复。每个 Turn 使用版本化状态机记录当前步骤、插件版本、预算、取消状态及最近提交点；恢复扫描将可安全续跑任务重新排队。
3. **插件 Worker 崩溃**：宿主根据健康策略重启 Worker。无副作用的读操作可按策略重试；有副作用调用必须先查询幂等键或外部操作状态。无法确认是否完成时将 Invocation 标记为 `OutcomeUnknown`，所属 Turn 进入 `Reconcile` 或 `Suspended`，禁止盲目重放。
4. **插件版本不可用**：按 checkpoint 中记录的插件版本恢复；若版本不可获得或状态迁移不兼容，任务进入暂停/人工恢复状态，不自动换用行为不同的新版本。

持久化至少包含 Turn 状态与状态版本、消息/工具结果/审批等事实、执行调用账本、幂等键、插件软件版本与配置摘要、checkpoint、预算消耗及事件游标。写入顺序采用“先记录调用意图，再执行外部副作用，再提交结果事实”；恢复时根据调用阶段决定查询、重试、补偿或转人工。快照加事件增量用于重建协调状态，但事件回放不得重新执行工具副作用。Cordis Event 是运行时内的类型化分发机制，不能替代此持久事件日志；Event Scope 也不能被解释成租户授权或安全隔离边界。

#### 16.4 三项能力的组合规则

热升级和恢复通过版本 pinning 协作：活动 Turn 默认固定插件版本；新 Turn 才使用新版本。需要跨升级续跑的 Turn，必须经过兼容性声明和 checkpoint 迁移。隔离与恢复通过 Worker 边界协作：Worker 无状态或状态外置时最容易重启；有本地状态的 Worker 必须实现版本化导出/导入或恢复钩子。插件的健康检查、重启次数、熔断状态和隔离级别由宿主持有，不能只依赖插件自身报告。

### 部署边界与已确认约束

全量图描述一个服务端实例接受多个消费端连接的逻辑架构。首版采用单用户本机服务，多个本地消费端共享同一服务端执行事实；不默认承诺单机多用户、跨机器集群、高可用或水平扩展。未来增加这些能力时，需要另行设计身份隔离、任务放置、租约协调、跨实例事件传递和存储一致性。

实现约束已经由 ADR 和主题设计文档冻结。首版使用单用户本机服务，单个 Session 串行执行并允许多个消费端订阅，事件持久化采用 Session 内 sequence，恢复依赖 SQLite 快照、WAL 和调用账本，第三方插件使用 Worker 或 Wasmtime，执行器首版仅支持本机。子 Agent、Workflow、容器执行和远端执行作为后续扩展，启用前需要新增对应 ADR、权限模型、状态机和恢复设计。

### 关键架构决策记录

| 决策 | 当前建议 | 状态 |
|---|---|---|
| 基线架构 | `cordis-kernel` 直接托管服务端运行插件，单服务端多消费端 | 自研运行时及已列生产插件已接入 |
| Agent Kernel | 最小可独立执行核心，生产由 `KernelPlugin` 托管。内建插件替换或增强能力，应用层固定 Turn 的能力绑定 | 已接入服务端 |
| 插件运行时 | 统一直接依赖自研 `cordis-kernel` | 自研运行时已接入服务端 |
| 动态插件管理 | `PluginManagerPlugin` 为可信内建插件，发布管理和路由 Service，Worker / WASI Host 托管第三方实例 | 已接入服务端 |
| 插件形态 | 可信内建 Rust 插件静态编译；第三方插件由管理器装载到独立进程或 WASM | 基线已定 |
| 插件装配 | 声明式依赖与 Profile/Bundle 装配；Loader 负责计划和解析，应用负责启动协调 | 已定；配置由严格 YAML Schema 校验 |
| 插件热升级 | 管理插件默认采用蓝绿切换。后续 Turn 选择新版本，在途 Turn 保留原绑定并排空，必要时叠加灰度 | 已定；5 分钟健康窗口、5% 错误率或 2 倍 P95 阈值、60 秒维护排空 |
| 插件隔离 | 进程内 Cordis 生命周期不是安全沙箱；不可信插件使用独立进程或 Wasmtime | 已定；第三方插件优先 Worker 或 WASM |
| 执行恢复 | 可信内建存储插件持久化状态、checkpoint 与调用账本；应用层执行恢复扫描和状态机协调 | 已定；SQLite 快照、WAL 和调用账本 |
| 外部副作用恢复 | 未知结果不得盲目重放；按幂等查询、对账或人工处理 | 已定；Invocation 使用 OutcomeUnknown，Turn 进入 Reconcile 或 Suspended |
| 消费端接入 | TUI、Web、Desktop、Welink、Pet 等通过公开协议连接；SDK 可选 | 接入方式已定，Desktop、Welink、Pet 后续版本实现 |
| 状态与持久化实现 | 可信内建存储插件直接由 `cordis-kernel` 托管并发布存储 Service。应用层拥有状态迁移与恢复协调权 | 已定；首版使用 SQLite |
| 首版部署 | 单用户本机服务，多个消费端连接同一实例 | 已定；用户登录自动启动 |
| 事件模型 | Cordis Event 仅用于进程内分发；持久事实和实时传输分开建模 | 已定；Session sequence、游标、快照和 90 天保留 |


签名包验证基础设施位于 `commons/plugin-package/`：它拥有不可伪造的 `VerifiedPluginPackage`，负责有界 ZIP、摘要和 Ed25519 验证，不负责安装或路由。信任根选择、安装、撤销、路由与已验签状态 Schema 的装配仍归插件管理器。`PackageView` 仅是只读数据视图，不能作为执行授权；Wasm 加载和 Worker 启动必须核对验签结果。
