## Purpose

规定插件携带钩子的加载、按来源注册/注销、生命周期清理、优先级、安全边界与投影脱敏。

## ADDED Requirements

### Requirement: Unique path-free source and private owner lease

来源键 SHALL 由插件 id、版本、范围与项目根摘要确定，不得包含绝对路径；content_hash SHALL 由引擎计算；公开索引 SHALL 不含 token 与 owner lease；注销 SHALL 仅在 token 匹配时生效；prune/retire SHALL 以秘密 owner lease 为能力凭证且绝不移除其他 lease 的来源。

#### Scenario: Index does not leak token
- **WHEN** 调用 `plugin_hooks()`
- **THEN** 返回项不含 token，且不能据此删除来源

#### Scenario: Reapply does not delete newer registration
- **WHEN** 旧代次 retire 时同源已被新代次重新注册
- **THEN** 旧代次按 token 注销失败，新注册保留

#### Scenario: Prune keeps desired sources
- **WHEN** 调用 `prune_plugin_sources(owner_lease, desired)`
- **THEN** 只移除同 owner 且不在 desired 的来源，其他 owner 的来源与 desired 中的来源全部保留

#### Scenario: Retire owner removes owned sources
- **WHEN** catalog 退役并调用 `retire_plugin_owner(owner_lease)`
- **THEN** 该 owner 的受管来源全部移除，其他 owner 不受影响

#### Scenario: Retired lease cannot register
- **WHEN** 已退役的 owner lease 再次调用 `register_plugin`
- **THEN** 返回 `HookError::Retired`，不覆盖新代次注册

#### Scenario: Older lease cannot overwrite newer registration
- **WHEN** 更早创建（epoch 更小）的 lease 注册同源
- **THEN** 返回 `HookError::Retired`，新代次注册保留

#### Scenario: Retire retry exhaustion is reclaimed
- **WHEN** retire 三次重试仍失败
- **THEN** lease 进入 retired 集合，快照/执行无条件排除其来源，下一次入口重试清理

#### Scenario: Registrar token is required
- **WHEN** 缺失或错误的 registrar token 调用写操作
- **THEN** 返回 `HookError::Denied`，不改变任何受管来源

### Requirement: Listing and identity

受管插件钩子 SHALL 出现在 `/api/v2/hooks`，`source=pluginHook`、`pluginName=插件id`；通用 Plugin 运行时钩子的 pluginName 保持 origin.id。

#### Scenario: Enabled plugin hooks appear
- **WHEN** 已启用插件包含合法 hooks 组件
- **THEN** 列表出现其钩子且 source/pluginName 正确

#### Scenario: Index query
- **WHEN** 调用 `plugin_hooks()`
- **THEN** 返回按 source_id 排序的索引项，含插件 id、版本、范围、hook_count、generation 与 content_hash，不含 token 或 owner lease

### Requirement: Scope priority, subdirectories and tombstones

Project/Local 来源 SHALL 覆盖其根目录下所有子目录；同一插件多来源按 Local > Project > Global，最长根优先；零钩子来源与加载失败 tombstone 也参与覆盖。

#### Scenario: Subdirectory session
- **WHEN** 会话 cwd 位于项目根子目录
- **THEN** 项目级插件钩子参与执行与列表

#### Scenario: Local overrides Project overrides User
- **WHEN** 三种安装同时启用
- **THEN** 项目根内执行 Local，其次 Project；根外执行 User

#### Scenario: Longest root wins
- **WHEN** 两个项目根嵌套且都覆盖 cwd
- **THEN** 只执行最具体（最长根）来源

#### Scenario: Corrupt Local suppresses lower priority
- **WHEN** Local 安装的 hooks 组件损坏
- **THEN** 同插件 Project/User 钩子在该根下不执行

#### Scenario: No hooks component does not participate
- **WHEN** 安装没有默认或显式 hooks 组件
- **THEN** 不注册来源，也不抑制同插件其他安装

### Requirement: Loading rules, limits and diagnostics

加载器 SHALL 忽略未知顶层键，仅允许非空 command 或 PowerShell-only；读取有界（16 MiB、32 文件）；空文件/`hooks:null`/缺少成员/空列表/空目录视为空组件；任一文件非法则跳过整个组件并注册 tombstone、记录稳定原因码。

#### Scenario: Extra top-level keys ignored
- **WHEN** hooks.json 含 `$schema` 或 `disableAllHooks`
- **THEN** 钩子正常加载，其他来源不受影响

#### Scenario: Forbidden handler skips whole component
- **WHEN** 任一声明文件含 `callback`/`mcp_tool`/`http`
- **THEN** 整个组件跳过并记录 `hooks.handler_forbidden`

#### Scenario: Missing explicit file or blank command
- **WHEN** 显式声明位置不存在或 command 去空白后为空
- **THEN** 组件分别按 `hooks.missing_file` / `hooks.invalid_command` 跳过并注册零钩子 tombstone

#### Scenario: PowerShell-only hook is accepted
- **WHEN** hook 仅配置 `shell=powershell` 与非空 `commandPowershell`
- **THEN** 组件正常加载

#### Scenario: Empty component registers tombstone
- **WHEN** hooks 文件为空、`hooks:null`、缺少成员、空列表或空目录
- **THEN** 注册零钩子来源并参与优先级覆盖

#### Scenario: Placeholders expand in all string fields
- **WHEN** 命令、commandPowershell、参数等字段含插件根/数据目录占位符
- **THEN** 全部展开且超限按 `hooks.placeholder_too_large` 跳过

#### Scenario: Project layer disable does not affect user-level hooks
- **WHEN** 项目层禁用某用户级安装
- **THEN** 该插件的全局钩子行为不变（显式边界），项目级安装按各自项目层处理

#### Scenario: Limits are enforced
- **WHEN** 单文件/总量超过 16 MiB 或文件数超过 32
- **THEN** 组件按 `hooks.too_large` 跳过

#### Scenario: Duplicate hook id rejected
- **WHEN** 同一来源声明重复 hook id
- **THEN** 组件按 `hooks.duplicate_id` 跳过

#### Scenario: Component error is queryable and non-fatal
- **WHEN** hooks 组件解析失败
- **THEN** `PluginReloaded.component_errors` 与 `plugin detail --json` 的 `componentErrors` 含稳定原因码，插件状态不变

### Requirement: Lifecycle cleanup and idempotent reconcile

禁用、卸载、升级、组件损坏 SHALL 清理或 tombstone 旧来源；每轮 reconcile 原子替换来源；索引丢失/服务重启时重新注册。

#### Scenario: Disable and uninstall remove hooks
- **WHEN** 插件被禁用或卸载
- **THEN** 其来源的钩子不再出现

#### Scenario: Registration failure keeps old hooks
- **WHEN** 启用来源的本轮注册或 tombstone 因服务错误失败
- **THEN** 旧来源保留并等待重试，低优先级钩子不会回退执行

#### Scenario: All component failures register tombstone
- **WHEN** hooks 组件发生 missing_file/invalid_command/handler_forbidden/too_large/parse_failed 等任一组件级失败
- **THEN** 注册零钩子 tombstone 并参与优先级覆盖

#### Scenario: Upgrade replaces old source
- **WHEN** 插件版本变化
- **THEN** 旧版本来源被清理，只保留新版本钩子

#### Scenario: Retire cleans owned sources
- **WHEN** plugin-management 退役并调用 `retire_plugin_owner(owner_lease)`
- **THEN** 该 lease 的来源被整批注销，lease 进入 retired 集合且后续注册被拒绝

#### Scenario: Index loss re-registers
- **WHEN** hook-management 重启导致索引为空
- **THEN** 下一次 reconcile 重新注册所有启用来源

#### Scenario: Service arrives late
- **WHEN** hook-management 在 plugin-management 之后挂载
- **THEN** 服务到达后的 reconcile 注册全部启用来源

#### Scenario: Concurrent reconcile is serialized
- **WHEN** 两次 reconcile 并发触发
- **THEN** 它们串行执行且来源不重复

### Requirement: disableAllHooks affects managed plugin hooks only

`disableAllHooks=true` SHALL 过滤 Settings 与受管 Plugin 来源，并在列表报告 disabled；通用 Plugin 运行时钩子保持原有语义。

#### Scenario: Global switch off
- **WHEN** `disableAllHooks: true`
- **THEN** 受管插件钩子不执行且列表报告 disabled，通用 Plugin 行为不变

### Requirement: Managed plugin results and telemetry are restricted

受管 Plugin 来源的功能结果 SHALL 采用穷尽白名单：保留协议元数据（outcome/succeeded/hook_id/origin_id/event/generation/target_invocation_id）与 decision（禁止 Allow）/stop_loop/additional_context/system_message/reason/custom_instructions/context_artifact，并从 results 重建批级 additional_contexts 与 blocking_errors；白名单之外字段（含 updated_*/permission_updates/effects/provenance/worktree_path/environment_script/env_delta/non_blocking_error/diagnostics 等）一律剥离。遥测投影使用同一白名单并进一步移除 context_artifact；HookOutputPayload.output 与序列化 batch 按白名单整体重建并替换绝对路径。

#### Scenario: Managed hook cannot rewrite input
- **WHEN** 受管插件 PreToolUse 钩子返回 `updatedInput`
- **THEN** 功能结果不含该字段，工具输入不被改写

#### Scenario: Managed hook cannot approve permission
- **WHEN** 受管插件 PermissionRequest 钩子返回 Allow
- **THEN** 功能结果不含 Allow，审批链不被短路

#### Scenario: Nested telemetry redaction
- **WHEN** 受管插件 command 钩子执行并产生结果
- **THEN** `HookOutputPayload.output` 不含 command、provenance、context_artifact、worktree_path、environment_script、env_delta、updated_*、non_blocking_error、diagnostics 等字段

#### Scenario: Source id is path-free
- **WHEN** 项目根包含盘符或分隔符
- **THEN** source_id 只含路径摘要，不含盘符、反斜杠或斜杠
