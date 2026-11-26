# 插件目录与依赖边界

业务实现统一放在 `plugins/<业务域>/<crate>/`，按八个 L1 业务领域分组；插件之间通过 `commons/contracts/` 中的 L0 接口和数据类型协作。`app/agent-server` 选择具体实现、装配运行时和本机资源，并提供 HTTP、SSE、WebSocket 接入。`kernel/` 只保留通用 Cordis 框架。

## 目录

```text
app/
  agent-server/                  # 组合根、本机启动及协议适配
clients/
  agent-client-sdk/
  tui/
  web/
commons/
  contracts/
    domain/                      # agent-contracts：业务 DTO、错误、端口和协议不变量
    services/                    # agent-service-contracts：共享的类型化 Service 槽
    wire/                        # agent-wire：纯 HTTP、错误和事件传输 DTO
    worker-protocol/              # Protobuf 生成入口和 Worker 协议
    worker-host/                  # Worker 会话、连接和远程调用端口
    edge/                         # 传输接纳及监听服务端口
    proto/                        # .proto、描述符及协议检查
    schemas/                      # JSON Schema、登记表及验证夹具
  agent-local-credentials/        # 本机凭据基础设施
  runtime-activity/               # 通用接纳租约、暂停代次和排空机制
  runtime-health/                 # 通用健康窗口、基线和熔断机制
  plugin-package/                 # 有界签名包验证及不可伪造的验签结果
kernel/
  cordis-kernel/                  # 通用插件运行时
plugins/
  context-management/
    agent-sessions/              # 会话创建、分支、生命周期、删除、导出及读取端口
    agent-turn-storage/          # Turn 上下文、原子迁移和快照端口
    agent-plugins-memory/        # 检索、作用域和记忆写入
  model-management/
    agent-plugins-model/         # 模型后端实现及 Provider 代次
  tools-and-extensions/
    agent-plugins-tool/          # 工具实现、目录及门禁适配
    agent-plugin-manager/        # 包验签、安装、选版和版本路由
  execution-and-scheduling/
    agent-app/                   # Session 队列、幂等缓存和应用协调
    agent-loop/                  # 模型—工具 Turn 循环及检查点
    agent-scheduler/             # 调度任务的启动、停止及排空
    agent-background/            # 后台维护、刷新、通知投递及监督的生命周期
    agent-recovery/              # 恢复扫描、计划和执行协调
    agent-effects/               # 副作用账本、产物派发、证明和排空
  interfaces-and-services/
    agent-edge/                  # 本机传输的生命周期
    agent-events/                # 持久事实读取与对外事件接入
    agent-notifications/         # 对外通知收件箱端口
  agent-permissions-and-security/
    agent-capability-gateway/    # Core 最终授权和审批门禁
    agent-approval/              # 持久审批端口
    agent-plugins-policy/        # 可替换的策略建议
  infrastructure/
    agent-config/                # Profile 发布、历史及热更新
    agent-storage-sqlite/        # SQL 事务、受控文件及存储端口实现
    agent-worker-host/           # Worker RPC、连接和实例生命周期
    agent-executor/              # 原生 Worker 进程及隔离
    agent-wasm-host/             # Wasmtime / WASI 执行和隔离
    agent-identity/              # Core 本机设备、令牌、nonce 与 CSRF
    agent-maintenance/           # 维护确认、停写、排空、快照及恢复接纳
  observability/
    agent-observability/         # 工具及存储度量出口
codeagent-plugin-tutorial/       # Cordis 框架教程和示例
```

`agent-loop` 原名 `agent-kernel`。它的职责是 Agent Turn 的执行循环，与通用框架 `cordis-kernel` 分开。已有的 Service 名称、持久标识和消息格式继续兼容现有运行数据。

## 业务视图与实现映射

L0 表示消费者依赖的接口；L1 是上面的八个业务领域；L2 表示业务能力位置。这三个维度不要求一一对应 Rust crate。当前保留 26 个实现 crate，通过 Cargo 元数据记录其参与的逻辑职责：

```toml
[package.metadata.codeagent]
domain = "execution-and-scheduling"
logical_plugins = ["agent_runtime"]
```

`cargo metadata --no-deps --format-version 1` 可以还原目录、package 和逻辑职责的映射。一个逻辑能力可以由多个 crate 协作，一个实现也可以参与多个职责；`logical_plugins` 是业务归属，不能替代实际 Service 或持久 plugin_id，也不表示对应的目标能力已经完整实现。

代码视图中的 28 个逻辑位置保留为业务规划目标。现有会话、模型、工具、审批及恢复实现继续运行；执行计划、Agent 协作、ACP、调试会话、KIA 规则和各外部生态适配器按业务需求另行实现。本次不会按目标计数创建空插件，也不把持久事件和通知归为通用 Cordis Event。

## 契约归属

`commons/contracts` 是 L0 的统一位置，不是无归属的工具箱。模块仍由相应业务负责人维护；修改接口必须同时考虑生产者和消费者。

| 内容 | 位置 | 示例 |
|---|---|---|
| 与传输无关的请求、结果、错误和端口 | `domain/src/` | `MemoryStore`、`RecoveryTarget`、`PackageView`、`PluginRouting`、Session/Turn 存储端口 |
| 不携带实现类型的 Cordis 服务槽 | `services/src/` | `AppService`、`ProfileService`、`ModelProviderService`、`ToolGatewayService`、`PolicyService`、Session/Event/Recovery 服务 |
| 与进程内 Service 无关的传输 DTO | `wire/src/` | HTTP 请求、响应、Problem Details 响应、原始事件 Envelope 和分页 |
| Worker 和传输接口 | `worker-host/`、`edge/`、`worker-protocol/` | 会话工厂、连接、远程请求、监听服务 |
| 对外线协议与结构校验 | `proto/`、`schemas/` | Protobuf、JSON Schema、协议夹具 |

契约中可以包含数据校验、规范编码及跨插件共享的不变量。模型请求算法、队列管理、数据库事务、文件发布、安装验签、进程启动和插件代次控制留在实现中。不会把所有 `pub` 类型搬进公共目录。

实现 crate 的构造器和本机宿主工厂仍由组合根调用，例如安装包验签、创建 Wasmtime 宿主和启动本机进程。业务插件不能通过这些实现 API 调用其他插件；它们使用共享端口。新增跨插件能力时，应先定义公共端口及服务槽，再由生产者发布和消费者注入。

`agent-wire` 只依赖 serde 和 serde_json，不依赖领域端口、Cordis、HTTP 运行库或插件实现。服务端消费公共请求、错误和事件响应 DTO；SDK 使用同一请求定义和原始事件 Envelope，在 SDK 内完成会话绑定、游标连续性及重连策略校验。服务端引用真实存储状态的投影和 SDK 的消费者视图可以保留本地适配，避免把宿主句柄或客户端错误类型带进 wire。

`clients/agent-client-sdk` 提供通信实现，通过 `protocol` 重新导出公共 wire 契约。它不属于纯 L0 接口目录。客户端只能消费公开契约和 SDK，不能依赖进程内 Service 槽或业务插件的生产实现；集成测试可以使用真实服务端夹具。

## 依赖

```mermaid
flowchart TD
    Host[app/agent-server：选择与装配] --> Plugins[plugins/业务域/实现]
    Host --> Contracts[commons/contracts/*：L0]
    Plugins --> Contracts
    Plugins --> Cordis[kernel/cordis-kernel]
    Plugins --> Common[commons：通用基础设施]
    Contracts --> Cordis
    Contracts --> Common
    Clients[客户端与 SDK] --> Wire[commons/contracts/wire]
    Host --> Wire
```

以下依赖不允许出现在普通依赖、构建依赖或平台专属生产依赖中：

- 插件 → 其他插件实现。
- 插件 → server 或客户端。
- commons → 业务插件或应用，包含通过中间公共 crate 间接引入实现的方式。
- wire → 领域端口、进程内 Service、HTTP 运行库或业务实现。
- Cordis → CodeAgent 业务层。
- 客户端生产代码 → 插件实现、服务端或进程内 Service 槽。

集成测试可以把真实实现作为 `dev-dependencies`，例如用 SQLite 验证记忆、身份和恢复端口。

## 生命周期与事务

每个插件用 `src/plugin.rs` 作为 Cordis 适配入口；较大的适配放在 `src/plugin/`。这里负责依赖声明、服务发布、代次接纳和清理。业务算法放在职责模块中。

公共 Service 是接口句柄。实际代次和资源由插件持有：卸载后旧句柄停止接纳，重新挂载不会使旧句柄复活。已经接纳的同步事务返回真实提交结果；在途后台任务继续持有实例租约，直到实际工作退出。

`AppService` 的公共锁通过 `AppGuard` 操作协调器，不暴露 `AppState`。持久化回调仍在原临界区内执行，失败时保持原队列并返回原错误。文件发布端口把发布许可传入真实文件后端，许可保留到原子发布和同步结束。

人工维护的存储端口允许已接纳操作收束；是否接纳新维护命令由维护插件的代次和活动租约控制。业务停写与进程停止仍使用不同信号。

## 运行底座、企业扩展与发布边界

Context、Fiber、Registry、Service 和通用生命周期只由 `kernel/cordis-kernel` 实现。`app/agent-server` 的进程运行支撑和 bootstrap 使用该框架完成启动、依赖装配、监督和关闭；`agent-loop` 负责业务 Turn 循环。不会再建立一套重复的 `core/runtime/kernel`。

企业模型接入、SSO、审批规则和安全策略可通过版本化 Worker/WASI 协议外置；Core 继续拥有调用身份校验、最终授权、审批门禁、沙箱、资源限制和代次隔离。本机凭据与现有模型后端仍保留可运行的默认实现，企业策略不能绕过 Core 的执行边界。

当前仍是同一仓库和 Workspace。TUI、Gateway、企业插件独立发布时使用版本化 SDK、wire 和外部协议，不直接依赖 Core 实现源码；独立仓库和 Workspace 拆分在公开版本及兼容测试稳定后推进。TUI 的 surface/feature/framework 分层属于消费端后续调整，不改变 Core 的 L0 或插件生命周期边界。

## 检查

```powershell
python -B scripts/check_plugin_boundaries.py
python -B scripts/check_test_layout.py
cargo test --workspace --all-targets --locked
```

依赖检查同时检查平台专属依赖、公共层反向依赖和 Cordis 适配位置，CI 在编译前执行。测试仍保留 MVP 的真实运行路径，不以空实现替换现有能力。


`commons/plugin-package` 是可复用验证基础设施，不拥有安装、选版或路由策略。管理器选择信任根并消费验证结果；执行插件只接受验签流程生成的包。`PackageView` 仅提供只读数据，普通状态 Schema 解析也不授予已验签身份。插件可依赖这些通用基础设施，但不能依赖其他插件实现。
