# 插件目录与依赖边界

业务实现统一放在 `plugins/`，插件之间通过 `commons/contracts/` 中的接口和数据类型协作。`app/agent-server` 选择具体实现、装配运行时和本机资源，并提供 HTTP、SSE、WebSocket 接入。`kernel/` 只保留通用 Cordis 框架。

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
    worker-protocol/              # Protobuf 生成入口和 Worker 协议
    worker-host/                  # Worker 会话、连接和远程调用端口
    edge/                         # 传输接纳及监听服务端口
    proto/                        # .proto、描述符及协议检查
    schemas/                      # JSON Schema、登记表及验证夹具
  agent-local-credentials/        # 本机凭据基础设施
  runtime-activity/               # 通用接纳租约、暂停代次和排空机制
  runtime-health/                 # 通用健康窗口、基线和熔断机制
kernel/
  cordis-kernel/                  # 通用插件运行时
plugins/
  agent-app/                     # Session 队列、幂等缓存、内存状态恢复
  agent-loop/                    # 模型—工具 Turn 执行循环及检查点
  agent-config/                  # 配置发布、历史及热更新
  agent-capability-gateway/      # 最终权限、审批状态和授权代次
  agent-plugins-policy/          # 可替换的规则建议
  agent-plugins-model/           # 模型实现及 Provider 代次
  agent-plugins-tool/            # 工具实现、目录及门禁适配
  agent-plugins-memory/          # 检索、作用域及记忆写入
  agent-storage-sqlite/          # SQL 事务、受控文件及存储端口实现
  agent-recovery/                # 恢复扫描、计划和执行协调
  agent-sessions/                # 创建、分支、生命周期、删除、导出及读取端口的代次
  agent-turn-storage/            # Turn 接纳、上下文、原子迁移及快照端口的代次
  agent-events/                  # 经过验证的持久事件读取代次
  agent-notifications/           # 收件箱代次
  agent-approval/                # 持久审批端口的代次
  agent-effects/                 # 副作用账本、产物派发、证明和排空
  agent-scheduler/               # 调度任务的启动、停止及排空
  agent-background/              # 维护、凭据刷新、通知投递和运行监督的任务生命周期
  agent-maintenance/             # 人工维护确认、停写、排空、快照及恢复接纳
  agent-identity/                # 设备身份、短期令牌、浏览器 nonce 与 CSRF
  agent-observability/           # 工具及存储度量出口的代次
  agent-edge/                    # 本机传输的生命周期
  agent-plugin-manager/          # 包验签、安装和版本路由实现
  agent-worker-host/             # Worker RPC 与远程连接实现
  agent-executor/                # 原生 Worker 进程和隔离实现
  agent-wasm-host/               # Wasmtime / WASI 实现
codeagent-plugin-tutorial/       # Cordis 框架教程和示例
```

`agent-loop` 原名 `agent-kernel`。它的职责是 Agent Turn 的执行循环，与通用框架 `cordis-kernel` 分开。已有的 Service 名称、持久标识和消息格式继续兼容现有运行数据。

## 契约归属

`commons/contracts` 是 L0 的统一位置，不是无归属的工具箱。模块仍由相应业务负责人维护；修改接口必须同时考虑生产者和消费者。

| 内容 | 位置 | 示例 |
|---|---|---|
| 与传输无关的请求、结果、错误和端口 | `domain/src/` | `MemoryStore`、`RecoveryTarget`、`PackageView`、`PluginRouting`、Session/Turn 存储端口 |
| 不携带实现类型的 Cordis 服务槽 | `services/src/` | `AppService`、`ProfileService`、`ModelProviderService`、`ToolGatewayService`、`PolicyService`、Session/Event/Recovery 服务 |
| Worker 和传输接口 | `worker-host/`、`edge/`、`worker-protocol/` | 会话工厂、连接、远程请求、监听服务 |
| 对外线协议与结构校验 | `proto/`、`schemas/` | Protobuf、JSON Schema、协议夹具 |

契约中可以包含数据校验、规范编码及跨插件共享的不变量。模型请求算法、队列管理、数据库事务、文件发布、安装验签、进程启动和插件代次控制留在实现中。不会把所有 `pub` 类型搬进公共目录。

实现 crate 的构造器和本机宿主工厂仍由组合根调用，例如安装包验签、创建 Wasmtime 宿主和启动本机进程。业务插件不能通过这些实现 API 调用其他插件；它们使用共享端口。新增跨插件能力时，应先定义公共端口及服务槽，再由生产者发布和消费者注入。

## 依赖

```mermaid
flowchart TD
    Host[app/agent-server：选择与装配] --> Plugins[plugins/*：具体实现]
    Host --> Contracts[commons/contracts/*：L0]
    Plugins --> Contracts
    Plugins --> Cordis[kernel/cordis-kernel]
    Plugins --> Common[commons：通用基础设施]
    Contracts --> Cordis
    Contracts --> Common
```

以下依赖不允许出现在普通依赖、构建依赖或平台专属生产依赖中：

- 插件 → 其他插件实现。
- 插件 → server 或客户端。
- commons → 业务插件或应用，包含通过中间公共 crate 间接引入实现的方式。

集成测试可以把真实实现作为 `dev-dependencies`，例如用 SQLite 验证记忆、身份和恢复端口。

## 生命周期与事务

每个插件用 `src/plugin.rs` 作为 Cordis 适配入口；较大的适配放在 `src/plugin/`。这里负责依赖声明、服务发布、代次接纳和清理。业务算法放在职责模块中。

公共 Service 是接口句柄。实际代次和资源由插件持有：卸载后旧句柄停止接纳，重新挂载不会使旧句柄复活。已经接纳的同步事务返回真实提交结果；在途后台任务继续持有实例租约，直到实际工作退出。

`AppService` 的公共锁通过 `AppGuard` 操作协调器，不暴露 `AppState`。持久化回调仍在原临界区内执行，失败时保持原队列并返回原错误。文件发布端口把发布许可传入真实文件后端，许可保留到原子发布和同步结束。

人工维护的存储端口允许已接纳操作收束；是否接纳新维护命令由维护插件的代次和活动租约控制。业务停写与进程停止仍使用不同信号。

## 检查

```powershell
python -B scripts/check_plugin_boundaries.py
python -B scripts/check_test_layout.py
cargo test --workspace --all-targets --locked
```

依赖检查同时检查平台专属依赖、公共层反向依赖和 Cordis 适配位置，CI 在编译前执行。测试仍保留 MVP 的真实运行路径，不以空实现替换现有能力。
