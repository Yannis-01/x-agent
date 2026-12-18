## Context

扩展 sidecar 目前在 `mount_extension_sidecar` 里一次性扫描旧扩展来源
（用户级 `extensions/`、项目 `.cac/extensions/`、`extensions.json` 与 npm
扩展），为每个入口生成 `PluginLoadRequest` 并调用 `SidecarBridge::register_plugin`。
插件管理（`PluginCatalog::reconcile_reported`）已经按安装记录和启用状态计算出
`PluginInstance` 列表，并把技能、命令、子代理、hooks 与 MCP 服务器登记到各自的
目录服务；它没有把插件的 `extensions/` 目录交给 sidecar。

现有实现有四个必须先解决的结构问题：

1. `mount_extension_sidecar` 在旧扩展为空时直接返回，`ExtensionSidecarPlugin` 不
   挂载，`PluginExtensionService` 也就不会发布。
2. 插件管理在 `runtime_plugins.rs` 中先于 sidecar 挂载，`ComponentCatalogs` 在
   `apply` 时用 `service_snapshot` 构造，服务必然还不存在。
3. `SidecarBridge` 的会话过滤只在 `SessionFilter` 存在时生效；项目级插件扩展在
   没有旧版 session requirement 时会进入共享单元，并可能收到其他项目会话的事件、
   SDK 调用与工具目录。
4. `ExtensionSidecarPlugin::apply` 只在非 session-scoped 时安装 tool-before、
   tool-after 与 `permission.ask`；存在旧版 session requirement 时插件扩展的
   这些 hook 不会安装。

### 横切约定

策略: 自主设计
参考源: 无

- 插件扩展的身份必须跨进程重启稳定；同一份安装重复 reconcile 不得改变插件 ID。
- 插件扩展入口必须位于该插件安装目录内；注册、装载前都要重新校验，拒绝 `..`、
  绝对路径、目录符号链接与指向根目录外的文件符号链接。
- 插件扩展的装载/清理必须幂等；清理不得为了发送 `plugin/unload` 而拉起已空闲
  退出的单元。
- 插件扩展不得改变旧扩展来源的插件 ID、装载顺序或授权。
- 插件扩展的会话可见性由插件范围决定：用户级对全部会话可见，项目级/项目本地
  只对工作目录位于该项目的会话可见；无法确定会话工作目录时按不可见处理。
- 所有注册/清理失败只影响对应扩展，记录 `tracing` 事件并在 reconcile 报告中
  返回，不得中断其余插件或其余扩展。
- 插件代码与插件 hooks、MCP 服务器处于同一信任级别；模块顶层会在共享单元内
  执行，但事件、工具执行、SDK 回调与 `$/active` 必须按会话策略过滤。
- 工具目录是进程级注册，模型侧工具清单不按会话裁剪；项目隔离在工具执行层强制，
  与现有旧扩展工具的行为一致。该限制写入 spec 与风险段。

### 知识路由

tags: []
routed_skills: []

## Goals / Non-Goals

**Goals:**

- 已启用插件的 `extensions/` 脚本在 reconcile 后自动注册到 sidecar，并按需装载。
- 插件禁用、卸载、版本变化或 reconcile 后不再启用时，对应扩展脚本被清理。
- 索引以 `(插件名, 版本, 市场, 范围, 项目目录, 安装根目录, 扩展文件相对路径)`
  唯一区分脚本，并可从插件 ID 反查来源。
- 项目级插件扩展只对属于该项目的会话生效，覆盖事件、工具执行、SDK 回调与
  `$/active`。
- 保留旧扩展来源的行为与授权模型。
- 提供运行时开关与可观测的 reconcile 报告。

**Non-Goals:**

- 不在 `plugin.json` 中新增 `extensions` 声明字段；第一版固定扫描插件根目录下
  的 `extensions/`。
- 不修改 `boundary-wire` 协议或 CodeAgentPluginHost 的 `plugin/load` 实现。
- 不支持插件扩展的 npm 包形式或 `extensions.json` 形式。
- 不提供插件扩展的 HTTP 管理接口；索引通过 reconcile 报告与日志观察。
- 不改变插件启用/禁用设置的存储格式。
- 不实现按会话惰性装载项目扩展；模块顶层在共享单元执行，隔离在派发层完成。
- 不实现按会话裁剪模型侧工具清单；工具名称与描述进程级可见，执行按会话拒绝。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `crates/core/contracts/plugin-management-contracts/src/plugin_extensions.rs` | 插件扩展目录服务契约、来源、失败与报告 DTO | `specs/plugin-extension-scripts/spec.md` | 1 |
| `crates/core/contracts/plugin-management-contracts/src/lib.rs` | 导出插件扩展契约 | 同上 | 1 |
| `crates/core/plugins/tools-and-extensions/plugin-management/src/catalog.rs` | `PluginInstance` 规范化版本；缓存最近实例；reconcile 后调用扩展服务；retire 前清理；`PluginReloaded` 扩展字段 | `crates/core/plugins/tools-and-extensions/plugin-management/src/catalog.rs::reconcile_reported` | 1 |
| `crates/core/plugins/tools-and-extensions/plugin-management/src/providers.rs` | `ComponentCatalogs` 保存晚绑定句柄并暴露异步 reconcile | `crates/core/plugins/tools-and-extensions/plugin-management/src/providers.rs::ComponentCatalogs` | 1 |
| `crates/core/plugins/tools-and-extensions/plugin-management/src/plugin.rs` | 注入晚绑定句柄、启动可取消的服务发现轮询 | `crates/core/plugins/tools-and-extensions/plugin-management/src/plugin.rs::apply` | 1 |
| `crates/core/plugins/tools-and-extensions/plugin-management/src/reload.rs` | 把扩展失败映射进 `ReloadPartResult` | `crates/core/plugins/tools-and-extensions/plugin-management/src/reload.rs` | 1 |
| `crates/core/bootstrap-runtime/src/service/runtime_plugins/extension_sidecar.rs` | 只要运行时入口存在且开关启用就挂载；保留旧扩展挂载；读取开关 | `crates/core/bootstrap-runtime/src/service/runtime_plugins/extension_sidecar.rs::mount_extension_sidecar` | 1 |
| `crates/compatibility/plugin-host-manager/src/runtime.rs` | 注册/注销、入口校验、会话策略、cwd、统一安全 ID、工具执行过滤 | `crates/compatibility/plugin-host-manager/src/runtime.rs::SidecarBridge` | 1 |
| `crates/core/plugins/tools-and-extensions/ecosystem-compatibility/src/plugin/extensions.rs` | 扫描、索引、diff、pending 状态与服务实现 | `specs/plugin-extension-scripts/spec.md` | 1 |
| `crates/core/plugins/tools-and-extensions/ecosystem-compatibility/src/plugin.rs` | 发布服务、检查开关、安装 session-scoped 下的 hook、未过滤的扩展 active 同步 | `crates/core/plugins/tools-and-extensions/ecosystem-compatibility/src/plugin.rs::apply` | 1 |
| `crates/core/plugins/tools-and-extensions/ecosystem-compatibility/src/plugin/activation.rs` | 记录会话创建/恢复/cwd 变更；单元激活时刷新进程级工具登记 | `crates/core/plugins/tools-and-extensions/ecosystem-compatibility/src/plugin/activation.rs::UnitActivation` | 1 |
| `crates/core/plugins/tools-and-extensions/ecosystem-compatibility/src/plugin/hooks.rs` | 按 `HookAudience` 过滤 listener 发现、权限预检与派发 batch | `crates/core/plugins/tools-and-extensions/ecosystem-compatibility/src/plugin/hooks.rs::dispatch_tool_hook` | 1 |
| `crates/core/plugins/tools-and-extensions/ecosystem-compatibility/src/plugin/tools.rs` | 工具命名空间、原名回传、会话 cwd 作为 ToolContext | `crates/core/plugins/tools-and-extensions/ecosystem-compatibility/src/plugin/tools.rs::build_definition` | 1 |
| `crates/core/plugins/tools-and-extensions/ecosystem-compatibility/tests/unit/plugin_extensions.rs` | 扫描、索引、diff、注册与隔离测试 | `design.md##Test Design` | 1 |
| `crates/compatibility/plugin-host-manager/tests/runtime_bridge.rs` | 桥接层注册/注销/会话策略/cwd/安全集合测试 | `design.md##Test Design` | 1 |
| `crates/core/plugins/tools-and-extensions/plugin-management/tests/providers.rs` | 已启用实例、项目目录、晚挂载与 retire 测试 | `design.md##Test Design` | 1 |
| `crates/core/plugins/tools-and-extensions/plugin-management/tests/reload.rs` | 扩展失败进入 reload 报告的测试 | `design.md##Test Design` | 1 |
| `crates/core/bootstrap-runtime/tests/unit/service/runtime_plugins/extension_sidecar/tests.rs` | 插件-only 挂载与开关测试 | `design.md##Test Design` | 1 |

### D1-1. 服务调用 + reconcile 驱动，插件不调用宿主

`PluginExtensionBackend` 是 sidecar 实现的异步端口，`PluginExtensionService` 是
插件管理使用的 Cordis Service 包装；两者分离是为了让 plugin-management 测试可以
注入假后端。插件管理在 `reconcile_reported` 构造完全部 `PluginInstance` 后调用内部方法
`reconcile_extensions_locked(&instances)`；sidecar 侧实现负责扫描、索引与桥接层
调用。插件脚本不调用宿主注册接口，因为脚本运行在单元内，装载前无法注册自己，
且启用状态由宿主设置决定。

### D1-2. sidecar 主动注册服务 + 实例缓存解决挂载顺序

插件管理先于 sidecar 挂载。不要把 `PluginExtensionService` 声明为插件管理的可选
依赖：Cordis 会把“可选依赖从缺失变为可用”视为 target 变化，退休并重新 `apply`
插件管理，导致技能、命令、子代理与 MCP 被重复注销/登记。

设计改为 sidecar 主动注册：

```rust
type ExtensionHandle = Arc<RwLock<Option<Arc<PluginExtensionService>>>>;
```

- `PluginCatalog` 持有句柄和 `Arc<RwLock<Vec<Arc<PluginInstance>>>>` 最近实例缓存；
  `reconcile_reported` 在已持有 `reconciling` 锁时更新缓存并调用内部的
  `reconcile_extensions_locked(&instances)`，不再获取该锁。
- `PluginManagementService` 增加 `register_extension_service(Arc<PluginExtensionService>)`：
  写入句柄后调用 `reconcile_extensions_from_cache()`（先获取 `reconciling` 锁，再调用
  内部方法），不重复登记技能、命令、子代理与 MCP。
- `ExtensionSidecarPlugin::apply` 在发布 `PluginExtensionService` 后调用该方法；
  插件管理不再启动服务发现轮询，也没有 60 秒超时告警。
- 完整 reconcile 把失败写入 `Reconciled.extension_failures`；直接注册路径把报告写入
  `PluginCatalog.last_extension_report` 并记录日志。注册与设置变化不会用旧缓存覆盖
  新状态。
- `retire` 先执行扩展清理再设置 `retired`；句柄随目录退役失效，不会在退役后重新
  注册。

### D1-3. 索引键与插件 ID

```rust
struct ExtensionKey {
    plugin_name: String,
    version: String,
    marketplace: String,
    scope: PluginScope,
    project: Option<PathBuf>,
    root: PathBuf,
    file: String,
}
```

- `version` 使用 `normalize_version` 规范化：安装记录版本优先，其次清单版本，
  最后 `0.0.0`；`1.0` 与 `1.0.0` 产生同一 ID。
- `project` 是规范化后的项目目录；用户级与内置插件为 `None`。
- `root` 是规范化后的安装根目录；同一版本重装到新路径会产生新条目。
- `file` 是 `/` 分隔的相对路径。

插件 ID：

```text
plugin-extension:<name>@<marketplace>:<version>:<scope>:<install-hash>:<file>
```

`install-hash` 是 `root` 与 `project` 规范化路径的 SHA-256 摘要，取前 32 位
十六进制。碰撞概率远低于 64 位哈希；来源反查通过索引值完成，不依赖 ID 解析。
旧扩展 ID 来自文件名 stem；发现旧扩展时如果生成的 ID 以
`plugin-extension:` 开头，跳过该文件并记录警告。内置插件的 `managed` 范围按
用户级处理（`project = None`）。

### D1-4. 发现与路径校验

扫描 `<插件根目录>/extensions/`：

- 递归最大深度 8（`extensions/` 自身为第 0 层，第 8 层文件仍接受，第 9 层跳过）；
  跳过 `node_modules`、`.git`、隐藏目录与目录符号链接；`extensions/` 自身是符号
  链接时整个目录跳过。
- 只接受 `.ts`、`.js`、`.mjs`、`.cjs` 文件；按规范化相对路径排序。
- 单插件最多 256 个脚本；超出的部分计入 `skipped` 并记录警告。
- 单个文件超过 `DEFAULT_MAX_FILE_BYTES` 时跳过并计入 `failed`。
- 入口规范化：`canonicalize` 后去掉 Windows `\\?\` 前缀；root 与 entry 都使用
  非 verbatim 绝对路径。`canonicalize` 失败按失败处理。
- 文件符号链接：解析后的目标必须位于插件根目录内且是普通文件；目录符号链接
  不跟随。
- 注册与 `check_entry` 都重新校验 entry 仍位于 root 内，防止注册后被替换。

### D1-5. 桥接层动态注册与清理

`SidecarBridge` 增加：

- `register_plugin_extension(request, policy)`：清除该插件 ID 的
  `disabled_plugins` 标记，保存 `ExtensionPolicy` 与入口白名单，调用
  `register_plugin`；若单元已 Ready 则立即 `load_plugin`，失败计入报告但保留
  登记，等待下一次 reconcile 或单元重启。注册失败时回滚策略、白名单与
  `disabled_plugins` 标记。
- `unregister_plugin_extension(plugin_id)`：使用不嵌套 `start_lock` 的专用卸载
  路径：持有 `start_lock` 时只调用 `request_now`，不调用会再次获取
  `start_lock` 的 `begin_request`。单元 Ready 且插件已装载时先发送
  `plugin/unload`，成功后才删除本地状态；发送失败返回错误并保留状态，下一次
  reconcile 重试。单元未就绪时只删除本地状态。
- 清理项：`load_requests`、`declared_hooks`、`event_cursors`、`dropped_events`、
  `disabled_plugins`、会话策略、入口白名单、capability 报告；在途调用由单元
  卸载负责失效，内核侧 `allows` 在策略删除后立即拒绝新的回调。
- 入口白名单按插件 ID 保存 `(entry, root)`，注销时删除；`check_entry` 即使启动
  allowlist 为空也始终校验插件扩展的 entry 与白名单一致并重新执行根目录包含检查。

### D1-6. 会话策略贯穿所有派发路径

`ExtensionPolicy { project: Option<PathBuf> }` 按 `plugin_id` 保存。桥接层统一
使用 `allows(plugin, session)`：

- 策略存在且 `project = None` → 允许全部具体会话；cwd 未知时也允许，工具上下文
  回退到插件安装根目录。
- 策略存在且 `project = Some(root)` → 会话 cwd 已知且位于 `root` 内才允许。
- 会话 ID 为空或 `*` → 拒绝。

带策略的插件扩展完全跳过 grant 的会话匹配：

- `check_entry` 不执行“授权会话非空”与“每个 session id 被 allows 接受”的检查，
  只校验入口白名单与根目录包含。
- `filter_load_request` 保留原始 grants，不删除 `["*"]`。
- `allows_registered` 对带策略的请求直接返回 `allows(plugin, session)`，不要求
  grant 中出现具体会话 ID。
- `session_opened` 使用 `allows_registered`；`idle_now` 的保活判断同样使用该结果。

以下路径都必须调用 `allows`，不能因 `sessions = None` 短路：
`allows_event`、`allows_call`、`allows_registered`、`session_opened`、
`notify_event`、`replay_targets`、`set_active`、`set_extension_active`、
`execute_tool`。

`set_active` 保留旧扩展的 workspace 过滤；新增 `set_extension_active(active)`
接收未过滤的活跃会话，只更新带策略的插件扩展。`active = None` 时向全部插件
发送清空通知，并删除不允许的插件扩展的 `init.active`，但不清空 `session_cwd`。

`session_opened` 在没有任何已登记插件时返回 `false`；`UnitActivation::ensure`
在桥接层没有已登记插件时不拉起单元。这样默认开启开关但没有任何扩展的部署不会
启动空单元，也不会为无目标事件缓冲。

桥接层增加 `has_registered_plugins()`，区分“没有登记”和“已登记但尚未启动”；
`UnitActivation::ensure` 与 `notify_event` 都使用该接口。`notify_event` 在没有
已登记插件时立即返回，不写入 `event_buffer`。

session-scoped 桥接上安装的 tool-before、tool-after 与 `permission.ask` 使用
`HookAudience::PluginExtensions`。audience 必须贯穿三处，不能只在派发时过滤：

- listener 发现：`listens_for_session(event, phase, session, audience)` 与
  `declared_hook_listeners(event, phase, audience)` 在 `PluginExtensions` 下只返回
  带策略的插件扩展；
- 权限预检：`has_plugins_without_manifest_for_session(session, audience)`、
  `has_security_plugins_for_session(session, audience)`、
  `has_security_plugins_without_manifest_for_session(session, audience)`、
  `ensure_security_plugins_ready_for_session(session, audience)` 与
  `ensure_permission_manifests(bridge, session, audience)` 在 `PluginExtensions`
  下只统计带策略的插件扩展，旧扩展（包括旧安全插件）缺清单不会阻断
  `permission.ask`，也不会触发预检拉起单元；
- 派发：`dispatch_tool_hook` 过滤 listeners 与发送给单元的 batch。

这样 session-scoped 下只有旧扩展声明 `permission.ask` 时，handler 返回 `Next`
交给下一个处理者，不会出现“认领后 NoListener/Unavailable”。非 session-scoped
桥接使用 `HookAudience::All`，行为不变。

### D1-7. 会话工作目录

`RuntimeShared.session_cwd: RwLock<HashMap<String, PathBuf>>` 由以下生产者写入，
写入必须先于 `session_opened` 的策略判断：

- `SessionCreatedEvent` 的 `cwd`；
- `SessionStateRestoredEvent` 的 `cwd`；
- 会话 cwd 变更事件；
- `set_active` / `set_extension_active` 携带的 `ActiveSession.cwd`。

`notify_active` 是 outbound 通知，不是 cwd 生产者。`session_closed` 删除对应条目；
`set_active(None)` 不清空 cwd 映射。cwd 与 project 都做 `canonicalize` + 去
verbatim 前缀；Windows 比较使用规范化后的路径，失败按拒绝处理。sidecar 挂载时
用 `ActiveSessionService::current()` 补种当前活跃会话的 cwd；挂载前创建且没有
恢复事件的会话在 cwd 到达前按拒绝处理。

### D1-8. PluginLoadRequest 字段

| 字段 | 取值 |
|---|---|
| `entry` | 规范化后的脚本绝对路径（非 verbatim） |
| `directory` / `worktree` | 插件安装根目录 |
| `scope` | 安装范围字符串（`user` / `project` / `local` / `managed`） |
| `init` | `{"plugin":{"name","version","marketplace","scope","root","project"}}` |
| `grants` | `HookGrant { grant_id: "plugin-extension-sdk", kind: Sdk, session_ids: ["*"], capabilities: SDK_METHODS }` |
| `source_digest` | `None` |

`session_ids: ["*"]` 只是传输层授权，不是授权决策；内核在每次 `service/call`、
事件、工具与 `$/active` 上重新执行 `allows`。插件扩展不受旧版 profile
`session_extensions` 收窄，因为它们不是工作区依赖，而是插件组件；其授权来源是
插件启用状态与项目范围。

### D1-9. 工具命名空间与执行隔离

插件扩展声明的工具注册为
`plugin.<插件名>.<脚本文件名>.<工具名>`（`ToolName` 只接受字母、数字、`_`、
`-` 与 `.`），执行时把原名回传给单元。脚本文件名用于区分同一插件内多个脚本
声明的同名工具。
工具注册是进程级的，模型侧工具清单不按会话裁剪；项目隔离在执行层强制：
`execute_extension_tool` 调用 `bridge.execute_tool`，后者在执行前、拉起单元后、
返回后三次检查 `allows(plugin_id, session_id)`，项目外会话得到
`extension outside session scope`。插件扩展工具的 `ToolContext.directory` 与
`worktree` 使用会话 cwd（通过 `bridge.session_cwd(session_id)` 获取）；cwd 未知时，
用户级扩展回退到插件安装根目录，项目级扩展已被 `allows` 拒绝，不会执行。旧扩展
工具继续使用进程 workspace，行为不变。

该行为与现有旧扩展工具一致；按会话裁剪模型侧工具清单需要会话级 tool scope，
不在本次范围内，记录为后续项。

`UnitActivation::ensure` 不按会话注销或重注册工具；它在单元激活时读取
`bridge.registered_tools()` 并刷新进程级登记。`registered_tools()` 的语义是：
非 session-scoped 桥接返回全部未禁用工具；session-scoped 桥接只返回带策略的
插件扩展工具，旧扩展工具保持此前不进入进程级目录的行为。插件扩展注册或注销后，
服务调用
`activation.refresh_tools()` 触发一次刷新，避免已禁用扩展的工具名称残留在目录中。

桥接层增加 `plugin_root(plugin_id) -> Option<PathBuf>`，`ExtensionPolicy` 保存
`root`；`execute_extension_tool` 在会话 cwd 未知时用它回退 `ToolContext.directory`
与 `worktree`。

### D1-10. 报告与可观测性

```rust
struct PluginExtensionReport {
    registered: usize,
    removed: usize,
    skipped: usize,
    failed: Vec<PluginExtensionFailure>,
}

struct PluginExtensionFailure {
    plugin_id: String,
    plugin_name: String,
    version: String,
    marketplace: String,
    scope: PluginScope,
    file: String,
    stage: FailureStage, // Scan | Register | Remove
    reason: String,
}
```

- 内部 `reconcile_extensions_locked` 返回 `PluginExtensionReport`；完整 reconcile
  把 `failed` 写入 `Reconciled.extension_failures`，轮询路径把报告写入
  `PluginCatalog.last_extension_report` 并记录日志；
  `PluginCatalog::reload` 优先读取最近一次完整 reconcile 的
  `Reconciled.extension_failures`，没有时读取 `last_extension_report`；
  `PluginReloaded`（位于 plugin-management 的 `catalog.rs`）增加
  `extension_failed: usize` 与 `extension_errors: Vec<String>`；`PluginCatalog::reload`
  从 `Reconciled` 填充，`reload.rs` 映射进 `ReloadPartResult`，`server.reload`
  可以报告具体插件与文件。
- 日志 target 固定 `codeagent_extension_sidecar`，字段包含 `plugin.id`、
  `plugin.name`、`plugin.version`、`plugin.marketplace`、`plugin.scope`、
  `extension.file`、`stage`、`reason`。

### D1-11. 运行时开关与回滚

环境变量 `CODEAGENT_PLUGIN_EXTENSIONS` 控制插件扩展，默认启用；取值
`0` / `false` / `off` / `no` 时关闭。关闭时：

- `mount_extension_sidecar` 仍为旧扩展挂载 sidecar；
- `ExtensionSidecarPlugin::apply` 不发布 `PluginExtensionService`，也不调用
  `register_extension_service`；
- 已运行的单元在下一次空闲退出或进程重启后不再装载插件扩展；
- 旧扩展来源不受影响。

回滚只需设置环境变量并重启，不需要改代码。该开关在挂载时读取，不提供运行期
动态切换。

### D1-12. 安全插件统一视图

`CODEAGENT_SECURITY_PLUGIN_IDS` 仍使用插件基础 ID（`name@marketplace`）。注册
插件扩展时，如果基础 ID 在安全集合中，把扩展 ID 加入运行期安全集合；注销时
移除。桥接层提供统一的 `security_ids()` 视图（静态集合 ∪ 运行期集合），以下路径
全部改用该视图：

- `is_security_plugin`；
- `has_security_plugins_for_session`；
- `has_security_plugins_without_manifest_for_session`；
- `ensure_security_plugins_ready_for_session`；
- capability `disabled` 降级、`reconcile_worker` 与 SDK 回调的安全判断。

单元侧 `securityPluginIds` 在握手时确定，动态注册的插件扩展不会出现在单元的
归因列表里；内核侧 fail-closed 与 `security.unavailable` 仍然生效。该限制记录
在风险段。权限预检在当前 `HookAudience` 范围内保持 fail-closed：任何已登记扩展
未上报清单都会阻止 `permission.ask`，插件扩展不例外；`PluginExtensions` audience
下旧扩展（包括旧安全插件）不参与预检。

### D1-13. 退役清理与轮询取消

`PluginCatalog::retire` 在设置 `retired` 之前调用
`reconcile_extensions(&[])`，让 sidecar 注销全部插件扩展；服务已经不存在时跳过
并记录 debug 日志。服务发现轮询任务绑定 `PluginRunContext` 的取消信号，退役时
退出，不会在清理后重新注册。

### D1-14. session-scoped 下的 hook 安装

`ExtensionSidecarPlugin::apply` 无条件安装 tool-before、tool-after 与
`permission.ask`。非 session-scoped 桥接使用 `HookAudience::All`，行为不变；
session-scoped 桥接使用 `HookAudience::PluginExtensions`，`dispatch_tool_hook` 只
把带策略的插件扩展加入 listeners，旧扩展保持此前不参与这些 hook 的行为。hook
内部仍按 `allows` 与 `listens_for_session` 过滤。这样不存在“apply 时还没有插件
扩展、之后也不补装”的时序问题，也不改变旧扩展行为。

### D1-15. 注册/清理的 pending 状态

索引条目增加 `state: PendingRegister | Registered | PendingRemove`，状态转换如下：

| 当前状态 | 事件 | 下一状态 | 动作 |
|---|---|---|---|
| 新条目 | 首次发现 | `PendingRegister` | 尝试注册/装载 |
| `PendingRegister` | 注册或装载成功 | `Registered` | 记录成功 |
| `PendingRegister` | 注册或装载失败 | `PendingRegister` | 记录失败，下一次 reconcile 重试 |
| `PendingRegister` | 来源被禁用/移除 | 删除 | 不再注册；不计入 `removed` |
| `Registered` | 来源被禁用/移除 | `PendingRemove` | 尝试卸载 |
| `PendingRemove` | 卸载成功或单元未就绪 | 删除 | 清理本地状态 |
| `PendingRemove` | 卸载失败 | `PendingRemove` | 记录失败，下一次 reconcile 重试 |
| `PendingRemove` | 来源重新启用 | `Registered` | 取消移除；若单元未装载则转 `PendingRegister` |
| `Registered` | 版本/root/file 变化 | 先 `PendingRemove` 再新条目 | 旧条目清理后注册新条目 |

这样“失败只影响对应扩展”“下一次 reconcile 重试”和“重新启用取消移除”都有
状态支撑。

### D1-16. 退役清理失败与工具刷新

`PluginCatalog::retire` 在设置 `retired` 之前调用 `reconcile_extensions(&[])`。若
个别扩展卸载失败，retire 记录 `error` 并继续；插件管理已经退役，不再重试，sidecar
侧由单元下一次空闲退出或进程重启回收。插件扩展注册/注销成功后调用
`activation.refresh_tools()`，让进程级工具目录立即反映变化；执行层仍按 `allows`
拒绝项目外调用。

retire 的扩展清理是 best-effort：个别卸载失败不阻止技能、命令、子代理与 MCP 的
退役，失败条目记录在 retire 日志中。

### D1-17. ToolRuntimeService 前置条件

`ExtensionSidecarPlugin` 依赖 `ToolRuntimeService` 安装 tool-before、tool-after 与
`permission.ask`。当插件扩展开关启用但 `state.tool_runtime` 缺失时，
`mount_extension_sidecar` 返回错误且不发布 `PluginExtensionService`，不再静默
返回 `Ok(())`。开关关闭时，旧扩展仍按现有逻辑挂载；若旧扩展需要 hook 而
`ToolRuntimeService` 缺失，保持现有行为（关闭 bridge 后返回 `Ok(())`），因为
该路径与插件扩展无关。

## Risks / Trade-offs

- [共享单元会执行项目扩展的模块顶层代码] → 插件代码与 hooks/MCP 同信任级别；
  事件、工具执行、SDK 与 `$/active` 全部按会话策略过滤；测试覆盖项目外会话收不到
  派发。
- [工具清单进程级可见] → 与现有旧扩展工具一致；执行层三次 `allows` 检查；按会话
  裁剪清单需要会话级 tool scope，列为后续项。
- [索引键遗漏项目目录导致多项目安装互相覆盖] → 键包含 `project` 与 `root`；
  测试覆盖同插件两个项目与同版本换路径重装。
- [符号链接或 `..` 使入口逃逸插件目录] → 注册与 `check_entry` 双重校验；
  测试覆盖 `..`、目录符号链接、内外文件符号链接。
- [禁用插件时清理反而拉起单元] → 专用卸载路径不嵌套 `start_lock`，仅在单元
  Ready 且插件已装载时发送 `plugin/unload`；测试覆盖单元未就绪时的清理。
- [会话 cwd 未知导致误放行] → 未知 cwd 一律拒绝；测试覆盖未知会话、恢复会话
  与 workspace 外会话。
- [晚挂载导致插件扩展静默丢失] → 60 秒服务发现轮询 + 超时 warn + 设置变化/
  reload 重试；测试覆盖晚于 5 秒挂载。
- [动态安全插件无法进入单元归因列表] → 内核侧统一安全视图与 fail-closed 仍
  生效；记录限制，后续可扩展 `security/update` 通知。
- [插件扩展工具与旧工具同名] → 工具名加 `plugin.<插件名>.` 前缀；测试覆盖同名
  工具并存。
- [没有 ToolRuntimeService 时 sidecar 插件无法挂载] → ToolRuntimeService 是
  `ExtensionSidecarPlugin` 的硬依赖；缺失时插件不激活，`mount_extension_sidecar`
  返回错误且不发布服务。该前置条件写入挂载日志。

## Test Design

### 测试策略

- 单元测试: `plugin_extensions.rs` 覆盖扫描、路径校验、索引、diff、pending 状态、
  ID 稳定性、版本规范化、多项目安装、符号链接与限制；`runtime_bridge.rs` 覆盖
  桥接层注册、清理、会话策略、cwd、统一安全集合与工具执行过滤；`providers.rs`
  覆盖只传递已启用实例、项目目录、晚挂载、retire 与 reload 报告。
- 集成测试: `ecosystem-compatibility` 使用记录帧的假传输层验证
  `plugin/load` / `plugin/unload` 的实际发送、单元未就绪时清理不拉起、单元已
  运行时启用立即装载；`plugin-management` 使用临时安装目录验证端到端
  reconcile 与 reload 报告；`bootstrap-runtime` 验证插件-only 挂载与开关。

### Spec → Test 映射

| 行为 | 前置 | Test Function | Type | 期望值 |
|------|------|---------------|------|--------|
| 已启用插件的扩展脚本被注册 | 临时插件根目录含 `extensions/a.ts`，实例 scope=user | `fn enabled_plugin_extensions_are_registered()` | sdv | 注册 1 个插件，ID 为 `plugin-extension:demo@team:1.0.0:user:<hash>:extensions/a.ts` `[design.md:D1-3]` |
| 无 extensions 目录不注册 | 插件根目录无 `extensions/` | `fn plugin_without_extensions_registers_nothing()` | sdv | registered=0、removed=0、failed=0 `[design.md:D1-4]` |
| 嵌套脚本使用相对路径 | 插件含 `extensions/nested/b.js` | `fn nested_scripts_use_relative_paths()` | sdv | file=`extensions/nested/b.js` `[design.md:D1-4]` |
| 两个插件同名文件互不覆盖 | 两个插件各含 `extensions/index.ts` | `fn same_file_name_in_two_plugins_does_not_collide()` | sdv | 两个不同插件 ID `[design.md:D1-3]` |
| 超过 256 个脚本被截断 | 插件含 257 个合法脚本 | `fn per_plugin_limit_is_reported()` | sdv | 注册 256 个、skipped=1 `[design.md:D1-4]` |
| 超过深度限制被跳过 | 插件含第 9 层脚本 | `fn depth_limit_is_reported()` | sdv | skipped=1 `[design.md:D1-4]` |
| 隐藏目录与依赖目录被跳过 | 插件含 `.hidden/a.ts` 与 `node_modules/b.js` | `fn hidden_and_dependency_directories_are_skipped()` | sdv | 两者均不注册 `[design.md:D1-4]` |
| 禁用插件的扩展被清理 | 先注册 user 实例，再以空实例列表 reconcile | `fn disabled_plugin_extensions_are_removed()` | sdv | 注销 1 个插件，索引为空 `[design.md:D1-5]` |
| 版本变化替换入口 | 版本从 1.0.0 变为 1.1.0 | `fn version_change_replaces_entries()` | sdv | 注销旧 ID、注册新 ID `[design.md:D1-3]` |
| 版本写法规范化 | 安装记录版本 `1.0` | `fn version_is_normalized()` | sdv | ID 使用 `1.0.0` `[design.md:D1-3]` |
| 重复 reconcile 幂等 | 连续两次相同实例列表 | `fn reconcile_is_idempotent()` | sdv | 第二次 registered=0、removed=0、failed=0 `[design.md:D1-1]` |
| 同插件两个项目并存 | 同插件版本在 `/p` 与 `/q` 各装一份 | `fn same_plugin_in_two_projects_coexists()` | sdv | 两个索引条目，各自只对自己的项目会话可见 `[design.md:D1-3]` |
| 同版本换路径重装 | 同版本从 `/a` 重装到 `/b` | `fn same_version_reinstall_replaces_entry()` | sdv | 旧条目清理、新条目注册 `[design.md:D1-3]` |
| 路径逃逸被拒绝 | 校验函数收到 `../escape.ts` | `fn parent_traversal_is_rejected()` | sdv | 不注册，failed=1 `[design.md:D1-4]` |
| 目录符号链接不跟随 | `extensions/link` 指向外部目录 | `fn directory_symlink_is_not_followed()` | sdv | 不注册外部文件 `[design.md:D1-4]` |
| 文件符号链接内外 | 链接目标在根内/根外 | `fn file_symlink_target_is_checked()` | sdv | 根内接受、根外拒绝 `[design.md:D1-4]` |
| 注册后入口被替换 | 注册后把文件换成根外符号链接 | `fn replaced_entry_is_rejected_on_load()` | sdv | `check_entry` 拒绝 `[design.md:D1-5]` |
| 项目级扩展只对项目会话可见 | project=`/p`，会话 cwd=`/p/a` 与 `/q` | `fn project_extensions_are_session_scoped()` | sdv | `/p/a` 允许，`/q` 拒绝 `[design.md:D1-6]` |
| 用户级扩展对全部会话可见 | project=None | `fn user_extensions_are_visible_to_all_sessions()` | sdv | 任意具体会话允许 `[design.md:D1-6]` |
| 未知会话 cwd 默认拒绝 | project=`/p`，会话无 cwd | `fn unknown_session_cwd_is_denied()` | sdv | 拒绝 `[design.md:D1-7]` |
| 会话 cwd 延迟到达 | 先创建会话无 cwd，后写入 cwd | `fn delayed_session_cwd_is_re_evaluated()` | sdv | 写入前拒绝、写入后允许 `[design.md:D1-7]` |
| 恢复会话记录 cwd | `SessionStateRestoredEvent` 带 cwd | `fn restored_session_cwd_is_recorded()` | sdv | 项目扩展对该会话可见 `[design.md:D1-7]` |
| workspace 外会话不被过滤 | 活跃会话 cwd 在进程 workspace 外 | `fn session_cwd_outside_workspace_is_recorded()` | sdv | 仍记录并参与策略判断 `[design.md:D1-7]` |
| session-scoped 下项目会话可打开 | 旧版 session requirement 存在，项目会话打开 | `fn session_scoped_project_session_opens()` | sdv | `session_opened` 返回 true，单元可保活 `[design.md:D1-6]` |
| 单元未就绪时清理不拉起 | 插件已登记但单元 stopped | `fn cleanup_does_not_start_unit()` | sdv | 不发送 `plugin/unload`，本地登记被删除 `[design.md:D1-5]` |
| 单元已运行时启用立即装载 | 单元 Ready，注册新扩展 | `fn enabling_plugin_loads_into_running_unit()` | sdv | 发送 `plugin/load` `[design.md:D1-5]` |
| 卸载失败保留状态重试 | `plugin/unload` 返回错误 | `fn failed_unload_keeps_state_for_retry()` | sdv | `PendingRemove` 保留，下一次 reconcile 重试 `[design.md:D1-15]` |
| 注册失败保留状态重试 | `plugin/load` 返回错误 | `fn failed_register_keeps_state_for_retry()` | sdv | `PendingRegister` 保留，下一次 reconcile 重试 `[design.md:D1-15]` |
| 重新启用取消移除 | `PendingRemove` 时来源重新启用 | `fn reenable_cancels_pending_remove()` | sdv | 不卸载，转 `Registered` `[design.md:D1-15]` |
| 禁用删除待注册 | `PendingRegister` 时来源禁用 | `fn disable_deletes_pending_register()` | sdv | 不再注册 `[design.md:D1-15]` |
| 旧扩展不受影响 | 旧扩展 `foo@local` 与插件扩展同名文件 | `fn legacy_extensions_are_unchanged()` | sdv | 旧 ID 与注册顺序不变 `[design.md:D1-3]` |
| 旧扩展 ID 前缀冲突被跳过 | 旧扩展文件名生成 `plugin-extension:...` | `fn legacy_prefixed_id_is_skipped()` | sdv | 跳过并记录警告 `[design.md:D1-3]` |
| 会话策略贯穿事件与 SDK | sessions=None，项目 A 扩展 | `fn policy_gates_events_and_sdk_without_session_filter()` | sdv | 项目 B 会话收不到事件、SDK 调用被拒绝 `[design.md:D1-6]` |
| 工具执行按会话拒绝 | 项目 A 扩展声明工具，项目 B 会话调用 | `fn tool_execution_is_denied_outside_project()` | sdv | 返回 `extension outside session scope` `[design.md:D1-9]` |
| 工具目录保持进程级 | 项目 A 扩展声明工具 | `fn tool_catalog_is_process_global()` | sdv | 工具名在目录中可见，但项目 B 执行被拒绝 `[design.md:D1-9]` |
| session-scoped 下工具仍注册 | 旧版 session requirement + 插件扩展工具 | `fn session_scoped_tools_are_registered()` | sdv | `registered_tools()` 返回工具，执行按会话拒绝 `[design.md:D1-9]` |
| 用户级扩展 cwd 未知回退 | project=None，会话无 cwd | `fn user_tool_falls_back_to_plugin_root()` | sdv | ToolContext 使用插件根目录 `[design.md:D1-9]` |
| 同名工具不冲突 | 两个插件声明同名工具 | `fn same_tool_name_in_two_plugins_does_not_collide()` | sdv | 两个带命名空间的工具均注册 `[design.md:D1-9]` |
| 非权限扩展失败不阻断其他扩展 | 一个扩展扫描失败，另一个合法 | `fn one_failure_does_not_abort_other_extensions()` | sdv | 合法扩展注册，failed=1 `[design.md:D1-10]` |
| 运行时开关关闭且存在旧扩展 | `CODEAGENT_PLUGIN_EXTENSIONS=0`，旧扩展存在 | `fn disabled_flag_keeps_legacy_extensions()` | sdv | 旧扩展加载，插件扩展不注册 `[design.md:D1-11]` |
| 运行时开关关闭且无旧扩展 | `CODEAGENT_PLUGIN_EXTENSIONS=0`，无旧扩展 | `fn disabled_flag_without_legacy_does_not_mount()` | sdv | 不挂载、不发布服务、不注册插件扩展 `[design.md:D1-11]` |
| 默认启用 | 未设置开关 | `fn feature_is_enabled_by_default()` | sdv | 插件扩展注册 `[design.md:D1-11]` |
| sidecar 主动注册 | sidecar 发布服务并调用 register_extension_service | `fn direct_registration_reconciles_extensions_once()` | sdv | 扩展被注册，且不重复登记其他组件 `[design.md:D1-2]` |
| retire 清理 | 先注册再调用 retire | `fn retire_unregisters_plugin_extensions()` | sdv | 扩展被注销 `[design.md:D1-13]` |
| retire 部分卸载失败 | 一个扩展拒绝 unload 后 retire | `fn retire_continues_after_failed_extension_unload()` | sdv | 记录失败，其他组件继续退役 `[design.md:D1-16]` |
| 注册路径失败进入 reload 报告 | 仅直接注册发现扩展失败后 reload | `fn reload_reports_extension_failure_found_by_direct_registration()` | sdv | reload 结果含失败 `[design.md:D1-10]` |
| 安全插件基础 ID 映射 | 基础 ID 在安全集合 | `fn security_plugin_base_id_marks_extensions()` | sdv | 扩展 ID 进入统一安全视图，权限预检 fail-closed `[design.md:D1-12]` |
| session-scoped 下安装插件 hook | 旧版 session requirement + 插件扩展 | `fn hooks_are_installed_with_plugin_extensions()` | sdv | tool-before/after/permission.ask 安装 `[design.md:D1-14]` |
| session-scoped hook 不影响旧扩展 | 旧版 session requirement，无插件扩展 | `fn session_scoped_hooks_ignore_legacy_extensions()` | sdv | 旧扩展不参与这些 hook `[design.md:D1-14]` |
| 旧扩展单独声明 permission.ask | session-scoped，只有旧扩展声明 | `fn legacy_permission_ask_returns_next()` | sdv | 返回 Next，不触发预检 `[design.md:D1-6]` |
| 旧安全插件不触发预检 | session-scoped，只有旧安全插件缺清单 | `fn legacy_security_plugin_does_not_block_preflight()` | sdv | 返回 Next，不拉起单元 `[design.md:D1-6]` |
| 插件-only 挂载 | 无旧扩展，仅有插件扩展 | `fn plugin_only_extensions_mount_sidecar()` | sdv | sidecar 挂载并发布服务 `[design.md:D1-11]` |
| 单元重启按顺序重装 | 注册后单元崩溃重启 | `fn cold_start_reloads_plugin_extensions_in_order()` | sdv | 按登记顺序重装，策略保留 `[design.md:D1-5]` |
| 空登记不启动单元 | 无旧扩展、无插件扩展 | `fn empty_registry_does_not_start_unit()` | sdv | `session_opened` 返回 false，单元不启动 `[design.md:D1-6]` |
| 空登记不缓冲事件 | 无已登记插件时投递事件 | `fn empty_registry_drops_events()` | sdv | `event_buffer` 不增长 `[design.md:D1-6]` |
| 工具登记不按会话互斥 | 两个项目会话先后激活 | `fn tool_registration_is_not_session_scoped()` | sdv | 工具登记不被另一会话注销 `[design.md:D1-9]` |
| 注销后工具目录刷新 | 注册工具后禁用插件 | `fn unregister_refreshes_tool_catalog()` | sdv | 工具从目录移除 `[design.md:D1-16]` |
| reload 报告扩展失败 | reload 时扩展扫描失败 | `fn reload_reports_extension_failures()` | sdv | `ReloadPartResult` 含插件与文件 `[design.md:D1-10]` |
| set_active(None) 保留 cwd | 先记录 cwd 再清空活跃会话 | `fn set_active_none_keeps_session_cwd()` | sdv | cwd 映射保留 `[design.md:D1-7]` |
| 完整 reconcile 不死锁 | 启动时完整 reconcile 与直接注册并发 | `fn full_reconcile_does_not_deadlock()` | sdv | 两条路径都完成，报告不丢 `[design.md:D1-2]` |
| 关闭开关不注册 | `CODEAGENT_PLUGIN_EXTENSIONS=0` | `fn ut_mount_skips_when_disabled_and_no_legacy()` | sdv | 不发布服务、不调用注册 `[design.md:D1-2]` |
| 缺少 ToolRuntimeService | 无工具运行时 | `fn missing_tool_runtime_fails_mount()` | sdv | 返回错误且不发布服务 `[design.md:D1-17]` |
| 关闭开关且缺少 ToolRuntimeService | 开关关闭，无工具运行时 | `fn flag_off_without_tool_runtime_keeps_legacy_behavior()` | sdv | 不返回错误、不发布服务、旧扩展按原逻辑处理 `[design.md:D1-17]` |

## Review Focus

1. 插件根目录下 `extensions/` 含 `node_modules`、隐藏目录、目录符号链接和超过
   256 个文件时，期望跳过前三类、截断第四类并报告 `skipped`，不注册非法文件。
2. 同一插件同版本在 `/p` 与 `/q` 各有一份 project 安装且同时启用时，期望两个
   索引条目并存，project 条目只对自己的项目会话可见。
3. 插件扩展入口是文件符号链接，目标位于插件根目录内/外两种情况；期望前者
   接受、后者拒绝；注册后把文件替换为指向根目录外的符号链接，期望下一次
   `check_entry` 拒绝。
4. 会话先创建、后同步 cwd，且插件为项目级；期望 cwd 同步前拒绝、同步后允许；
   `set_active(None)` 不清空已有 cwd。
5. 插件扩展注册后单元崩溃重启；期望 `cold_start` 按登记顺序重新装载插件扩展，
   会话策略保留，旧扩展与插件扩展互不覆盖。
