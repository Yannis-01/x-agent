# `server.reload` 与 `instance.dispose` 重构实现方案

状态：提案稿。本文以旧 CodeAgent（`D:\workspace\CodeAgent\packages\codeagent`）的实际实现为行为参照，给出 Rust 重构后的承载方、公共端口、出入参和兼容策略。

## 1. 结论

1. `server.reload` 不是重启进程，也不是重新挂载整个 Cordis Runtime。它是一个**扩展重载编排器**：按类型重载 skills/commands、agents、extensions、MCP、plugins，聚合成每个类型的成功/失败结果。
2. `instance.dispose` 不是关闭服务进程。它按 `directory` 或 `workspace` 定位一个工作区实例，中止该实例下的活动 prompt，清理会话等待项，并发布 `server.instance.disposed` 事件。
3. 当前 Rust 仓只有这两个接口的 OpenAPI 契约和 SDK 客户端方法；生产 HTTP handler 尚未实现。`instance.dispose` 只在 `apps/server/tests/integration/rust_sdk.rs` 的测试 fixture 中注册了一个固定返回 `true` 的路由。
4. 推荐用**可注册的重载参与者端口 + 编排器**实现 `server.reload`；用**实例生命周期服务**实现 `instance.dispose`。两者都由 Core Bootstrap 的组合根注册 HTTP 路由，业务 crate 只实现端口，不感知 HTTP。

## 2. 旧能力盘点

### 2.1 `server.reload`

#### 路由与契约

`server.reload` 不是通用配置重载。settings 变更由 `config.changed` 及各配置消费者处理；`server.reload` 只重载扩展资产和插件组件（skills/commands、agents、extensions、MCP、plugins）。

旧 `server.reload` handler 不直接发布 SSE 事件；重载过程中 `skillChangeDetector.emitSkillChange()` 等只是进程内通知，不是 SSE。Rust 实现在重载没有全部失败时向全局流发布 `server.reloaded`，这是新增能力：TUI 的技能面板等客户端依赖它在重载后刷新目录。

| 项 | 旧实现 |
| --- | --- |
| 方法/路径 | 旧实现只有 `POST /api/v1/server/reload`；当前 Rust 契约同时提供 v1/v2 |
| Query | 旧实现没有 query；当前 Rust 契约新增 `directory?`、`workspace?` |
| Body | `{ "scope"?: "user" / "project" / "all", "types"?: string[] }` |
| 权限 | `server:write` |
| 成功 | `200`，`{ "results": { "<type>": { "success": n, "failed": n, "errors": [] } } }` |
| 部分失败 | `207`，同一响应结构 |
| 全部失败 | `500`，同一响应结构 |
| 并发冲突 | `409 active_prompt_conflict` |
| 参数错误 | `400 invalid_request` |

当前 Rust `core-openapi` 的 `SERVER_RELOAD` 只声明了 200 响应；207/409/400/401 目前只存在于描述和运行时。生成的 SDK 对 500 可能走 `ApiOpError`，不会把 `{results}` 解析为类型化的 `ReloadResult`，调用方需要从原始 body 手动解析。本方案选择“运行时兼容 + SDK 测试”，不在本轮扩展 OpenAPI 多响应定义；如果后续要求 SDK 强类型，另立契约任务。

旧 handler 的 `VALID_TYPES` 是 `skills`、`extensions`、`mcp`、`plugins`；当前 `core-wire` 的 `ReloadExtensionType` 还包含 `commands`、`agents`。这是契约已经扩展、旧实现尚未覆盖的差异，重构方案必须同时兼容两套类型名。

#### 旧实现语义

旧实现是单例 `ExtensionReloadService`：

1. 用 `_isReloading` 做互斥；并发请求抛 `ReloadConflictError`，HTTP 返回 409。
2. 默认 `scope=all`、`types=全部类型`。
3. 固定顺序：`skills -> extensions -> mcp -> plugins`。
4. 每个类型独立执行，某个类型失败不影响其他类型。
5. 聚合每个类型的 `success / failed / errors`。

| 类型 | 旧实现实际动作 | 成功计数 |
| --- | --- | --- |
| `skills` | `clearSkillCaches()` + `clearCommandMemoizationCaches()` + `skillChangeDetector.emitSkillChange()` | 全部成功记 1，否则 0 |
| `extensions` | `disposeAllExtensions()` → `loadExtensions(projectRoot)` → 重新注册 hooks → 重新订阅事件总线 → 清除 hook 缓存。这里指的是 TypeScript 扩展运行时，不是 Rust 的 `extension-management` 插件包管理 | 成功加载的扩展数；失败数为加载错误数 + 后处理错误数 |
| `mcp` | `getAllMcpConfigs()`，按 `scope` 过滤 `source`，`refreshAllMcpServers(filtered)` | `refreshed` / `failed` |
| `plugins` | `refreshActivePlugins(setAppState)`：清理插件缓存，重新加载插件组件（commands、agents、hooks、MCP、LSP） | `enabled_count` / `error_count` |

注意：

- `skills` 在旧实现里同时清理 command 缓存；不是纯 skill 目录刷新。
- `extensions` 会重新加载 TypeScript 扩展，并重新挂接 hooks 和事件订阅。它不负责刷新 agents；agents 由 `plugins` 的 `refreshActivePlugins` 刷新。
- 旧 `extensions` 在没有 `projectRoot` 时返回 `success: 0, failed: 0`，最终仍是 200；Rust 侧如果补不齐扩展运行时，不能沿用这个“空成功”，应按 4.3 的无参与者规则返回失败结果。
- `plugins` 的刷新范围比“插件包”更大，会间接刷新 commands、agents、hooks、MCP 定义、LSP，并通过 reconnect key 触发 MCP 重连；它不直接重启 MCP 进程。
- `scope=user/project` 时，skills/extensions/plugins 的底层实现并不真正支持按 scope 过滤，旧代码会记录日志并按全量刷新；只有 MCP 按 `source` 过滤。

### 2.2 `instance.dispose`

#### 路由与契约

| 项 | 旧实现 |
| --- | --- |
| 方法/路径 | 旧实现只有 `POST /api/v1/instance/dispose`；当前 Rust 契约同时提供 v1/v2 |
| Query | `directory?`、`workspace?` |
| Body | 无 |
| 权限 | `instances:write` |
| 成功 | `200 true` |

#### 旧实现语义

`handleInstanceDisposeRoute` 调用 `instanceRuntime.dispose(query ?? {})`，然后固定返回 `true`。

即使 `services.instanceRuntime` 未配置，旧 handler 也会跳过执行并返回 `true`；这是一个向后兼容的宽松行为。

`createInstanceDisposeRuntime` 的流程：

1. 解析目标：
   - 有 `workspace`：通过 workspace identity 查 `workspace -> cwd`。
   - 否则使用 `directory`；没有 `directory` 时使用默认目录。
   - 同时尝试解析 `workspaceID`。
2. 列出所有会话，筛选属于目标 workspace 或 directory 的会话。
3. 对目标会话中仍在执行的 prompt 调用 `abortPrompt(session.id)`。
4. 删除这些会话的 waiter。
5. 发布 `server.instance.disposed`。Rust 目标事件载荷应使用当前 wire 结构：
   - `payload = { "directory": target.directory, "workspace"?: target.workspace, "reason"?: "..." }`
   - SSE 适配后公共事件为 `properties.directory`、`properties.workspace`
   - 不使用旧 TS 内部的 `location` 字段；Rust `ServerEvent` 没有该字段，`directory()` 读取的是 `payload.directory`
6. 返回 `true`。

注意：

- 旧实现不删除会话、不删除转录、不关闭整个服务进程。
- 它不直接关闭会话；只中止活动 prompt、清理 waiter 并发布事件。
- `server.instance.disposed` 是进程级生命周期信号，无 session；Rust SSE 总线（基于 Scope 与独立事件日志）只把它发布到全局流，实例流按 workspace 绑定、不接收该事件。

## 3. 重构目标

1. 保持 `core-openapi` / `core-wire` 的请求、响应和状态码兼容。
2. `server.reload` 的业务逻辑不集中在一个巨型服务里；各 crate 只实现自己的重载端口，编排器负责顺序、过滤、互斥、聚合和状态码。
3. `instance.dispose` 的目标解析、会话中止、事件发布由实例生命周期服务统一完成，HTTP handler 只做参数校验和调用。
4. 业务 crate 不依赖 Core Bootstrap；Bootstrap 只依赖各 crate 的 contracts/Service 槽。
5. 重载过程可等待、可取消、可观测；单个参与者失败不影响其他参与者。

## 4. `server.reload` 设计

### 4.1 端口归属

新增一组跨插件公共端口。`ReloadParticipant` / `ReloadRegistryService` / `ReloadCoordinatorService` 建议放在 `core-runtime-services`（生命周期/运维排空类能力）；`InstanceLifecycle` 涉及会话语义，建议放在 `session-management-contracts` 或独立的 instance-lifecycle 契约，避免把会话语义带进传输运行时契约。

```rust
pub enum ReloadScope {
    User,
    Project,
    All,
}

pub enum ReloadType {
    Skills,
    Commands,
    Agents,
    Extensions,
    Mcp,
    Plugins,
}

pub struct ReloadRequest {
    pub scope: ReloadScope,
    pub types: Vec<ReloadType>,
    pub directory: Option<PathBuf>,
    pub workspace: Option<String>,
}

pub struct TypeReloadResult {
    pub success: u64,
    pub failed: u64,
    pub errors: Vec<String>,
}

pub struct ReloadReport {
    pub results: BTreeMap<ReloadType, TypeReloadResult>,
}

pub trait ReloadParticipant: Send + Sync {
    fn id(&self) -> &str;
    fn types(&self) -> &[ReloadType];
    fn priority(&self) -> i32;
    fn supports_scope(&self, scope: ReloadScope) -> bool;
    fn reload<'a>(
        &'a self,
        request: &'a ReloadRequest,
        target: ReloadType,
    ) -> BoxFuture<'a, TypeReloadResult>;
}
```

`reload` 必须携带当前 `ReloadType`：一个 participant 可以声明多个类型，但每次调用只重载一个类型，结果直接归属该类型。

再提供两个 Service：

```rust
pub struct ReloadRegistryService(/* 参与者注册表 */);

impl ReloadRegistryService {
    pub fn register(
        &self,
        participant: Arc<dyn ReloadParticipant>,
    ) -> ReloadRegistration;
    pub fn participants(&self) -> Vec<Arc<dyn ReloadParticipant>>;
}

pub struct ReloadCoordinatorService(/* 互斥锁 + 注册表视图 */);

impl ReloadCoordinatorService {
    pub async fn reload(
        &self,
        request: ReloadRequest,
    ) -> Result<ReloadReport, ReloadError>;
}
```

`ReloadRegistration` 的 Drop 或显式 `unregister` 必须和插件代次绑定：插件退役时自动撤销注册，避免旧代次继续参与重载。

装配顺序：

1. 由一个基础设施插件（建议 `reload-registry` 组件）在业务插件之前发布 `ReloadRegistryService` 和 `ReloadCoordinatorService`。
2. 参与者在 `inject` 中 `require::<ReloadRegistryService>()`，在 `apply` 中注册；注册句柄绑定 `GenerationCancellation`，退役时自动撤销。
3. Core Bootstrap 在 HTTP 路由注册前解析 `ReloadCoordinatorService`；Bootstrap 不实现具体重载逻辑。
4. 注册表返回快照时必须过滤已退役代次；旧代次句柄不得继续参与新的 reload。

`ReloadScope` / `ReloadType` 是领域枚举，HTTP 边界负责与 `core_wire::requests::server::{ReloadScope, ReloadExtensionType}` 双向转换；不要让 `core-runtime-services` 依赖 wire DTO。若直接序列化领域枚举，必须补 `Serialize` / `Deserialize` 和 `#[serde(rename = "...")]`，否则响应键不会是 `skills`、`commands` 等 wire 键。

### 4.2 各 crate 的职责

| 类型 | 建议 participant | 当前 Rust 能力 | 需要补充 |
| --- | --- | --- | --- |
| `skills` | `skill-management` | `SkillCatalogService` 启动时加载；配置变化会刷新设置 | 增加显式 `reload`：重新扫描目录、重建后端、保留状态；优先原位刷新已有 `SkillCatalogService`，避免旧 `Arc` 持有者继续使用旧目录 |
| `commands` | `skill-management`（命令目录由它在同一个插件里提供） | `CommandCatalogService` 启动时加载 | 增加显式 `reload`：重建 provider/catalog，刷新 slash 同步 |
| `agents` | `subagent-management` | `SubagentCatalogService` 启动时加载 | 增加显式 `reload`：重新扫描 agent 定义并发布新目录 |
| `extensions` | **当前没有直接对应物** | 旧 `extensions` 是 TypeScript 扩展运行时（dispose/load/hooks/event subscriptions）；Rust 的 `extension-management` 是插件包安装、签名、路由和激活管理，不是 TS 扩展运行时 | 在补齐扩展运行时前返回 `failed: 1, errors: ["extension runtime unavailable"]`；不能静默当作成功，也不能把它误写成 `extension-management`。映射到 `plugins` 会改变语义，本方案不采用 |
| `mcp` | MCP 客户端/管理 crate（当前仓内未找到独立实现） | 仅有 MCP 契约和状态响应 | 需要确认 MCP 运行时 owner；提供按 scope 过滤的 `refresh_all` |
| `plugins` | `plugin-framework` / `extension-management` | `BuiltinRuntime` 支持挂载/卸载；`PluginManagerService` 支持包路由和激活 | 增加“刷新已激活插件”端口：重读 inventory、刷新插件 commands/agents/hooks/MCP 定义/LSP，并触发 MCP 重连；不 remount builtin，代次安全和失败回滚需实现时验证 |

为避免 `plugins` 与 `commands` / `agents` 重复刷新，固定资产归属如下：

| 资产 | 归属 participant | 说明 |
| --- | --- | --- |
| 基础 skill catalog | `skills` | 用户/项目/本地技能目录 |
| 基础 command catalog | `commands` | 用户/项目/本地命令目录和 slash 同步；重建时只替换基础 provider，保留已有插件 provider 注册 |
| 基础 agent 定义 | `agents` | 用户/项目/本地 agent 定义；重建时只替换基础来源，保留插件提供的 agent 注册 |
| 插件提供的 commands/agents/hooks/MCP 定义/LSP | `plugins` | 只刷新插件拥有的组件；复用基础 catalog 的注册/注销接口，不重复刷新基础 catalog |
| TypeScript 扩展运行时 | `extensions` | Rust 当前没有对应物 |
| MCP 服务器连接 | `mcp` | 读取配置、按 scope 过滤、refresh/reconnect |

`plugins` participant 不直接重载基础 command/agent catalog；旧 `refreshActivePlugins` 对 agents 的刷新通过兼容展开为 `plugins + agents` 实现（见 4.4）。

基础 catalog 的 reload 必须“只替换基础来源、保留插件来源”：`commands` / `agents` participant 重建 provider 时，不得清空 `plugins` participant 注册的插件 provider。否则只请求 `skills`、`commands` 或 `agents` 时，插件提供的 commands/agents 会丢失。插件 provider 的刷新仍由 `plugins` participant 负责。

`plugins` 的刷新范围锁定为：动态 inventory + 插件拥有的 commands/agents/hooks/MCP 定义/LSP + MCP 重连；不 remount builtin 插件。builtin 插件的重载属于装配层变更，需要另立受控流程，不能由 `server.reload` 隐式触发。

参与者只做自己的事，例如：

```rust
struct SkillReloadParticipant {
    catalog: Arc<SkillCatalogService>,
}

impl ReloadParticipant for SkillReloadParticipant {
    fn id(&self) -> &str { "skills" }
    fn types(&self) -> &[ReloadType] { &[ReloadType::Skills] }
    fn priority(&self) -> i32 { 10 }
    fn supports_scope(&self, _: ReloadScope) -> bool { false }
    fn reload<'a>(
        &'a self,
        _: &'a ReloadRequest,
        _: ReloadType,
    ) -> BoxFuture<'a, TypeReloadResult> {
        Box::pin(async move {
            self.catalog.reload().await.map(|_| TypeReloadResult {
                success: 1,
                failed: 0,
                errors: Vec::new(),
            }).unwrap_or_else(|error| TypeReloadResult {
                success: 0,
                failed: 1,
                errors: vec![error.to_string()],
            })
        })
    }
}
```

### 4.3 编排器行为

`ReloadCoordinatorService::reload` 的固定流程：

1. `tokio::sync::Mutex::try_lock` 互斥锁；失败返回 `ReloadError::Conflict`，HTTP 映射 409。不要使用跨 `await` 持有的 `std::sync::MutexGuard`；取消或 panic 时 guard 必须随 future 释放。
2. 规范化 `scope` 和 `types`：
   - `scope` 缺省 `All`。
   - `types` 缺省全部类型。
   - 空数组或未知类型返回 `InvalidRequest`。
3. 按兼容规则展开类型（见 4.4）。
4. 按规范类型顺序遍历：`skills -> commands -> agents -> extensions -> mcp -> plugins`。同一类型内再按 `priority` 升序、同优先级按注册顺序排序；不要全局按 priority 排序，否则 plugins 可能先于 skills 执行。
5. 对每个选中的 `(participant, type)` 调用 `reload(request, type)`：
   - 捕获 panic/error，转成该类型的 `failed + errors`，不中断其他参与者。
   - 参与者不支持请求的 scope 时，按旧语义执行全量刷新；诊断只写日志/指标，不放进 `errors`，避免误计为失败。
6. 对每个请求类型以及兼容组展开出的每个 `(participant, type)` 强制产生一条结果：
   - 有参与者：合并该类型下所有参与者的结果。
   - 无参与者：插入 `{ success: 0, failed: 1, errors: ["reload participant unavailable: <type>"] }`，不能静默省略。
   - `skills` 兼容组展开出的 `commands` participant 缺失时，`skills` 组必须记为失败，不能只执行 skills 后返回成功。
   - `plugins` 兼容展开出的 `agents` participant 缺失时，`plugins` 组必须记为失败。
7. 合并同一类型的多个参与者结果：
   - 普通类型：`success` / `failed` 相加，`errors` 追加。
   - `skills` 兼容组：按旧 `_reloadSkills` 的全有或全无语义聚合；任一子步骤失败时 `success = 0`、`failed = 错误数`、`errors` 追加全部错误，避免把部分成功记成 207。
8. 返回 `ReloadReport`；HTTP 根据总失败数映射 200/207/500。
9. 完成后发布 `server.reloaded` SSE 事件（新增能力，旧 TS 不发布）：只要不是全部失败（200 / 207）就发布，载荷为 `scope`、去重后的 `types`、与响应一致的 `results`，以及请求携带的 `directory` / `workspace`；全部失败（500）时资产没有变化，不发布。事件为进程级，只进入全局流。

默认 `types=all` 包含当前契约的全部类型。只要 `extensions` 或 `mcp` 没有 participant，默认 reload 就至少返回 207；只请求 `extensions` 时返回 500。这是未完成 participant 的预期结果，不能通过省略结果来伪装成 200。

### 4.4 类型兼容映射

当前契约比旧实现多了 `commands`、`agents`。为了同时兼容旧客户端和新客户端，建议：

| 请求类型 | 实际执行的 participant | 理由 |
| --- | --- | --- |
| `skills` | `skills` + `commands`（兼容组） | 旧 `_reloadSkills` 同时清理 skill 和 command 缓存；按全有或无聚合；commands 结果同时归属 `skills` 组，若请求也包含 `commands` 则复用同一结果 |
| `commands` | `commands` | 新契约的独立类型 |
| `agents` | `agents` | 新契约的独立类型 |
| `extensions` | `extensions` | 旧扩展加载器负责 TS 扩展运行时；Rust 当前没有对应物。未补齐前返回 unavailable 失败结果，不映射到 `plugins` |
| `mcp` | `mcp` | 旧实现按 scope 过滤 MCP 配置 |
| `plugins` | `plugins` + `agents`（兼容展开） | 旧 `refreshActivePlugins` 会刷新插件组件和 agents；`plugins` 只刷新插件拥有的组件，基础 agents 由 `agents` participant 刷新，避免重复 |

去重规则：

- 同一请求中同一 `(participant, type)` 只执行一次。
- `skills` 兼容组调用 `commands` participant 时，结果用于 `skills` 组；如果请求同时包含 `commands`，复用同一次执行结果，不重复调用。
- `plugins` 兼容展开调用 `agents` participant 时，结果用于 `plugins` 组；如果请求同时包含 `agents`，复用同一次执行结果。
- 一个 participant 声明多个类型时，按类型分别调用；每个 `(participant, type)` 的结果独立归属。

### 4.5 HTTP 承载

推荐在 Core Bootstrap 的组合根注册：

- `POST /api/v1/server/reload`
- `POST /api/v2/server/reload`

原因：

- Bootstrap 已经持有 `ServerState`、`BuiltinRuntime`、HTTP registrar 和权限中间件。
- 这两个接口是宿主生命周期接口，不属于某个业务插件。
- `SdkHttpAdapter` 当前 `conversions::routes()` 为空，继续把路由放在 Bootstrap 更直接；SDK 适配层只负责转发，不承载生命周期语义。

Handler 流程：

1. 校验 `server:write` scope。
2. 解析 query `directory` / `workspace` 和 body `scope` / `types`。
3. 调用 `ReloadCoordinatorService::reload`。
4. 映射状态码和响应体。

`directory` / `workspace` 与 `scope` 的交互：`directory`/`workspace` 用于解析项目根；`scope=user/project/all` 选择配置层级。带 `directory` 且 `scope=project` 时刷新该目录的项目层；`scope=user` 刷新用户层；`scope=all` 刷新两者。participant 收到解析后的 `directory` 和 `scope`，不得各自重新解释。

### 4.6 出入参

| 方向 | 字段 | 说明 |
| --- | --- | --- |
| Query | `directory?` | 目标目录；用于解析项目级配置和扩展根 |
| Query | `workspace?` | 目标 workspace；与 `directory` 二选一或组合 |
| Body | `scope?` | `user` / `project` / `all`，缺省 `all` |
| Body | `types?` | 类型数组，缺省全部；空数组和未知值返回 400 |
| Response | `results` | 每个类型的 `success` / `failed` / `errors` |

`directory` / `workspace` 的空字符串应归一化为 `None`，否则会绕过默认目录逻辑；路径需要 canonicalize，并按平台处理 Windows 大小写。

### 4.7 调用流程图

```mermaid
flowchart TD
    A["客户端 POST /server/reload"] --> B["Bootstrap HTTP handler"]
    B --> C{"server:write 鉴权通过?"}
    C -- "否" --> C1["401"]
    C -- "是" --> D["解析 scope / types / directory / workspace"]
    D --> E{"参数合法?"}
    E -- "否" --> E1["400 invalid_request"]
    E -- "是" --> F["ReloadCoordinator.try_lock"]
    F -- "已有 reload" --> F1["409 Conflict"]
    F -- "获得锁" --> G["按类型顺序选择 participant"]
    G --> H["逐个调用 reload(request, type)"]
    H --> I{"该类型有 participant?"}
    I -- "否" --> I1["插入 failed: participant unavailable"]
    I -- "是" --> J["等待 reload 完成"]
    I1 --> K["聚合 results"]
    J --> K
    K --> L{"总失败数"}
    L -- "0" --> L1["200"]
    L -- "部分失败" --> L2["207"]
    L -- "全部失败" --> L3["500"]
```

## 5. `instance.dispose` 设计

### 5.1 端口归属

新增 `InstanceLifecycleService`。它涉及会话和实例语义，建议放在 `session-management-contracts` 或独立的 instance-lifecycle 契约，不要放进传输运行时的 `core-runtime-services`：

```rust
/// 可扩展的 dispose 目标。旧 HTTP 只有 directory/workspace；
/// 未来增加 sessionId 时只新增一个 variant，不改变 trait 和 handler 的调用方式。
pub enum DisposeTarget {
    Directory {
        directory: PathBuf,
    },
    Workspace {
        workspace: String,
        directory: Option<PathBuf>,
    },
    Session {
        session_id: SessionId,
    },
}

pub struct InstanceDisposeReport {
    pub target: DisposeTarget,
    pub aborted_sessions: usize,
    pub closed_sessions: usize,
}

pub trait InstanceLifecycle: Send + Sync {
    fn dispose<'a>(
        &'a self,
        target: DisposeTarget,
    ) -> BoxFuture<'a, Result<InstanceDisposeReport, InstanceDisposeError>>;
}
```

`instance.dispose` 沿用旧语义，视为**实例管理员能力**：持有 `instances:write` 的调用者可以处置该实例范围内的全部会话，不按 owner 过滤。若未来需要多租户隔离，必须给 `dispose` 增加 principal/owner 参数，并提供 owner-aware 的会话列举接口；在那之前不能声称它是 owner-scoped 操作。

HTTP 适配层负责把 query 解析成 `DisposeTarget`，优先级建议为 `sessionId > workspace > directory > 默认目录`。当前契约没有 `sessionId`，所以本阶段只解析 `directory` / `workspace`；未来增加 `sessionId` 时，只需扩展 query 契约和适配层，`InstanceLifecycle` 的 trait 不需要改。

### 5.2 依赖能力

| 能力 | 用途 | 当前状态 |
| --- | --- | --- |
| `WorkspaceIdentity` | `workspace -> cwd`、`cwd -> workspace_id` | 当前没有统一公共端口；`SqliteStore::model_workspace_scope` 已有类似解析，建议抽取/移植为公共 workspace 解析端口，并定义 owner 可见性、空字符串归一化、canonicalize 和 Windows 大小写处理 |
| `SessionService::list_sessions` | 按 `directory` / `workspace_id` 列出目标会话 | 已有 |
| `SessionService::close_session` | 关闭会话并触发 SessionEnd hooks / MCP 断连 | 已有 |
| Turn abort | 中止目标会话的活动 prompt | 使用已有的 `AgentRuntimeApi::abort(&SessionId)`；不要调用 `AgentRuntimeApi::dispose`（它会关闭并移除实例，不是旧 `instance.dispose` 语义） |
| `SseEventBusService` | 发布 `server.instance.disposed` | 已有事件路由，需要业务侧发布 |

### 5.3 执行流程

1. 解析目标：
   - `workspace` 优先：查 `workspace -> cwd`，并保留 workspace ID。
   - 否则用 `directory`；都没有时用默认 cwd。
   - workspace 无法解析时，建议返回 404/400，而不是静默回退到默认目录。
2. 按目标列出会话（管理员语义，不按 owner 过滤）：
   - `DisposeTarget::Session`：直接定位单个会话。
   - `DisposeTarget::Workspace`：优先按 `workspace_id` 过滤。
   - `DisposeTarget::Directory`：按 `directory` 过滤。
3. 对每个活动会话中止活动 turn/prompt。
4. 清理该实例的 waiter/缓存（如果 Rust 侧有对应注册表；没有则记 no-op）。
5. 发布事件：
   - `Directory` / `Workspace` 目标：发布 `server.instance.disposed`。
   - `Session` 目标：复用 `SessionService::close_session` 产生的 `session.closed`，不要伪造实例级事件。
   - `server.instance.disposed` 的载荷：
   - `payload = { "directory": target.directory, "workspace"?: target.workspace, "reason"?: "..." }`
   - SSE 适配后公共事件为 `properties.directory`、`properties.workspace`
   - 无 session_id，只进入全局事件流；不要使用旧 TS 的 `location` 字段。
6. 返回 `true`。

### 5.4 是否关闭会话

旧实现只中止活动 prompt 和清理 waiter，不关闭会话。重构时有两种选择：

| 方案 | 行为 | 兼容性 |
| --- | --- | --- |
| 兼容优先（推荐） | 只中止活动 turn、清理 waiter、发布事件；不关闭会话 | 与旧 CodeAgent 一致 |
| 资源回收优先 | 中止后调用 `close_session`，触发 SessionEnd hooks 和 MCP 断连 | 更彻底，但会改变旧语义，可能让客户端收到会话关闭事件 |

建议默认兼容优先；如果 Rust 侧没有“工作区实例”资源需要释放，就不关闭会话。`closed_sessions` 字段可保留为 0，未来需要资源回收时再启用。

当前实现采用兼容优先：`session-controller` 订阅 `server.instance.dispose.requested`，按 `workspace`（优先）或 `directory` 列出目标会话，对每个会话调用 `AgentRuntimeApi::abort` 中止活动 Run，`NotRunning` / `StaleRun` 视为已停止；不调用 `AgentRuntimeApi::dispose` 销毁运行时实例，不关闭会话，`closed_sessions` 保持 0。旧实现清理的回复等待项在 Core 中没有对应注册表，不再处理。真正的实例销毁需要另行决定后再启用 `AgentRuntimeApi::dispose`。

### 5.5 HTTP 承载

同样由 Core Bootstrap 注册：

- `POST /api/v1/instance/dispose`
- `POST /api/v2/instance/dispose`

Handler：

1. 校验 `instances:write`；该 scope 代表实例管理员权限，允许处置目标范围内的全部会话。
2. 解析 query。
3. 调用 `InstanceLifecycle::dispose`。
4. 成功返回 `true`。

### 5.6 幂等与并发

- 同一目标重复 dispose 应返回 `true`，不报错。
- 不同目标可以并行；同一目标建议按 `directory + workspace` 串行，避免并发中止/事件乱序。
- dispose 不应阻塞在整个服务关闭流程上；活动 turn 中止应有超时。
- 错误策略：
  - 目标 workspace 无法解析：返回 400/404，不静默回退默认目录。
  - 没有 `InstanceLifecycle`/runtime：按兼容优先返回 `true` 并记录诊断，与旧 handler 一致。
  - `AgentRuntimeApi::abort` 返回 `NotRunning`/`StaleRun`：视为已停止，继续清理和发布事件。
  - abort 超时或其他错误：记录诊断，继续清理 waiter 和发布事件；旧实现会中断流程，这是兼容差异，需要明确选择。
  - waiter 清理和事件发布都应在 abort 之后执行；事件发布失败只记录，不影响 `true` 响应。
- SSE 流：旧实现在收到 `server.instance.disposed` 后关闭实例流。Rust SSE 总线重构后实例流按 workspace 绑定，进程级的 `server.instance.disposed` 只进入全局流，不再送达或关闭实例流；客户端应在全局流上感知实例处置并清理本地状态。这是与旧行为的已知差异。

### 5.7 可扩展性

`DisposeTarget` 是开放枚举，不是 `directory/workspace` 两个字段的固定结构。未来可以增加：

```rust
pub enum DisposeTarget {
    Directory { directory: PathBuf },
    Workspace { workspace: String, directory: Option<PathBuf> },
    Session { session_id: SessionId },
    // 未来：Turn { session_id, turn_id }、Process { pid } 等
}
```

扩展步骤：

1. HTTP query 增加可选字段（如 `sessionId`），适配层解析为新的 `DisposeTarget` variant。
2. `InstanceLifecycle` 实现增加该 variant 的分支；已有 directory/workspace 路径不变。
3. 事件选择按 variant 决定：实例级目标发 `server.instance.disposed`，会话级目标复用 `session.closed`。
4. 兼容矩阵和测试增加新 variant，不改变旧客户端行为。

`ReloadRequest` 同理保留 `directory` / `workspace`，未来可增加 `session_id` 作为可选目标；不关心 session 的 participant 可以忽略，不需要修改 trait 签名。

### 5.8 调用流程图

```mermaid
flowchart TD
    A["客户端 POST /instance/dispose"] --> B["Bootstrap HTTP handler"]
    B --> C{"instances:write 鉴权通过?"}
    C -- "否" --> C1["401"]
    C -- "是" --> D["解析 directory / workspace / sessionId"]
    D --> E["构造 DisposeTarget"]
    E --> F{"目标类型"}
    F -- "Session" --> G["定位单个会话"]
    F -- "Workspace" --> H["按 workspace 列目标会话"]
    F -- "Directory" --> I["按 directory 列目标会话"]
    G --> J["AgentRuntimeApi::abort 活动 turn"]
    H --> J
    I --> J
    J --> K["清理 waiter / 实例缓存"]
    K --> L{"目标类型"}
    L -- "Directory / Workspace" --> M["发布 server.instance.disposed"]
    L -- "Session" --> N["复用 session.closed"]
    M --> O["返回 true"]
    N --> O
```

## 6. 事件契约与订阅方

`server.reload` 和 `instance.dispose` 的 HTTP handler 只负责参数校验、触发和结果收集；具体重载/清理由各 crate 的订阅者完成。

### 6.1 reload 事件

推荐使用 `ReloadParticipant` 服务端口，因为 coordinator 需要等待每个参与者完成并收集结果。若使用 Cordis event，必须成对使用“请求 + 完成”，不能只发一个通知。

| 事件 | 载荷 | 返回/完成 | 订阅方与职责 |
| --- | --- | --- | --- |
| `reload.requested`（可选，内部） | `{ reload_id, scope, types, directory, workspace }` | 无返回值；只负责触发 | 各 reload participant：skill-management（技能和命令）、subagent-management、plugin-framework/extension-management、MCP 客户端（待确认）、extension runtime（待实现） |
| `reload.completed`（使用事件方案时必需） | `{ reload_id, participant_id, type, success, failed, errors }` | 每个 `(participant, type)` 必须回一条；coordinator 按 `reload_id` 等待全部预期参与者 | coordinator 聚合；缺参与者时由 coordinator 插入失败结果 |
| `reload.finished`（可选通知） | `{ reload_id, results }` | 无返回值；仅通知 | SSE/可观测性/客户端；不是等待条件 |

如果采用端口方案，只需要 `ReloadParticipant::reload(request, type) -> TypeReloadResult`，不需要 `reload.requested/completed` 事件。

也可以按类型拆成多个事件，例如 `reload.requested.skills`、`reload.requested.commands`、`reload.requested.agents`、`reload.requested.mcp`、`reload.requested.plugins`。coordinator 按规范顺序逐个触发，并等待每个事件的所有订阅者完成后再触发下一个。这样各 crate 只订阅自己的事件，解耦更彻底；代价是事件数量增加，而且仍然需要“完成/结果”回执，不能只用 fire-and-forget 的 `emit`。

旧 `server.reload` 不发布 `server.reloaded`；Rust 实现新增该通知，供客户端在重载后刷新目录，不属于旧版兼容必需。`instance.dispose` 则必须发布 `server.instance.disposed`，这是旧版明确行为。

### 6.2 dispose 事件

| 事件 | 载荷 | 返回/完成 | 订阅方与职责 |
| --- | --- | --- | --- |
| `instance.dispose.requested`（可选，内部） | `{ directory, workspace, reason? }` | 无返回值；只负责触发 | session-controller（列目标会话并调用 agent-runtime 的 abort 端口）、MCP 客户端（断连/清理，待确认）、插件清理 |
| `server.instance.disposed` | `{ directory, workspace?, reason? }` | 无返回值；通知型 | SSE 客户端、实例缓存、插件清理；Rust 事件载荷放在 `payload`，适配后为 `properties.directory` / `properties.workspace` |

`instance.dispose` 的 HTTP handler 直接调用 `InstanceLifecycle::dispose` 并等待完成；`server.instance.disposed` 只在完成后发布，不能用它代替“等待清理完成”。

### 6.3 可观测性

日志只记录固定文案和计数，不记录配置内容、密钥、提示词、工具参数/输出、HTTP 正文或本机绝对路径。建议指标：

- `server.reload.duration_ms`
- `server.reload.participants`
- `server.reload.failures`
- `instance.dispose.aborted_sessions`
- `instance.dispose.closed_sessions`

## 7. 兼容矩阵

| 项 | 旧 CodeAgent | Rust 目标 | 兼容策略 |
| --- | --- | --- | --- |
| `server.reload` 类型 | 旧实现只有 v1，类型为 `skills`、`extensions`、`mcp`、`plugins` | 当前契约提供 v1/v2，类型还含 `commands`、`agents` | v1 保留旧类型；v2 按新增兼容面验证；`commands`、`agents` 映射到独立 participant |
| `skills` 是否刷新 commands | 是 | 取决于 participant | 兼容模式下 `skills` 同时执行 `commands` |
| `skills` 的 commands 刷新深度 | 旧实现只清理 command memoization | Rust 可能重建 command catalog | 这是更强的行为；需在兼容说明中写明 |
| `extensions` 是否刷新 commands/agents/hooks | 旧 `extensions` 是 TS 扩展运行时；agents 由 `plugins` 刷新 | Rust 当前没有 TS extension runtime | 未补齐前返回 unavailable；不要误映射到 `extension-management` |
| `scope` 过滤 | 仅 MCP 真正过滤 | 各 participant 自行声明 | 不支持 scope 的 participant 全量刷新并记录诊断 |
| 并发 | 409 | 409 | 互斥锁 |
| 部分失败 | 207 | 207 | 每个类型独立 |
| `instance.dispose` 关闭会话 | 否 | 默认否 | 兼容优先 |
| `instance.dispose` 事件 | `server.instance.disposed` | 同 | 全局 + 实例流 |
| `instance.dispose` abort 失败 | 旧实现中断流程 | 记录诊断，继续清理和发布事件 | 行为更健壮；需写入兼容说明 |
| 实例 SSE 流关闭 | 收到 `server.instance.disposed` 后关闭 | 不保留：`server.instance.disposed` 只进入全局流 | 已知差异，客户端改在全局流感知实例处置 |
| query `directory/workspace` | 旧 `server.reload` 没有 query；旧 `instance.dispose` 有 `WorkspaceRoutingQuerySchema` | 当前 Rust 契约两者都有 | `server.reload` 新实现应明确 directory/workspace 的解析和空字符串归一化；`instance.dispose` 继续使用 |
| 默认 `types` | 旧默认四类 | 当前契约默认可能包含 `commands`、`agents` | 明确新增默认行为；去重后按类型分别执行 |

## 8. 测试设计

### 8.1 `server.reload`

- 单元测试：
  - 类型过滤：只请求 `mcp` 时不调用 skills/plugins participant。
  - 顺序：先按规范类型顺序，再在同一类型内按 priority/注册顺序执行。
  - 互斥：第二个并发请求返回 `Conflict`。
  - 部分失败：一个 participant 失败，其他继续，聚合结果正确。
  - 状态映射：0 失败 → 200；部分失败 → 207；全部失败 → 500。
  - 旧类型兼容：`skills` 同时触发 skills + commands。
  - 无 participant：请求 `extensions` 或 `mcp` 时返回 `failed: 1`，不能静默 200。
  - 默认 `types=all`：在 extensions/MCP 未接入时至少 207；只请求 `extensions` 时 500。
  - `skills` 全有或全无：commands 子步骤失败时 `success: 0`，状态 500 而不是 207。
  - `extensions` unavailable：结果包含 `extension runtime unavailable`。
  - 基础 catalog 重建：只请求 `skills`/`commands`/`agents` 后，插件提供的 commands/agents 仍然存在。
- 集成测试：
  - v1/v2 路由、`server:write` 鉴权、400/401/409。
  - 每个 `(participant, type)` 被调用一次；`skills` 兼容组和 `plugins` 兼容展开按去重规则复用结果。
  - 取消/超时不会留下永久互斥锁。

### 8.2 `instance.dispose`

- 目标解析：workspace 优先、directory 回退、默认目录。
- 会话筛选：只影响目标 workspace/directory 的会话。
- 活动 turn 中止：目标会话被取消，非目标会话不受影响。
- 事件：发布一次 `server.instance.disposed`，字段正确。
- 事件 payload：`directory`、`workspace`、`reason` 符合 Rust wire 结构，不包含旧 `location`。
- SSE 流：实例流收到 `server.instance.disposed` 后关闭。
- 幂等：重复调用返回 `true`。
- 无会话：仍返回 `true` 并发布事件。
- 无 runtime：返回 `true` 并记录诊断。
- abort `NotRunning`/`StaleRun`：视为已停止，继续清理和发布事件。
- abort 错误：记录诊断，继续清理和发布事件。
- 鉴权：缺少 `instances:write` 返回 401。

## 9. 实施顺序

1. 定义端口：`ReloadParticipant`、`ReloadRegistryService`、`ReloadCoordinatorService` 放在 `core-runtime-services`；`InstanceLifecycle` 放在 `session-management-contracts` 或独立契约。
2. 先挂载 `reload-registry` 基础设施插件，发布注册表和协调器；参与者 `require` 注册表并在 `apply` 中注册，注册句柄绑定 `GenerationCancellation`。
3. 先接 `skills`、`commands`、`agents` 三个 participant，验证编排、类型顺序和兼容映射；catalog 采用原位刷新后端 + 变更通知，避免旧 `Arc` 持有者继续使用旧目录。
4. 接 `plugins` participant：刷新动态 inventory、插件拥有的 commands/agents/hooks/MCP 定义/LSP，并触发 MCP 重连；不 remount builtin。`extensions` 在 TS 扩展运行时补齐前返回 unavailable，不能静默成功。
5. 确认 MCP owner，接 `mcp` participant；`plugins` 只重载 MCP 定义并触发重连，不直接重启 MCP 进程。
6. Bootstrap 注册 `server.reload` 路由，接 409/207/500；HTTP 边界负责 `core_wire` 类型与领域枚举转换。
7. 实现 `InstanceLifecycle`，使用 `AgentRuntimeApi::abort`，接 `instance.dispose` 路由和 `server.instance.disposed` 事件；保留旧实例流关闭语义。
8. 删除 `apps/server/tests/integration/rust_sdk.rs` 中 `FixturePlugin` 的 `/api/{v1,v2}/instance/dispose` 固定路由，改为验证生产路由；保留必要的 SDK 兼容测试。
9. 补齐 v1/v2 契约测试、旧类型兼容测试、207/500/409 响应体和 SDK 处理测试。

## 10. 待确认

| 事项 | 需要确认 |
| --- | --- |
| MCP 运行时 owner | 当前仓内未找到独立 MCP 客户端/管理 crate |
| TS extension runtime | 旧 `extensions` 的 Rust 对应物不存在；本方案先返回 unavailable，后续如需支持再新增运行时 |
| 插件刷新语义 | `plugins` 只刷新动态 inventory 和插件拥有的组件，不 remount builtin；代次安全和失败回滚仍需实现时验证 |
| workspace identity | 是否已有统一服务；没有的话由哪个 crate 提供 |
| `instance.dispose` 是否关闭会话 | 已决定兼容优先不关闭；资源回收需求另立 |
| `server.reloaded` 事件 | 已确认旧实现不发布；Rust 作为新增能力发布到全局流，全部失败时不发 |
| OpenAPI 多响应 | 本方案选择运行时兼容 + SDK 测试；是否扩展契约另立任务 |
