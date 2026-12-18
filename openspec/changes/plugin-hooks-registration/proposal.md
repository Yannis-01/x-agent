## Why

插件包可以携带 `hooks/hooks.json`，但当前没有任何代码把它加载进 hook-management：插件启用后其钩子不生效，禁用/卸载后也无从清理。hook-management 只有会话/运行时注册接口（`register(scope, registrations)`），没有按插件身份索引的能力，无法回答"某插件注册了哪些钩子"，也无法在插件禁用、升级、卸载时按来源整批清理。

## What Changes

- 在 `hook-management-contracts` 增加插件钩子来源身份 `PluginHookSource`（plugin_id + version + Global/Project/Local 范围 + cwd）、注册回执 `PluginHookRegistration { generation, token, content_hash }` 与索引项 `PluginHookIndexEntry`，并给 `CodeAgentHooks` 增加 register/unregister/prune/plugin_hooks 四个方法（默认实现返回 `Unavailable`，保持既有实现方兼容）。
- hook-management 引擎把受管插件钩子放在专用 `plugin_entries` 分区（不被 replace/通用 register 清除），维护 `source_id -> {owner_id, generation, token, count}` 索引；同一 source 每次注册为原子替换并推进共享 generation；注销必须带 owner token；prune 按 owner 清理不再需要的来源；列表把受管条目投影为 `pluginHook`/插件 id，通用 Plugin 运行时钩子语义不变。
- plugin-management 在 `reconcile()` 中加载已启用插件的 hooks 组件（与 settings 的 `hooks` 同构），展开 `${CLAUDE_PLUGIN_ROOT}`/`${CODEAGENT3_PLUGIN_ROOT}`/`${CLAUDE_PLUGIN_DATA}`/`${CODEAGENT3_PLUGIN_DATA}`，按安装范围注册为 Global/Project/Local；加载失败注册零钩子 tombstone 并记录 `component_errors`，禁用/卸载/版本变化时注销旧来源；仅允许 command/PowerShell 处理器；`disableAllHooks` 同时关闭受管插件钩子。
- 补充契约、引擎、插件管理与端到端测试；端到端用 `CODEAGENT3_PLUGIN_DIRS` 内联插件目录验证 `/api/v2/hooks` 出现 `pluginHook` 来源、禁用后消失、`disableAllHooks` 报告 disabled。

## Capabilities

### New Capabilities

- `plugin-hooks-registration`：插件携带钩子的加载、按来源索引注册与生命周期清理。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

改动位于 `crates/core/contracts/hook-management-contracts`（来源身份、索引类型、trait 方法）、`crates/core/plugins/tools-and-extensions/hook-management`（索引与注册实现）、`crates/core/plugins/tools-and-extensions/plugin-management`（hooks.json 加载与 reconcile 接线）。新增 `PluginReloaded.component_errors` 与 `plugin detail --json` 的 `componentErrors`，属向后兼容的 additive wire 变更，需同步 OpenAPI/CLI 投影；不改外部契约仓 CodeAgentContracts。
