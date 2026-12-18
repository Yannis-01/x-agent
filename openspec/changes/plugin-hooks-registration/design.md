# 插件钩子注册与生命周期清理

## Context

插件清单的 hooks 组件默认指向 `hooks/hooks.json`（`plugin-management/src/manifest.rs`），目前只参与组件清点，不进入 hook-management。现有 `CodeAgentHooks::register(scope, registrations)` 以 `HookOrigin.id` 作为来源标识，可按 `BySourceId` 删除，但没有来源索引、所有者 lease 与生命周期语义。

插件身份事实：`InstalledPlugin { id: "名称@市场", version, scope: User|Project|Local|Managed, project_path }`。同一插件可在多个范围/项目根并存，`PluginScope::priority()` 为 Local > Project > User。来源键必须区分版本、范围与项目根，但不得包含本机绝对路径。

### 信任边界与横切约定

- 契约类型放 `hook-management-contracts`，不得依赖 plugin-management-contracts；plugin-management 只通过 `CodeAgentHooksService` 调用。
- 进程内插件是受信代码：既有 `register` 已允许任意运行时钩子，`register_plugin` 不扩大该信任面，只是把来源身份、索引与生命周期收敛到受管路径。plugin-management 是唯一受管注册方；`owner_lease` 为其每个 catalog 实例通过 registrar 能力取得的秘密标识，`owner_epoch` 随创建顺序单调递增。
- 受管插件钩子只在插件启用时注册；禁用、卸载、升级、组件损坏必须同步清理（损坏以零钩子 tombstone 保持覆盖，fail-closed）。
- 日志、遥测与 `HookOutputPayload` 不得包含原始工具输入/输出、环境脚本、文件内容或本机绝对路径。`additional_context`/`system_message`/`reason` 是 hook **主动输出**的语义字段，允许携带面向模型/用户的文本；禁止的是引擎自动携带的原始工具输入输出、环境、产物与路径。source_id 只含不可逆路径摘要；token 与 `owner_lease` 只返回注册方，**永不记录到日志、错误、诊断或任何序列化输出**。
- 测试放各 crate 的 `tests/`；`src/` 不新增内联用例。

## Goals / Non-Goals

目标：插件启用后 hooks 组件立即生效（含项目子目录与 Local > Project > User 优先级）；禁用/卸载/升级/损坏后旧钩子立即消失；按唯一来源键查询与清理；并发 reconcile/退役无孤儿、无误删；`disableAllHooks` 关闭受管插件钩子；受管插件钩子仅允许 command/PowerShell 处理器。

边界：通用 `register` 的 `kind=Plugin` 运行时钩子保持原语义（不受管、不索引、不受 `disableAllHooks` 新规则影响，`pluginName` 回退 origin.id）；受管插件钩子**不支持改写工具输入/输出、授予权限或触发 effects**（功能结果剥离 `updated_*`、`permission_updates`、`effects`，并剥离 `decision=Allow`）；不提供编辑 UI；索引不持久化；不支持会话级冻结；内置（Managed）插件不参与；用户级（Global）钩子按安装时用户层启用，项目层对用户级安装的启停不改变其全局钩子（显式边界）。

## Decisions

### D1. 来源身份、范围与公开索引

```text
PluginHookScope = Global | Project { root } | Local { root }
PluginHookSource { plugin_id, version, scope, cwd, owner_lease }
source_id = "plugin:" + plugin_id + "@" + version + ":" + <global|project|local> + ":" + path_digest
path_digest = hex(SHA-256(canonical(root)))[..32]；Global 为 "none"
PluginHookIndexEntry { source_id, plugin_id, version, scope, project_root, hook_count, generation, content_hash }
```

`content_hash` 由引擎对规范化注册内容计算（含展开后的命令）。`owner_lease` 是 plugin-management 为每个 catalog 实例生成的随机秘密能力（128 位），**不进入公开索引**；token 同样不进索引。引擎为每个 lease 分配单调 `owner_epoch`：同 source 的注册若来自更小 epoch 的 lease 则返回 `HookError::Retired`（旧 catalog 不能覆盖新代次）。索引按 `source_id` 排序；`hook_count` 为有效条目数；`generation` 与 store 共用单调计数并计入快照代次。

### D2. 契约 API

```text
PluginHookRegistrar（独立 Service 槽，仅注入 plugin-management）
acquire_plugin_owner(registrar_token) -> Result<PluginOwnerLease { lease, epoch }, HookError>
register_plugin(registrar_token, source, registrations) -> Result<PluginHookRegistration { generation, token, content_hash }, HookError>
unregister_plugin(registrar_token, source_id, token) -> Result<bool, HookError>
prune_plugin_sources(registrar_token, owner_lease, keep) -> Result<usize, HookError>
retire_plugin_owner(registrar_token, owner_lease) -> Result<usize, HookError>
plugin_hooks() -> Result<Vec<PluginHookIndexEntry>, HookError>
```

写操作全部要求 `registrar_token`：该 token 由宿主装配时随机生成，**只**注入 hook-management 与 plugin-management 两个插件的配置，不发布为 Service、不记录日志；承载它的配置类型使用只输出 `[redacted]` 的 newtype，不派生会泄露 token 的 `Serialize`/`Debug`。其他插件即使能调用公开 `CodeAgentHooksService`（只读/执行），也无法取得 registrar 能力。`PluginHookRegistrar` 是独立 Service 槽，仅 plugin-management 注入。默认实现返回 `HookError::Unavailable("plugin hook registration is unsupported")`。plugin-management 在创建 catalog 时调用 `acquire_plugin_owner(token)` 取得秘密 lease 与单调 epoch，旧 catalog 的 epoch 恒小于新 catalog。`register_plugin` 若发现同 source 当前 epoch 大于 lease epoch，或 lease 已 retired，返回 `HookError::Retired`。token 为每次注册随机生成，只返回给注册方；公共索引不返回 token/lease。`retire_plugin_owner` 标记 retired 并清理；清理失败时 lease 留在 retired 集合，引擎在所有读取/执行入口前重试 GC，并且**快照/执行无条件排除 retired lease 与更小 epoch 的来源**。契约类型 `PluginHookSource`/`PluginHookRegistration`/`PluginOwnerLease` 不派生 `Serialize`，自定义 `Debug` 只输出 plugin_id/version/scope/epoch 与 `[redacted]`；补充泄漏测试。

### D3. 专用存储分区与原子替换

受管插件钩子存放在 `ScopedStore` 专用 `plugin_entries` 分区，不进入 base/attached，`replace/replace_scope` 与通用 `register/unregister` 均不触碰。`register_plugin` 在 store 锁内按 source 原子替换（移除旧条目 + 插入新条目 + 推进共享 generation + 写入新 token），无空窗；失败不触碰旧条目。每次注册都执行替换（不做跨轮次哈希去抖，避免哈希比较漏洞）；reconcile 只在启动/配置变化/reload 时运行，代次推进可接受。引擎重建 origin：`dialect=CodeAgent, id=source_id, kind=Plugin, session_id=None, security=false, cwd=source.cwd, level=Project|User`，`content_hash` 为引擎计算值；Project/Local 的 `cwd` 必须等于 root，否则拒绝。通用 `kind=Plugin` 条目不进入受管索引/分区，`pluginName` 回退 origin.id。

### D4. 作用域匹配、优先级与 tombstone

快照合并 `plugin_entries` 时按请求 `cwd` 过滤：Global 全部参与；Project/Local 仅当 `cwd` 位于 root 之下（路径组件前缀，先统一规范化，root 本身匹配）。同一 `plugin_id` 多来源按 Local > Project > Global 选最高优先级；同优先级多 root 都覆盖 cwd 时取最长 root。零钩子来源（含加载失败 tombstone）也注册索引并参与覆盖，因此损坏的 Local 组件抑制同插件 Project/User 钩子（fail-closed）。plugin-management 只对**存在 hooks 组件**的启用安装构造来源（默认位置存在或 manifest 显式声明；显式空列表/空目录按空组件处理）；完全没有组件的安装不注册、不参与覆盖。启用解析：Project/Local 按各自项目根 layers；Global 按安装时用户层。

### D5. hooks 组件加载与安全边界

- 位置：`manifest.hooks` 缺省 `hooks/hooks.json`；声明位置按顺序加载，目录位置读取其中按名称排序的 `*.json`。默认位置缺失表示无 hooks 组件；显式声明位置缺失按 `hooks.missing_file` 处理；声明的目录没有任何 `*.json` 按空组件处理。
- 只读取每个文件的 `hooks` 成员；未知顶层键（含 `disableAllHooks`、`$schema`、描述字段）一律忽略。
- 处理器白名单：仅 `command`，且 `command` 去空白后非空，或 `shell=powershell` 且 `commandPowershell` 非空；其他处理器或空命令使整个组件按 `hooks.handler_forbidden` / `hooks.invalid_command` 跳过（不做部分加载）。
- 占位符：递归展开字符串字段中的 `${CLAUDE_PLUGIN_ROOT}`、`${CODEAGENT3_PLUGIN_ROOT}`、`${CLAUDE_PLUGIN_DATA}`、`${CODEAGENT3_PLUGIN_DATA}`（hook 加载器使用扩展变量表），单次展开；递归深度 ≤2、单字段 ≤64 KiB、总输出 ≤1 MiB，超限按 `hooks.placeholder_too_large` 跳过组件。
- 限额：单文件与组件总量均 ≤16 MiB，文件数 ≤32；超限按 `hooks.too_large` 跳过组件。
- 语义：UTF-8；空文件、`hooks: null`、缺少 `hooks` 成员、空列表或空目录视为空组件（注册零钩子来源）。**所有组件级失败**（`hooks.parse_failed`、`hooks.missing_file`、`hooks.handler_forbidden`、`hooks.invalid_command`、`hooks.too_large`、`hooks.placeholder_too_large`、`hooks.duplicate_id`）都注册零钩子 tombstone 并参与优先级覆盖（fail-closed）。
- hook id：加载时加 `plugin_id:` 前缀；同来源重复 id 按 `hooks.duplicate_id` 拒绝该组件。
- 诊断：`PluginReloaded.component_errors: Vec<PluginComponentError { plugin_id, component: "hooks", code }>` 与 `plugin detail --json` 的 `componentErrors` 暴露稳定原因码；不写入会改变 `PluginStatus` 的 `Loaded.errors`；不含原始错误串、路径、命令或文件内容；插件保持启用，其他组件照常注册。

### D6. 生命周期、所有者与并发

plugin-management 的 `reconcile()` 在 `reconciling` 锁内执行并检查 `retired`：
1. 读取 `plugin_hooks()` 索引；读取失败跳过本轮清理（不得视为空集合）。
2. 计算启用安装的来源集合 `enabled`（含存在 hooks 组件的启用安装；加载失败也算 enabled，因为插件仍启用）。
3. 仅对存在 hooks 组件的启用安装构造来源：加载失败/非法 → 注册零钩子 tombstone 并记录 component_errors；成功 → 注册实际钩子。每次都调用 `register_plugin(registrar_token, source, ...)`（原子替换，无哈希去抖）。**注册或 tombstone 失败时保留旧条目与旧 owned 记录并重试**，不视为可清理（fail-closed）。
4. 注销 `owned` 中不在 `enabled` 的来源（`unregister_plugin(registrar_token, source_id, registration_token)`，即确认禁用/卸载/升级的来源）；调用 `prune_plugin_sources(registrar_token, owner_lease, enabled)` 清理同 lease 的残留；清除 `owned` 中索引已不存在的记录。服务缺席/重启时清空 owned。
5. `retire()` 获取同一 `reconciling` 锁，调用 `retire_plugin_owner(registrar_token, owner_lease)` 按 lease 整批注销；有界重试（3 次、短退避），仍失败则记录固定错误，lease 进入 retired 集合，由引擎后续操作重试清理。apply 失败路径在首次注册前安装清理守卫。reconcile/retire 串行；retired lease 与更小 epoch 的 lease 均无法覆盖新代次注册。

hook-management 服务每次 reconcile 重新解析；服务缺席时跳过注册并清空 owned，下一次 reconcile 重建。

### D7. disableAllHooks、列表与功能/遥测投影

`disableAllHooks=true` 只过滤**受管** `plugin_entries` 与 Settings 来源；通用 `kind=Plugin` 运行时钩子保持原有语义。列表把受管条目报告为 disabled；`source=pluginHook`、`pluginName=plugin_id`；只有受管条目按索引投影 pluginName。列表可含命令文本（root-only）。

受管 Plugin 来源的**功能性结果采用穷尽白名单**：只保留协议元数据（`outcome`、`succeeded`、`hook_id`、`origin_id`、`event`、`generation`、`target_invocation_id`）与语义字段 `decision`（`Allow` 必须剥离，只允许 Deny/Ask/Defer）、`stop_loop`、`additional_context`、`system_message`、`reason`、`custom_instructions`、`context_artifact`（上下文注入所需），批级从 results 重建 `additional_contexts` 与 `blocking_errors`。**白名单之外的全部字段一律剥离**，包括 `updated_input`、`updated_tool_output`、`updated_mcp_tool_output`、`permission_updates`、`effects`、`provenance`、`worktree_path`、`environment_script`、`env_delta`、`non_blocking_error`、`diagnostics`、`watch_paths`、`terminal_sequence`、`elicitation_content` 等（受管插件不能改写输入/输出、授权、触发效果或把路径/环境带回调用方）。遥测/输出投影（`HookOutputPayload`、执行记录、遥测）使用同一白名单并进一步移除 `context_artifact` 等上下文产物；`output` 仅存在于 `HookOutputPayload`/序列化 batch，整体按白名单重建。保留字符串中的绝对路径替换为 `<path>`。补充嵌套 `HookOutputPayload.output`、Allow 剥离、批级上下文/阻断重建与功能结果的测试。

## Risks / Trade-offs

- 仅允许 command/PowerShell 处理器会使使用 http/prompt/agent/mcp_tool 的既有插件钩子失效；这是有意的安全边界，诊断码可定位。
- 受管插件不能改写工具输入/输出、授予权限或触发效果；需要这些能力的插件应使用既有运行时注册 API 并自行承担治理。
- 每轮 reconcile 原子重注册会推进 generation；reconcile 只在启动/配置变化/reload 时运行，可接受。
- 索引不持久化：启动由启用安装重建；安装记录与启用状态是既有真相源。
- 新来源首次注册或 tombstone 失败且没有旧条目时，在重试成功前存在低优先级来源回退执行的窗口；该窗口由下一次 reconcile 收敛，component_errors 可观测。

## Migration Plan

一次性合入；无数据迁移。已启用插件下次 reconcile 后生效；仅 command/PowerShell 处理器受支持。

## Open Questions

无。
