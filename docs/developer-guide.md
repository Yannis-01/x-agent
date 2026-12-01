# CodeAgent 开发指南

本文面向在 CodeAgentCore 中开发 CodeAgent 的开发人员，说明代码归属、Cordis 接入、本地调试和分层验证。日常开发按[功能开发 SOP](development-sop.md)执行。

第 1 至第 6 节描述当前代码和可执行流程；第 7 节是后续改造建议，其中的目录和接口不代表已经实现。当前接线以源码为准，插件实现 `Plugin` 并在 `PluginRunContext` 中发布服务和登记清理。公开 API 统一从 [Rust Cordis API 与 Tutorial](rust-cordis-api/index.html) 阅读，源码见[插件接口](../crates/cordis/cordis-rs/src/plugin.rs)与[运行上下文](../crates/cordis/cordis-rs/src/resources.rs)。CodeAgent 接入练习见[插件开发教程](plugin-development/index.md)。

## 1 先确定开发边界

目录首先服务于职责归属和独立验证。业务按能力组织，Cordis 适配把能力纳入运行时管理。增加一个功能前，分别判断以下边界：

| 边界 | 回答的问题 | 划分依据 |
|---|---|---|
| 业务模块 | 哪些代码放在一起 | 共同变化的规则、状态与数据 |
| Rust crate | 哪些接口需要独立维护 | 编译依赖、公共 API、复用和维护责任 |
| Cordis Plugin | 谁启动和停止这些能力 | 独立启停、配置更新、服务替换和资源清理 |
| Worker 或 WASI | 是否需要隔离执行 | 故障边界、权限限制和独立交付 |

一个插件可以发布多个相关服务，共用生命周期的业务模块可以由同一个插件管理。CodeAgent 的每个已交付 L2 唯一对应一个 crate；crate 内可包含多个组件插件，由同一 L2 的工厂统一装配。新增能力先核对[逻辑插件清单](../contracts/core-plugins.json)及[插件目录与依赖边界](plugin-boundaries.md)，按已有 L2 归属增加模块；新增 L2 需要同步契约与清单。

业务计算尽量能通过注入模型、工具、时钟或存储端口独立验证。资源在创建时明确清理责任；跨模块共享状态时明确写入者、并发规则和版本约束。

### 1.1 从应有行为推导插件设计

设计插件时，先从业务目标和正确性要求出发，写清插件应该提供什么能力、拥有哪些状态和资源、依赖谁，以及启动、取消、停止和换版时应发生什么。再把这些要求映射到当前 rust-cordis 的接口和实现，逐项确认哪些可以直接表达，哪些存在差距。

已有 API 和示例用于验证设计能否落地。遇到现有接口难以表达的需求，要保留原本的设计目标和验收标准，分析差距来自业务设计、宿主接线、框架能力缺失还是框架实现缺陷。不能因为 workaround 能跑通，就把绕行方式当成插件长期应有的设计。

### 1.2 区分插件问题与框架问题

定位时记录期望行为、实际行为、所用版本和复现证据，尽量缩小到不依赖完整 Agent 的最小场景。接口存在但调用方式复杂、要求业务重复承担通用生命周期职责等情况，也应评估是否属于框架抽象或接口可用性问题。

| 归因 | 判断依据 | 处理责任 |
|---|---|---|
| 插件设计或使用问题 | 业务职责、状态所有权、依赖声明或 API 使用不符合约定；框架已有机制可以正确表达需求 | 插件负责人修正设计或使用方式 |
| 应用或宿主接线问题 | 能力本身可用，但消费者、配置、权限或执行路由没有正确连接 | 对应应用或宿主负责人修正接线 |
| rust-cordis 能力或接口缺失 | 合理的通用需求无法通过公开接口表达，需要旁路框架或重复实现通用机制 | 向框架负责人提交需求与最小场景，双方确认长期接口 |
| rust-cordis 实现缺陷 | 公开接口承诺了相应行为，但最小复现显示实现不满足契约 | 向框架负责人提交复现和回归条件 |
| 待定位或共同问题 | 证据尚不足，或插件设计与框架接口需要共同调整 | 记录已知事实、候选原因和下一步验证，由双方继续定位 |

例如，当前 `TextOperation` 固定枚举首先属于 CodeAgent 的工具调用契约，不能仅因扩展工具需要跨层修改，就归因为 rust-cordis 缺陷。反过来，如果生命周期或服务调用的最小复现不满足框架契约，也不能只在插件侧无限叠加补偿逻辑。

### 1.3 用临时方案推进并跟进长期修复

框架问题与插件交付分别跟进：默认先用能够保持约定行为的 workaround 推进开发，同时把问题反馈给 rust-cordis 负责人。暂不能覆盖的场景写清验收范围，不把等待框架修复作为所有开发工作的前置条件。

发现问题时，在 [rust-cordis followup 台账](cordis-followups.md)登记编号、归因证据、插件和框架负责人、反馈状态、临时方案以及替换条件。反馈附带期望行为、最小复现、框架版本或提交、影响和建议接口；关联实际的 issue、讨论或反馈记录，区分“待反馈”与“已反馈”。归因未确认时先标为待定位，不丢失跟进责任。

临时逻辑尽量收敛在适配层，代码旁标注 followup 编号、绕行原因和移除条件，补充行为与清理的回归验证。长期设计目标保留在跟进项中，避免临时方案成为后续模块的默认依赖。

框架升级、修复版本发布或接口合入时，插件负责人复查关联项，验证框架行为并替换临时逻辑，完成临时代码、配置和补偿逻辑清理及文档更新。随后在最终提交状态下重新执行原最小复现、插件生命周期和受影响的业务及应用回归，特别核对原问题与失败清理行为。以清理后的通过结果、实际接入版本和最终提交作为关闭证据；框架侧修复完成时，插件侧仍未完成迁移与最终验证的项继续保持开放。

## 2 当前代码放在哪里

物理目录以[插件目录与依赖边界](plugin-boundaries.md)和[逻辑插件清单](../contracts/core-plugins.json)为准，与架构文档的[开发视图](codeagent-architecture.md#372-开发视图)和[系统逻辑视图](codeagent-architecture.md#35-系统逻辑视图)对应。`apps/server` 是薄进程入口，`crates/core/bootstrap` 负责启动装配、HTTP 路由及关停，Agent 循环位于 `agent-runtime`。第 7 节的建议沿用这些目录边界。

| 开发分区 | 开发内容 | 当前目录或入口 | 职责 |
|---|---|---|---|
| `crates/core/contracts/` | 公共领域端口与进程内服务 | [core-contracts](../crates/core/contracts/core-contracts/src)、[core-services](../crates/core/contracts/core-services/src)、[core-domain-events](../crates/core/contracts/core-domain-events/src) | 领域类型、端口、Service 与持久事件契约 |
| `crates/core/wire/` | 对外传输 DTO | [core-wire](../crates/core/wire/core-wire/src) | HTTP、错误与事件传输类型 |
| `crates/cordis/` | Cordis 通用机制与插件门面 | [cordis-rs](../crates/cordis/cordis-rs/src)、[cordis-plugin-sdk](../crates/cordis/cordis-plugin-sdk/src) | 生命周期、依赖、服务、事件和资源所有权 |
| `crates/core/plugins/execution-and-scheduling/` | Agent 执行与后台任务 | [agent-runtime](../crates/core/plugins/execution-and-scheduling/agent-runtime/src)、[background-jobs](../crates/core/plugins/execution-and-scheduling/background-jobs/src) | Agent 循环、应用协调、恢复与任务调度 |
| `crates/core/plugins/context-management/` | 会话、存储与记忆 | [session-management](../crates/core/plugins/context-management/session-management/src)、[memory-management](../crates/core/plugins/context-management/memory-management/src) | 会话状态、SQLite 持久化及检索 |
| `crates/core/plugins/model-management/` | 模型实现与服务发布 | [model-providers](../crates/core/plugins/model-management/model-providers/src)、[model-access](../crates/core/plugins/model-management/model-access/src) | 请求编码、响应解码、流处理与 Provider 服务 |
| `crates/core/plugins/tools-and-extensions/` | 工具与扩展管理 | [tool-execution](../crates/core/plugins/tools-and-extensions/tool-execution/src)、[extension-management](../crates/core/plugins/tools-and-extensions/extension-management/src) | 工具目录、网关、包校验与管理 |
| `crates/core/plugins/agent-permissions-and-security/` | 审批与安全 | [authorization-and-approval](../crates/core/plugins/agent-permissions-and-security/authorization-and-approval/src)、[security-checks](../crates/core/plugins/agent-permissions-and-security/security-checks/src) | 调用授权、审批及安全检查 |
| `crates/core/plugins/infrastructure/` | 基础设施与隔离 | [基础设施插件](../crates/core/plugins/infrastructure) | 配置、凭据、隔离宿主、装配、诊断与更新 |
| `crates/core/plugins/interfaces-and-services/` | SDK 与 CLI 接入 | [接口插件](../crates/core/plugins/interfaces-and-services) | 事件接入、通知及命令分类 |
| `crates/core/plugins/observability/` | 可观测性 | [observability-service](../crates/core/plugins/observability/observability-service/src) | 工具与存储遥测服务 |
| `crates/core/bootstrap/` | 启动装配与宿主接线 | [bootstrap/src](../crates/core/bootstrap/src) | 实现选择、路由、运行版本、关停及尚未迁出的协调逻辑 |
| `apps/server/` | 进程入口与应用集成测试 | [main.rs](../apps/server/src/main.rs)、[tests](../apps/server/tests) | 调用 bootstrap 并验证完整服务 |
| `clients/` 与 `core-sdk` | Web、TUI 和客户端通信 | [clients](../clients)、[core-sdk](../crates/core/contracts/core-sdk) | 展示、交互和公开协议消费 |
| `docs/` 与 `examples/plugins/` | 设计与开发示例 | [开发 SOP](development-sop.md)、[插件示例](../examples/plugins) | 职责、决策、可运行例子和交付流程 |

跨语言 Proto 与 Schema 位于根目录 [contracts/proto](../contracts/proto) 和 [contracts/schemas](../contracts/schemas)，Worker 协议的 Rust 编译入口位于 [external-wire](../crates/compatibility/external-wire)。数据库迁移随会话存储实现维护，通用资源接纳、健康及包校验机制位于 `crates/common/`。插件之间通过公共端口和 Service 协作，生产依赖不得引用其他 L2 的具体实现；bootstrap 作为组合根选择具体构造器。

修改工具或模型业务时，优先在对应能力模块完成；涉及审批、持久化或实际执行的行为，还需要沿当前生产调用链修改。修改客户端时，通过公开协议连接服务端。

### 2.1 插件 crate 内部布局

`crates/core/plugins/` 下的 crate 遵守根目录 [AGENTS.md](../AGENTS.md)，按八个业务域归属到已有 L2。例如，在 `tools-and-extensions/tool-execution` 中新增搜索业务模块时，可以采用下面的布局；`tools/search.rs` 是假设的模块位置，尚不代表仓库已交付搜索工具。

```text
crates/core/plugins/<业务域>/<L2>/
├─ Cargo.toml
├─ src/
│  ├─ lib.rs                  公共类型导出
│  ├─ tools/
│  │  └─ search.rs            业务实现，按实际职责命名
│  ├─ descriptor.rs           L2 标识与描述符
│  ├─ plugin.rs               Cordis 适配入口
│  └─ plugin/
│     └─ factory.rs           统一工厂与显式停用句柄
└─ tests/
   ├─ plugin.rs               生命周期主集成套件
   ├─ contract.rs             L2 工厂与逻辑归属
   ├─ unit/
   │  └─ tools/search/tests.rs
   ├─ support/
   └─ fixtures/
```

生命周期实现、类型化 Service 发布和代次控制集中在 `plugin` 模块，业务实现保留在职责模块，公共类型通过 crate 根重新导出。测试和独立测试辅助文件放在与 `src/` 同级的 `tests/` 中。需要访问私有接口时，由源模块使用 `#[cfg(test)]` 和 `#[path = "..."]` 声明入口，具体路径按源文件位置计算。

沿用上例，`tool-execution/Cargo.toml` 声明与目录和逻辑清单一致的元数据：

```toml
[package.metadata.codeagent]
domain = "tools-and-extensions"
plugin_id = "tool_execution"
logical_plugins = ["tool_execution"]
```

在已有 L2 内增加模块时沿用其 crate 和元数据。新增已交付 L2 时，同步工作区成员、使用方依赖及 `contracts/core-plugins.json`，通过既有生成脚本更新描述符；公共端口和 Service 放在 `crates/core/contracts/`，传输 DTO 放在 `crates/core/wire/core-wire/`。新增或调整归属后运行目录、描述符和依赖边界门禁。

### 2.2 当前工具扩展限制

当前公共调用契约中的 [TextOperation](../crates/core/contracts/core-contracts/src/model.rs) 只有 `Uppercase`、`CountCharacters`、`SaveArtifact` 三种操作。[TextToolCatalog](../crates/core/plugins/tools-and-extensions/tool-execution/src/plugin/text_catalog.rs) 为这些操作提供模型描述，生产模型接线见 [wasi_memory.rs](../crates/core/bootstrap/src/service/wasi_memory.rs)。

普通 `ToolCatalog` 的注册和生命周期测试可以验证目录能力；生产模型使用的固定工具目录和实际执行路由需要另外接入。因此，新增 grep、读文件或 Shell 工具时，需要检查调用契约、模型描述与解码、执行路由、权限及必要的持久记录，不能只增加一个注册项。

当前工具是固定文本操作，不能直接把任意 JSON 工具参数接入生产调用链。通用工具契约属于第 7 节的后续改造。

## 3 当前怎样接入 Cordis

### 3.1 选择交付方式

| 方式 | 当前接入路径 | 代码变化怎样生效 |
|---|---|---|
| 编入宿主的 Rust 插件 | `Plugin`、`PluginRunContext` 和类型化 Service | 重编译并重启宿主；已编入实现可使用已有启停或替换机制 |
| 独立 Worker | 应用约定的角色协议和签名包 | 校验安装后，由宿主绑定、配置和启用流程接入 |
| WASI 模块 | 当前字节调用接口和支持的业务角色 | 按应用的签名包与角色装配流程接入 |

Worker 和 WASI 使用应用约定的协议，不能直接调用进程内全部 Cordis API。签名包安装、角色绑定和启用分别验收，不能把安装成功作为能力已接入的证据。当前角色与生命周期以[插件系统](plugin-system.md)和宿主源码为准；外部插件示例见[教程说明](plugin-development/external-plugins.md)。

### 3.2 原生插件接入步骤

1. 在业务模块实现能力、输入校验和业务错误，确定其依赖端口。
2. 在 `plugin.rs` 实现 `Plugin`，区分原始 `Config` 与准备后的 `Input`。用 `prepare` 校验和转换配置；需要随运行结束清理的资源在 `apply` 中创建并登记。
3. 对需要运行时解析的服务声明 `InjectSpec`，在运行上下文中读取相应服务。已有后端也可以通过可信装配显式传入配置，保留相应的代次和生命周期约束。
4. 为服务实现 `Service`，用 `context.provide(Arc<S>)` 发布，资源随当前运行代次清理。返回的 `ServicePublication<S>` 表示本次发布，退出代次时由框架撤回。
5. 用 `PluginRunContext::defer` 登记自定义清理，用 `on` 注册监听。自行创建的后台任务或子进程必须有取消与等待结束的清理逻辑。宿主持有插件句柄，在关停时等待 `dispose()` 并检查清理报告。
6. 由应用启动接线选择具体实现，把已发布服务绑定到实际消费者，再验证业务调用。

最小启动示例见 [hello/main.rs](../examples/plugins/lifecycle/hello/main.rs)，业务类型与 Cordis 适配分别见 [greeting.rs](../examples/plugins/lifecycle/hello/greeting.rs) 和 [plugin.rs](../examples/plugins/lifecycle/hello/plugin.rs)。当前生产适配可参考[模型插件](../crates/core/plugins/model-management/model-providers/src/plugin.rs)和[工具插件](../crates/core/plugins/tools-and-extensions/tool-execution/src/plugin.rs)。

当前内建服务的集中装配入口是 [runtime_plugins.rs](../crates/core/bootstrap/src/service/runtime_plugins.rs)，模型和工具接线还涉及 [wasi_memory.rs](../crates/core/bootstrap/src/service/wasi_memory.rs) 及具体 Worker、WASI 路径。新增能力需要沿使用方检查，不能只挂载未被消费的服务。

### 3.3 生命周期与调用约束

| 场景 | 开发要求 |
|---|---|
| 后台任务、监听、连接 | 创建时登记清理，结束时取消并等待实际工作收束 |
| 旧服务引用仍被保存 | 代次校验与登记进行中调用须相对于停止准入原子完成，不能只依赖撤销目录发布 |
| 调用跨越在线换版 | 由调用方与宿主明确保留执行版本和资源生命周期；普通 `Arc<S>` 不保证旧调用可继续执行 |
| 两个实现替换同一能力 | 使用同一个服务类型；相同服务名不能代替类型一致性 |
| 插件依赖 | 用 `InjectSpec` 声明必需或可选依赖；查找时核对服务类型、Realm、Fiber 状态和调用代次 |
| 启动或更新失败 | 检查实际 Fiber 状态、更新结果和清理报告，不能只检查句柄是否返回 |

通过 `Context::get` 取得的 `ServiceRef<S>` 应使用 `call` / `call_async` 调用，由框架登记调用并保留发布方资源。直接持有普通 `Arc<S>`、调用原始业务方法或启动脱离调用范围的后台工作时，需要由插件或宿主建立调用准入与停机清理的同步协议，单独检查代次取消信号不能形成排空屏障。可在同一临界区内确认准入仍开放、代次有效并登记进行中调用，成功取得调用保留后才访问资源或执行副作用；清理方使用同一协议关闭准入，按约定决定是否向已接纳调用发出取消信号，但必须等待所有已接纳调用实际结束，最后释放它们依赖的资源。发出取消信号不能替代等待调用退出。调用保留须在成功、错误和取消等退出路径释放，业务执行和等待排空在锁外进行。

因此，与停机竞争的调用只能有两种结果：先完成准入登记，由清理方等待其结束；或停止准入先完成，调用被拒绝。不能把代次预检查与登记拆成两个可被停机穿过的步骤。上述同步协议是插件与宿主需要落实和验证的要求，服务发布、取消信号与撤回目录本身不会自动为普通业务调用提供这一保证。

`ServiceRealm`、`EventScope` 和资源所有者各有用途；它们不能替代 Worker 或 WASI 的隔离。生命周期与服务语义见[插件运行时设计](plugin-runtime-architecture.md)，实际调用以当前接口与测试为准。

## 4 当前怎样本地运行和调试

### 4.1 准备开发环境

以下 PowerShell 命令均在当前检出的仓库根目录执行；使用独立 worktree 时，在该 worktree 自己的根目录执行，保持在当前检出。准备支持 Rust 2024 Edition 的 Rust/Cargo 工具链与 Python 3.11+，Web 测试使用 Node.js 22 或更高版本（CI 使用 22）。环境准备见[教程环境说明](plugin-development/01-setup.md)。编译需要与 Rust target 匹配的本机构建工具；涉及协议编译时需要 `protoc`，浏览器和容器专项分别需要对应浏览器和 Docker 环境。

```powershell
cargo --version
cargo run --locked -p codeagent-plugin-tutorial --example hello
```

预期示例正常退出并打印 `Hello, CodeAgent!`。首次准备环境使用 `--locked`，依赖已经缓存后才按需使用 `--offline`。使用独立检出时按本机环境配置 Cargo 缓存与 `PROTOC`，从仓库已提交的入口执行这些步骤。

### 4.2 先调业务，再调插件

业务问题先运行对应单元测试；服务发布、依赖和清理问题运行插件集成测试。例如，工具目录的生命周期可用现有集成套件验证：

```powershell
cargo test --locked -p codeagent-plugin-tool-execution --test plugin
cargo test --locked -p codeagent-plugin-tool-execution --test plugin -- --nocapture
```

该现有用例验证工具目录发布、读取、调用及撤销后的目录查询。它不证明生产模型已接入新工具，也不覆盖所有旧引用和排空场景。

在 IDE 中调试相应测试，将断点放在业务方法、`prepare`、`apply` 和清理回调。需要独立调试测试进程时，用以下命令编译，并从 `compiler-artifact` 消息的 `executable` 字段取得本次产物路径，避免匹配旧的哈希文件：

```powershell
cargo test --locked -p codeagent-plugin-tool-execution --test plugin --no-run --message-format=json
```

### 4.3 运行完整服务

这里启动的是 `codeagent-server` 本机 Agent 后端：它提供会话、Turn、模型与工具执行入口、HTTP API 和事件传输，同时在 `/ui` 提供 Web 工作台。Web、CLI 和 TUI 是连接同一后端的消费端，模型 Provider 则是后端调用的另一项服务。

服务需要本地启动环境提供 `CODEAGENT_BEARER_TOKEN`。手动调试新实例时，可以在当前 PowerShell 会话中生成临时开发令牌；客户端使用相同令牌，真实凭据不写入代码和日志。

```powershell
$env:CODEAGENT_BEARER_TOKEN = [Guid]::NewGuid().ToString('N')
cargo run --locked -p codeagent-core --bin codeagent-server -- `
  --data-dir ./tmp/dev-instance `
  --bind 127.0.0.1:18765
```

| 参数或环境变量 | 含义 |
|---|---|
| `CODEAGENT_BEARER_TOKEN` | 传给本次服务进程的开发认证令牌；客户端连接时需要匹配的认证凭据 |
| `--locked` | Cargo 使用已提交的 `Cargo.lock`，需要改动锁文件时直接失败 |
| `-p codeagent-core` | 选择要构建和运行的 Rust package |
| `--bin codeagent-server` | 选择该 package 中的服务端可执行程序 |
| Cargo 参数后的 `--` | 后续参数传给 `codeagent-server`，不再由 Cargo 解析 |
| `--data-dir ./tmp/dev-instance` | 本次服务实例的数据目录，保存持久状态等本机数据；此相对路径基于启动命令所在的仓库根目录，与仓库代码目录、模型数据目录分别配置 |
| `--bind 127.0.0.1:18765` | CodeAgent 后端监听的回环 IP 与端口；本例显式选择开发端口，客户端地址必须与之匹配 |

Web 入口为 `http://127.0.0.1:18765/ui`，API 仍需认证。使用单独的数据目录和回环端口；不同并发调试实例分别配置目录和端口。同一实例的数据不要与正式运行目录混用。

上述命令启动本机服务；模型执行还需要已启动的本机 OpenAI-compatible 端点。在启动参数中追加下列选项，并替换为实际地址和模型标识：

```text
--model-address <回环地址:端口> --model <模型标识>
```

| 参数或环境变量 | 含义 |
|---|---|
| `--model-address` | 后端访问的本机 OpenAI-compatible 模型端点，填写 IP 和端口，如 `127.0.0.1:18080`；与 CodeAgent 自己的 `--bind` 地址分别配置 |
| `--model` | 传给该模型端点的模型标识；与 `--model-address` 成对提供，值由实际模型服务决定 |
| `CODEAGENT_MODEL_TOKEN` | 手动启动时向模型端点提供的 Bearer 凭据，与客户端访问 CodeAgent 的令牌用途不同 |
| `--model-streaming true` | 让后端按约定的 SSE 协议读取模型正文增量及用量；仅在模型端点支持该协议时启用 |

模型端需要 Bearer 时，使用现有模型凭据配置流程；手动启动兼容 `CODEAGENT_MODEL_TOKEN`。端点支持约定的 SSE 和用量回执时，才追加 `--model-streaming true`。当前 `--model-address` 接受回环地址，不能直接填远端 HTTPS URL。

Windows 下要在第二个终端使用系统凭据，先在服务启动参数中追加 `--windows-client-credentials`。这是无需取值的开关，会为本次地址在当前登录会话的系统凭据库中写入并续签短期设备令牌。例如，先正常停止前面的调试实例，再在已设置服务令牌的终端运行：

```powershell
cargo run --locked -p codeagent-core --bin codeagent-server -- `
  --data-dir ./tmp/dev-instance `
  --bind 127.0.0.1:18765 `
  --windows-client-credentials
```

需要模型执行时，仍在此命令中追加前述模型地址、模型标识及必要的流式参数；`--windows-client-credentials` 只配置本机客户端设备凭据。

然后在同一 Windows 登录会话的第二个终端运行以下客户端命令；未设置 `CODEAGENT_BEARER_TOKEN` 时，CLI 或 TUI 会读取与地址匹配的设备令牌。下面两条 Cargo 命令分别查询服务状态、创建会话并进入终端交互，不会启动另一个服务端：

```powershell
$env:CODEAGENT_ADDRESS = '127.0.0.1:18765'
cargo run --locked -p core-sdk --bin codeagent-client -- server status
cargo run --locked -p agent-client-tui -- new workspace-local config-default '开发会话'
```

| 参数或环境变量 | 含义 |
|---|---|
| `CODEAGENT_ADDRESS=127.0.0.1:18765` | CLI / TUI 连接的 CodeAgent 后端地址，对应上面的 `--bind`；填写 IP 和端口，不带 `http://`、`/ui`，也不填模型 Provider 地址 |
| `server status` | `codeagent-client` 的命令，查询目标后端状态并退出 |
| `new` | TUI 子命令，向后端创建新会话，然后进入交互 |
| `workspace-local` | 新会话的 `workspace_id` 示例，是业务工作区标识，不是本机目录路径 |
| `config-default` | 新会话的 `config_profile` 示例，是配置标识，不是 YAML 文件路径；与工作区标识一起按当前服务配置和授权范围选择 |
| `'开发会话'` | 新会话标题，作为一个位置参数传入；标题含空格时保留引号 |

TUI 的位置参数顺序为 `new <工作区标识> <配置标识> <会话标题>`，解析入口见 [command.rs](../clients/tui/src/command.rs)。要打开已有会话，使用 `open <会话ID>`。

其他启动环境由可信启动器向客户端传入匹配的令牌。客户端命令见 [SDK 说明](../crates/core/contracts/core-sdk/README.md)和 [TUI 说明](../clients/tui/README.md)。

按 Ctrl-C 走正常排空流程。服务状态记录在数据目录的 `service-status.json`；页面关闭不会停止服务。恢复审批检查点的重启验证还需要稳定的检查点签名密钥，配置方式见[本机运行](operations-and-delivery.md#本机运行)。

### 4.4 当前调试注意事项

| 现象 | 原因与处理 |
|---|---|
| 修改 Web 文件后页面仍是旧内容 | [ui.rs](../crates/core/bootstrap/src/service/ui.rs) 用 `include_str!` 编译资源；重编译并重启服务端后刷新页面 |
| `RUST_LOG=debug` 没有打开模块日志 | [observability.rs](../crates/core/bootstrap/src/observability.rs) 使用固定 target 过滤，没有通过 `EnvFilter` 读取该变量；先使用断点或测试内的诊断输出 |
| 修改静态编入服务端的插件后实例未变化 | 重编译并重启服务端；独立教程宿主的源码热更新按[框架指南](cordis-plugin-guide.md)验证 |
| 服务就绪，但无法完成模型 Turn | 检查 Provider 是否配置、端点协议、凭据、模型标识以及最终持久结果 |
| Windows 隔离专项在受限环境失败 | 区分宿主权限或安全标签条件与业务失败；在满足条件的宿主会话重测并保留证据 |

Windows 宿主专项应在满足运行条件的宿主会话中执行本次 Cargo 构建的测试产物，并保存命令、环境与结果。浏览器专项显式配置本次服务端产物和浏览器路径。不要通过修改工作区安全标签来掩盖环境差异。

## 5 当前怎样验证

先运行与修改直接相关的测试，再完成提交门禁。下层通过只证明对应边界；被跳过的浏览器、平台或容器场景在验收中单独记录。

| 层次 | 证明什么 | 典型位置 |
|---|---|---|
| 业务单元 | 算法、输入边界、错误和状态规则 | 各 crate 的 `tests/unit/` |
| Cordis 生命周期 | 发布、依赖、失败清理、卸载和代次 | 能力 crate 的 `tests/plugin.rs` |
| 应用集成 | 模型与工具接线、审批、存储和恢复 | [apps/server/tests](../apps/server/tests) 及相关 crate 集成测试 |
| 客户端与协议 | 命令、事件、游标、断线恢复和版本 | [clients/web/tests](../clients/web/tests)、SDK 测试、`contracts/proto/tests` 和 `contracts/schemas/tests` |
| 平台专项 | Worker 隔离、子进程回收、凭据和宿主差异 | Worker、浏览器、容器专项与对应平台 CI |
| 用户路径 | 真实调用结果及最终持久状态 | 客户端连接实际服务的场景验收 |

### 5.1 Rust 提交基础门禁

```powershell
python -B scripts/check_ssot_layout.py
python -B scripts/generate_core_plugin_catalog.py --check
python -B scripts/check_plugin_boundaries.py
python -B scripts/check_test_layout.py
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
```

逐条检查退出码，前一条失败时先处理原因。纯文档修改检查内容、链接和差异即可；不要求为文档重新运行全套业务测试。Rust 变更的实际 CI 配置见 [ci.yml](../.github/workflows/ci.yml)，质量要求见[工程质量](engineering-quality.md)。

### 5.2 按改动增加专项

修改 Cordis 核心时，运行相关生命周期、服务依赖和清理场景，再完成核心测试与静态检查：

```powershell
cargo test --locked -p cordis-rs
cargo clippy --locked -p cordis-rs --all-targets -- -D warnings
cargo run --locked -p codeagent-plugin-tutorial --example dependency-chain
```

核心测试命令和可运行示例以对应 `Cargo.toml` 为准；新增 feature 或测试入口后同步更新此处的命令。Rust Cordis 接口或行为发生变化时，即使公开签名未变，也需要更新行为说明、受影响模块导读、教程和相关契约测试，再运行 `python -B scripts/cordis_api_audit/build_api_reference.py` 及其 `--check`；统一入口仍为 [API 与 Tutorial](rust-cordis-api/index.html)。参考[核心测试](../crates/cordis/cordis-rs/tests)与 [CI 配置](../.github/workflows/ci.yml)。

修改 Web 或公共契约时，按影响范围运行：

```powershell
$codeAgentWebTests = @(Get-ChildItem -LiteralPath ./clients/web/tests -Filter '*.test.mjs' -File |
    Sort-Object Name | ForEach-Object { $_.FullName })
node --test @codeAgentWebTests
python -B -m unittest discover -s contracts/schemas/tests
python -B -m unittest discover -s contracts/proto/tests
```

PowerShell 先枚举测试文件，再把实际路径逐项传给 Node.js，避免依赖测试运行器对通配符参数的支持。

真实浏览器用例需要本次构建的服务端和浏览器，通过 `CODEAGENT_TEST_SERVER`、`CODEAGENT_TEST_CHROME` 配置。记录浏览器用例是否实际执行。普通 Node 测试通过、但浏览器场景被跳过时，只能报告前者通过。

Worker、WASI、容器和恢复改动还应执行受影响的专项。普通工作区测试不会自动覆盖所有 `--ignored`、feature 或原生平台场景，具体环境和命令以对应 CI 为准。

## 6 当前功能验收如何收口

验收记录至少包含变更能力、执行命令、运行环境、通过或失败结果，以及跳过和未覆盖的场景。持久化、副作用和换版功能还需要记录所用配置或包版本，便于复现。

每项任务结束前还须审查本任务及涉及范围内的持久化内容，按根目录 `AGENTS.md` 清理确认已无用途的产物，并在清理后执行相称检查。纯文档修改同样适用；交付记录说明删除项、保留项及原因，没有可删内容时也明确记录。具体步骤和字段见[开发 SOP](development-sop.md#6-执行提交检查和受影响专项)。

新增工具时，核对完整路径：模型请求包含正确描述，调用被正确解码，参数与权限受控，实际执行返回预期结果，取消能收束工作，最终结果进入正确的 Turn。存在副作用时，还要验证审批、重复请求和结果未知后的处理。

重启、恢复和在线替换按各自行为验收：确认活动调用绑定的版本、后续调用的版本选择、失败候选的处理，以及恢复后的事件与状态一致性。不要把最小 Cordis 示例或单个目录测试的结果扩大为生产能力已完成。

## 7 后续改造建议

本节是待评审和实施的建议，不改变当前目录和开发入口。涉及架构决策时，按[架构与治理](architecture-and-governance.md)记录；实施后同时更新前面的当前流程。

### 7.1 收拢应用协调与服务端职责

`apps/server` 已收为薄入口，Agent 循环和应用协调已有 `agent-runtime`、后台任务已有 `background-jobs`。`TurnRunner`、部分调度、审批接线与版本选择仍在 `crates/core/bootstrap`。后续按用例逐步把业务协调收回所属 L2，bootstrap 保留协议入口、认证、实现选择及进程运行职责。

沿用[当前目录与依赖边界](plugin-boundaries.md)：Agent 执行业务进入 `execution-and-scheduling/agent-runtime`，后台任务进入 `background-jobs`，跨插件契约进入 `crates/core/contracts/`。公共协议、幂等、审批续跑、版本固定和关停行为以现有测试为迁移边界。

验收标准是应用用例能够通过注入公共端口在不启动 HTTP 服务的情况下验证，公开协议和已有持久行为保持约定。上述迁移是后续工作，具体范围和实现由对应 L2 负责人评审。

### 7.2 建立可扩展工具契约

持续增加代码工具前，设计工具身份、结构化参数、结果、取消、权限及版本绑定的共同契约，让新增能力主要修改工具实现和装配。当前 `TextOperation` 及其固定文本参数仍是现状。

改造时需要同步审查模型工具描述与解码、网关和执行器、Worker 或 WASI 角色、审批绑定及持久检查点的兼容性。验收可选一个具有真实参数结构的只读代码工具，证明模型声明、调用、权限、取消和结果回传完整贯通。

### 7.3 补齐开发支撑

现有 [Cordis 教程宿主与源码热更新](cordis-plugin-guide.md)用于受信任的本机插件开发，CodeAgent 产品进程中的自动加载和管理接入仍需单独建设。后续可增加符合 L2 规则的插件模板、统一的产品调试启动脚本和仅开发环境启用的日志过滤配置。模板包含业务模块、`plugin.rs`、生命周期测试和失败清理场景；启动脚本集中管理开发目录、端口及凭据。

上述待建设的产品支撑尚不能作为已有命令使用。实施时应验证新环境能按统一入口启动、调试和复现失败，并保持对真实生产接线的专项验证。
