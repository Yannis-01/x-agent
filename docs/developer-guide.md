# CodeAgent 开发指南

本文面向在 CodeAgentCore 中开发 CodeAgent 的开发人员，说明代码归属、Cordis 接入、本地调试和分层验证。日常开发按[功能开发 SOP](development-sop.md)执行。

本指南说明当前 Core 的开发流程。Cordis 框架的 API、生命周期和源码热更新用法由[框架插件指南](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/cordis-plugin-guide.md)维护；CodeAgent 接入练习见[业务插件课程](plugin-development/index.md)。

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

发现问题时，在 [rust-cordis followup 台账](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/cordis-followups.md)登记编号、归因证据、插件和框架负责人、反馈状态、临时方案以及替换条件。反馈附带期望行为、最小复现、框架版本或提交、影响和建议接口；关联实际的 issue、讨论或反馈记录，区分“待反馈”与“已反馈”。归因未确认时先标为待定位，不丢失跟进责任。

临时逻辑尽量收敛在适配层，代码旁标注 followup 编号、绕行原因和移除条件，补充行为与清理的回归验证。长期设计目标保留在跟进项中，避免临时方案成为后续模块的默认依赖。

框架升级、修复版本发布或接口合入时，插件负责人复查关联项，验证框架行为并替换临时逻辑，完成临时代码、配置和补偿逻辑清理及文档更新。随后在最终提交状态下重新执行原最小复现、插件生命周期和受影响的业务及应用回归，特别核对原问题与失败清理行为。以清理后的通过结果、实际接入版本和最终提交作为关闭证据；框架侧修复完成时，插件侧仍未完成迁移与最终验证的项继续保持开放。

## 2 当前代码放在哪里

物理目录以[插件目录与依赖边界](plugin-boundaries.md)和[逻辑插件清单](../contracts/core-plugins.json)为准，实现入口见[Core 实现导览](codeagent-architecture.md)，职责划分见[Design 开发视图](https://atomgit.com/rit-cac/CodeAgentDesign/blob/main/arch_spec/4%2B1视图/CodeAgent-code-view.md)。`apps/server` 是薄进程入口，`crates/core/bootstrap` 负责启动装配、宿主自有路由及关停，Agent 循环位于 `agent-runtime`。

| 开发分区 | 开发内容 | 当前目录或入口 | 职责 |
|---|---|---|---|
| `crates/core/contracts/` | Core 专有契约：依赖 Core 自身 crate 或传输运行时的 Service 槽、CLI 契约、插件清单与 OpenAPI 导出 | [core-runtime-services](../crates/core/contracts/core-runtime-services/src)、[core-plugin-catalog](../crates/core/contracts/core-plugin-catalog/src) | Service 槽与逻辑插件清单 |
| CodeAgentContracts（独立仓） | Agent 核心插件与公共能力的声明 | [core-contracts](https://atomgit.com/rit-cac/CodeAgentContracts/blob/master/crates/core-contracts/src)、[core-domain-events](https://atomgit.com/rit-cac/CodeAgentContracts/blob/master/crates/core-domain-events/src)、[core-wire](https://atomgit.com/rit-cac/CodeAgentContracts/blob/master/crates/core-wire/src) | 领域端口、持久事件语义与公共传输 DTO；Core 通过默认分支的 git 依赖引入 |
| `crates/core/plugins/execution-and-scheduling/` | Agent 执行与后台任务 | [agent-runtime](../crates/core/plugins/execution-and-scheduling/agent-runtime/src)、[background-jobs](../crates/core/plugins/execution-and-scheduling/background-jobs/src)、[后台任务设计](execution-and-scheduling/background-jobs-design.md) | Agent 循环、应用协调、恢复与任务调度 |
| `crates/core/plugins/context-management/` | 会话、存储与记忆 | [session-management](../crates/core/plugins/context-management/session-management/src)、[memory-management](../crates/core/plugins/context-management/memory-management/src) | 会话状态、SQLite 持久化及文件记忆 |
| `crates/core/plugins/model-management/` | 模型实现与服务发布 | [model-providers](../crates/core/plugins/model-management/model-providers/src)、[model-access](../crates/core/plugins/model-management/model-access/src) | 请求编码、响应解码、流处理与 Provider 服务 |
| `crates/core/plugins/tools-and-extensions/` | 工具与扩展管理 | [tool-runtime](../crates/core/plugins/tools-and-extensions/tool-runtime/src)、[extension-management](../crates/core/plugins/tools-and-extensions/extension-management/src) | 工具目录、网关、包校验与管理 |
| `crates/core/plugins/agent-permissions-and-security/` | 审批与安全 | [authorization-and-approval](../crates/core/plugins/agent-permissions-and-security/authorization-and-approval/src)、[security-checks](../crates/core/plugins/agent-permissions-and-security/security-checks/src) | 调用授权、审批及安全检查 |
| `crates/core/plugins/infrastructure/` | 基础设施与隔离 | [基础设施插件](../crates/core/plugins/infrastructure) | 配置、凭据、隔离宿主、装配、诊断与更新 |
| `crates/core/plugins/interfaces-and-services/` | SDK 与 CLI 接入 | [接口插件](../crates/core/plugins/interfaces-and-services) | 事件接入、通知及命令分类 |
| `crates/core/plugins/observability/` | 可观测性 | [observability-service](../crates/core/plugins/observability/observability-service/src) | 工具与存储遥测服务 |
| `crates/core/bootstrap/` | 启动装配与宿主接线 | [bootstrap/src](../crates/core/bootstrap/src) | 实现选择、宿主自有路由、运行版本、关停及尚未迁出的协调逻辑 |
| `apps/server/` | 进程入口与应用集成测试 | [main.rs](../apps/server/src/main.rs)、[tests](../apps/server/tests) | 调用 bootstrap 并验证完整服务 |
| `clients/agent-client-sdk/rust/` | Rust SDK | [codeagent-sdk](../clients/agent-client-sdk/rust) | 公开协议消费 |
| `docs/` 与 `examples/plugins/` | 设计与开发示例 | [开发 SOP](development-sop.md)、[插件示例](../examples/plugins) | 职责、决策、可运行例子和交付流程 |

跨语言 Proto 与 Schema 位于根目录 [contracts/proto](../contracts/proto) 和 [contracts/schemas](../contracts/schemas)，Worker 协议的 Rust 编译入口位于 [external-wire](../crates/compatibility/external-wire)。数据库迁移随会话存储实现维护，通用资源接纳、健康及包校验机制位于 `crates/common/`。插件之间通过公共端口和 Service 协作，生产依赖不得引用其他 L2 的具体实现，`scripts/check_plugin_boundaries.py` 中逐个登记的例外除外（例如为调用 `WorkspaceService` 而依赖 `workspace_management`）；bootstrap 作为组合根选择具体构造器。

修改工具或模型业务时，优先在对应能力模块完成；涉及审批、持久化或实际执行的行为，还需要沿当前生产调用链修改。修改客户端时，通过公开协议连接服务端。

### 2.1 插件 crate 内部布局

`crates/core/plugins/` 下的 crate 遵守根目录 [AGENTS.md](../AGENTS.md)，按八个业务域归属到已有 L2。例如，在 `tools-and-extensions/tool-runtime` 中新增搜索业务模块时，可以采用下面的布局；`tools/search.rs` 是假设的模块位置，尚不代表仓库已交付搜索工具。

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

沿用上例，`tool-runtime/Cargo.toml` 声明与目录和逻辑清单一致的元数据：

```toml
[package.metadata.codeagent]
domain = "tools-and-extensions"
plugin_id = "tool_execution"
logical_plugins = ["tool_execution"]
```

在已有 L2 内增加模块时沿用其 crate 和元数据。新增已交付 L2 时，同步工作区成员、使用方依赖及 `contracts/core-plugins.json`，通过既有生成脚本更新描述符；Agent 核心插件与公共能力的端口和 Service 槽放在 CodeAgentContracts 仓对应的 `<名称>-contracts` crate 中（端口在 crate 根模块，Service 槽在 `services` 模块），跨插件共享的基础契约在 `core-contracts`，尚未按单元归位的传输 DTO 在 `core-wire`；业务插件的端口、Service 槽和传输 DTO 放在 `crates/core/contracts/<插件>-contracts/`，例如 `updates-and-operations-contracts`；依赖 Core 自身 crate 或传输运行时的 Service 槽放在 `crates/core/contracts/core-runtime-services/`，其余 Core 专有的端口放在 `crates/core/contracts/`。新增或调整归属后运行目录、描述符和依赖边界门禁。契约仓的 git 依赖通过 SSH 拉取；Cargo 内置的 SSH 无法使用本机密钥时，加上 `--config net.git-fetch-with-cli=true` 让 Cargo 通过 git 命令行拉取。

### 2.2 当前工具扩展限制

当前公共调用契约中的 [TextOperation](https://atomgit.com/rit-cac/CodeAgentContracts/blob/master/crates/core-contracts/src/model.rs) 只有 `Uppercase`、`CountCharacters`、`SaveArtifact` 三种操作。[TextToolCatalog](../crates/core/plugins/tools-and-extensions/tool-runtime/src/plugin/text_catalog.rs) 为这些操作提供模型描述，生产模型接线见 [loopback.rs](../crates/core/bootstrap-runtime/src/service/loopback.rs)。

普通 `ToolCatalog` 的注册和生命周期测试可以验证目录能力；生产模型使用的固定工具目录和实际执行路由需要另外接入。因此，新增 grep、读文件或 Shell 工具时，需要检查调用契约、模型描述与解码、执行路由、权限及必要的持久记录，不能只增加一个注册项。

当前工具是固定文本操作，不能直接把任意 JSON 工具参数接入生产调用链。通用工具契约的迁移要求见[Design 开发视图](https://atomgit.com/rit-cac/CodeAgentDesign/blob/main/arch_spec/4%2B1视图/CodeAgent-code-view.md)。

## 3 当前怎样接入 Cordis

### 3.1 选择交付方式

| 方式 | 当前接入路径 | 代码变化怎样生效 |
|---|---|---|
| 编入宿主的 Rust 插件 | `Plugin`、`PluginRunContext` 和类型化 Service | 重编译并重启宿主；已编入实现可使用已有启停或替换机制 |
| 独立 Worker | 应用约定的角色协议和签名包 | 校验安装后，由宿主绑定、配置和启用流程接入 |
| WASI 模块 | 当前字节调用接口和支持的业务角色 | 按应用的签名包与角色装配流程接入 |

Worker 和 WASI 使用应用约定的协议，不能直接调用进程内全部 Cordis API。签名包安装、角色绑定和启用分别验收，不能把安装成功作为能力已接入的证据。当前角色与生命周期以[动态插件发布](operations-and-delivery.md#动态插件发布)和宿主源码为准；外部插件示例见[教程说明](plugin-development/external-plugins.md)。

### 3.2 原生插件接入步骤

1. 在所属 L2 的职责模块实现业务和输入校验，跨插件端口与 Service 放在 CodeAgentContracts 仓（Agent 核心与公共能力）或 `crates/core/contracts/`（Core 专有）。
2. 在 `src/plugin.rs` 通过 `cordis-plugin-sdk` 接入，声明依赖、发布服务并登记资源清理。接口写法见[框架插件指南](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/cordis-plugin-guide.md#声明依赖再发布和调用服务)。
3. 内置插件沿用 L2 的描述符与工厂，由 bootstrap 的默认装配选择实现；产品宿主通过 `HostAssembly` 追加自己的插件，再把发布的服务连接到实际消费者。
4. 用 `tests/plugin.rs` 验证启动、失败清理、旧引用和排空，用 `tests/contract.rs` 验证逻辑归属。

例如，工具目录的业务适配见[工具插件](../crates/core/plugins/tools-and-extensions/tool-runtime/src/plugin.rs)，模型适配见[模型插件](../crates/core/plugins/model-management/model-providers/src/plugin.rs)。默认装配的执行入口为 [runtime_plugins.rs](../crates/core/bootstrap/src/service/runtime_plugins.rs)；产品宿主从 `HostAssembly` 进入同一套装配计划。模型与工具路由还需核对 [loopback.rs](../crates/core/bootstrap-runtime/src/service/loopback.rs) 及对应 Worker/WASI 接线。

### 3.3 调用与关停验收

Core 消费方按[框架服务调用规则](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/cordis-plugin-guide.md#声明依赖再发布和调用服务)选择调用保留方式。直接持有原始业务引用或启动独立任务时，核对业务准入、取消、排空及资源释放；验收场景见[开发 SOP](development-sop.md#4-接入-cordis-并验证生命周期)。

### 3.4 宿主与装配

`crates/core/bootstrap` 是 Core 的组合根和组装入口：它创建 Cordis 运行时、按装配计划挂载默认插件、发布宿主能力并处理关停。业务插件和产品宿主不复制这段启动流程；产品宿主用 `HostAssembly` 在默认装配计划之外追加条目，再调用 `LocalService::open_with_assembly`：

```rust
use codeagent_plugin_configuration_and_feature_flags::Profile;
use core_bootstrap::{HostAssembly, LocalService};

let assembly = HostAssembly::default().with_post_assembly(MountProductPlugins);

let service = LocalService::open_with_assembly(
    &data_dir,
    "127.0.0.1:0".parse()?,
    "product-host-token",
    &Profile::default(),
    assembly,
)
.await?;
```

`HostAssembly` 还提供 `with_package_trust`、`with_feature_flags`、`with_policy_rules`、`with_declarative_hooks` 和 `with_launch`，分别注入插件包信任根、特性开关、附加能力规则、声明式 Hooks 与本次进程的启动方式。`with_pre_assembly` 与 `with_post_assembly` 是常用时机的语法糖；需要声明精确依赖时，用 `with_mount` 提交带 `provides`、`requires` 的 `PlanEntry`。宿主条目按注册顺序合并进装配计划：只依赖 `bootstrap.core` 的条目排在默认装配之前，依赖 `bootstrap.default` 的条目排在默认运行插件、声明式 Hooks 与设备凭据之后、边缘服务之前。`HostMount::mount` 在 `AssemblyContext` 内执行，可以调用 `mount` 挂载受信任插件，或通过 `state()`、`data_dir()` 读取当前状态与数据目录；返回错误会进入启动失败路径，逆序关停已挂载插件。完整示例见 [product_host.rs](../crates/core/bootstrap/examples/product_host.rs) 和[示例说明](../crates/core/bootstrap/examples/README.md)。

装配计划由 `crates/core/contracts/core-assembly` 的 `AssemblyPlan`、`PlanEntry` 与 `Batch` 描述：`provides`、`requires` 和 `optional` 声明服务依赖，`validate` 检查 ID 唯一且必需依赖闭合，`order` 计算稳定拓扑顺序，保证提供方先于消费方，同一就绪层级内保持输入顺序。默认装配的条目与顺序登记在 [default_plan.rs](../crates/core/bootstrap/src/service/default_plan.rs)，目前只用于校验；实际执行仍由 `runtime_plugins::mount` 与各 serve 入口的命令式挂载完成。[assembly_plan.rs](../crates/core/bootstrap/src/service/assembly_plan.rs) 把宿主条目与 `bootstrap.core_services`、`bootstrap.default_plugins`、`bootstrap.edge` 三个锚点合并后统一排序。

新增挂载点时必须让提供方先于消费方：为条目声明真实的 `provides` 与 `requires`；只有提供方可能缺席时才使用 `optional`，计划内存在提供方时它仍排在前面。仓库用两条自动检查守住这条约束：[startup_without_restart.rs](../crates/core/bootstrap/tests/integration/startup_without_restart.rs) 启动真实生产装配，要求插件在启动期间不因依赖晚发布而重启；[default_plan_order.rs](../crates/core/bootstrap/tests/integration/default_plan_order.rs) 校验默认装配声明是合法拓扑序，并用真实启动观察到的首次 `Active` 顺序交叉验证声明顺序。修改默认装配或依赖声明后运行这两个测试。

## 4 当前怎样本地运行和调试

### 4.1 准备开发环境

以下 PowerShell 命令均在当前检出的仓库根目录执行；使用独立 worktree 时，在该 worktree 自己的根目录执行，保持在当前检出。准备支持 Rust 2024 Edition 的 Rust/Cargo 工具链与 Python 3.11+，Web 测试使用 Node.js 22 或更高版本（CI 使用 22）。环境准备见[教程环境说明](plugin-development/01-setup.md)。编译需要与 Rust target 匹配的本机构建工具，并具备 [外部 Git 依赖的读取权限](../AGENTS.md#外部-git-依赖)；涉及协议编译时需要 `protoc`，浏览器和容器专项分别需要对应浏览器和 Docker 环境。

```powershell
cargo --version
cargo run --locked -p codeagent-plugin-tutorial --example hello
```

预期示例正常退出并打印 `Hello, CodeAgent!`。首次准备环境使用 `--locked`，依赖已经缓存后才按需使用 `--offline`。使用独立检出时按本机环境配置 Cargo 缓存与 `PROTOC`，从仓库已提交的入口执行这些步骤。

### 4.2 先调业务，再调插件

业务问题先运行对应单元测试；服务发布、依赖和清理问题运行插件集成测试。例如，工具目录的生命周期可用现有集成套件验证：

```powershell
cargo test --locked -p codeagent-plugin-tool-runtime --test plugin
cargo test --locked -p codeagent-plugin-tool-runtime --test plugin -- --nocapture
```

该现有用例验证工具目录发布、读取、调用及撤销后的目录查询。它不证明生产模型已接入新工具，也不覆盖所有旧引用和排空场景。

在 IDE 中调试相应测试，将断点放在业务方法、`prepare`、`apply` 和清理回调。需要独立调试测试进程时，用以下命令编译，并从 `compiler-artifact` 消息的 `executable` 字段取得本次产物路径，避免匹配旧的哈希文件：

```powershell
cargo test --locked -p codeagent-plugin-tool-runtime --test plugin --no-run --message-format=json
```

### 4.3 运行完整服务

这里启动的是 `codeagent` 本机 Agent 后端：它提供会话、Turn、模型与工具执行入口、HTTP API 和事件传输。CLI 和 TUI 是连接同一后端的消费端，模型 Provider 则是后端调用的另一项服务。

服务需要本地启动环境提供 `CODEAGENT_BEARER_TOKEN`。手动调试新实例时，可以在当前 PowerShell 会话中生成临时开发令牌；客户端使用相同令牌，真实凭据不写入代码和日志。

```powershell
$env:CODEAGENT_BEARER_TOKEN = [Guid]::NewGuid().ToString('N')
cargo run --locked -p codeagent-core --bin codeagent -- `
  --data-dir ./tmp/dev-instance `
  --bind 127.0.0.1:18765
```

| 参数或环境变量 | 含义 |
|---|---|
| `CODEAGENT_BEARER_TOKEN` | 传给本次服务进程的开发认证令牌；客户端连接时需要匹配的认证凭据 |
| `--locked` | Cargo 使用已提交的 `Cargo.lock`，需要改动锁文件时直接失败 |
| `-p codeagent-core` | 选择要构建和运行的 Rust package |
| `--bin codeagent` | 选择该 package 中的服务端可执行程序 |
| Cargo 参数后的 `--` | 后续参数传给 `codeagent-core`，不再由 Cargo 解析 |
| `--data-dir ./tmp/dev-instance` | 本次服务实例的数据目录，保存持久状态等本机数据；此相对路径基于启动命令所在的仓库根目录，与仓库代码目录、模型数据目录分别配置 |
| `--bind 127.0.0.1:18765` | CodeAgent 后端监听的回环 IP 与端口；本例显式选择开发端口，客户端地址必须与之匹配 |

回环 API 地址为 `http://127.0.0.1:18765`，请求需认证。使用单独的数据目录和回环端口；不同并发调试实例分别配置目录和端口。同一实例的数据不要与正式运行目录混用。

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

调试模型交互时，可在启动参数中追加 `--inspector <port>`，在 `http://127.0.0.1:<port>` 打开 inspector 页面。页面订阅 Agent Runtime 的模型请求前置 Waterfall 与 LLM 流式事件，展示提交编码前的请求投影（系统提示、消息、工具、输出限制）、思考、正文、工具调用和耗时；同时订阅模型服务的 `model-request` 事件，每次出站请求单独成行，失败时给出状态码、错误码与上游错误正文。Agent Runtime 记录的请求头/响应头是事件字段视图，出站请求的请求头来自模型服务事件，均不是 TLS 报文。未指定该参数时不监听端口、不订阅事件。

Windows 下要在第二个终端使用系统凭据，先在服务启动参数中追加 `--windows-client-credentials`。这是无需取值的开关，会为本次地址在当前登录会话的系统凭据库中写入并续签短期设备令牌。例如，先正常停止前面的调试实例，再在已设置服务令牌的终端运行：

```powershell
cargo run --locked -p codeagent-core --bin codeagent -- `
  --data-dir ./tmp/dev-instance `
  --bind 127.0.0.1:18765 `
  --windows-client-credentials
```

需要模型执行时，仍在此命令中追加前述模型地址、模型标识及必要的流式参数；`--windows-client-credentials` 只配置本机客户端设备凭据。

在另一个终端使用 [HTTP 状态查询](../README.md#使用客户端) 检查监听端口。Rust 客户端见 [codeagent-sdk](../clients/agent-client-sdk/rust/README.md)。需要终端交互时，使用[独立桌面包](operations-and-delivery.md#独立-tui-安装包)连接同一个服务。托管服务的普通设备凭据由客户端从当前登录会话的系统凭据库取得。

按 Ctrl-C 走正常排空流程。服务状态记录在数据目录的 `service-status.json`；页面关闭不会停止服务。恢复审批检查点的重启验证还需要稳定的检查点签名密钥，配置方式见[本机运行](operations-and-delivery.md#本机运行)。

### 4.4 当前调试注意事项

| 现象 | 原因与处理 |
|---|---|
| `RUST_LOG=debug` 没有打开模块日志 | [observability.rs](../crates/core/bootstrap/src/observability.rs) 使用固定 target 过滤，没有通过 `EnvFilter` 读取该变量；先使用断点或测试内的诊断输出 |
| 修改静态编入服务端的插件后实例未变化 | 重编译并重启服务端；独立教程宿主的源码热更新按[框架指南](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/docs/cordis-plugin-guide.md)验证 |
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
| 客户端与协议 | 命令、事件、游标、断线恢复和版本 | SDK 测试、`contracts/proto/tests` 和 `contracts/schemas/tests` |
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

升级 Cordis 依赖时，运行 `cargo update --workspace` 刷新 `Cargo.lock` 中解析到的上游提交，重跑受影响的插件生命周期、应用接线与恢复场景。框架接口或行为的修改、回归和 API 文档生成在[CodeAgent-Cordis](https://atomgit.com/rit-cac/CodeAgent-Cordis/blob/master/AGENTS.md#rust-cordis-api-文档)完成。

修改公共契约时，按影响范围运行：

```powershell
python -B -m unittest discover -s contracts/schemas/tests
python -B -m unittest discover -s contracts/proto/tests
```

Worker、WASI、容器和恢复改动还应执行受影响的专项。普通工作区测试不会自动覆盖所有 `--ignored`、feature 或原生平台场景，具体环境和命令以对应 CI 为准。

## 6 当前功能验收如何收口

验收记录至少包含变更能力、执行命令、运行环境、通过或失败结果，以及跳过和未覆盖的场景。持久化、副作用和换版功能还需要记录所用配置或包版本，便于复现。

每项任务结束前还须审查本任务及涉及范围内的持久化内容，按根目录 `AGENTS.md` 清理确认已无用途的产物，并在清理后执行相称检查。纯文档修改同样适用；交付记录说明删除项、保留项及原因，没有可删内容时也明确记录。具体步骤和字段见[开发 SOP](development-sop.md#6-执行提交检查和受影响专项)。

新增工具时，核对完整路径：模型请求包含正确描述，调用被正确解码，参数与权限受控，实际执行返回预期结果，取消能收束工作，最终结果进入正确的 Turn。存在副作用时，还要验证审批、重复请求和结果未知后的处理。

重启、恢复和在线替换按各自行为验收：确认活动调用绑定的版本、后续调用的版本选择、失败候选的处理，以及恢复后的事件与状态一致性。不要把最小 Cordis 示例或单个目录测试的结果扩大为生产能力已完成。

## 设计与演进

职责迁移、工具契约和开发支撑的设计建议由 [CodeAgentDesign 开发视图](https://atomgit.com/rit-cac/CodeAgentDesign/blob/a75f0ec8d7ede6e7115fc299ebc2c781afe7caa1/arch_spec/4%2B1视图/CodeAgent-code-view.md#27-core-职责收敛与迁移验收)维护。
