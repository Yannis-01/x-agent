## Why

CodeAgent 的目录型插件已经支持项目级/用户级安装与启用/禁用，但插件目录里的
`extensions/` 脚本没有接入扩展 sidecar：只有用户级 `extensions/`、项目
`.cac/extensions/` 和 `extensions.json` 里的脚本会被装载。插件作者因此无法把
扩展脚本作为插件的一部分分发，插件启用/禁用也不会反映到扩展单元。

## What Changes

- 新增“插件扩展目录服务”契约：插件管理在每次 reconcile 时把已启用插件实例
  （名称、版本、市场、范围、安装目录、项目目录）交给 sidecar 侧的实现。
- sidecar 侧维护插件扩展索引，键为
  `(插件名, 版本, 市场, 安装范围, 扩展文件相对路径)`，值为确定性的插件 ID
  与入口绝对路径。
- 插件启用时按索引注册扩展脚本；禁用、卸载、更新或 reconcile 后不再启用的
  插件，其扩展脚本被清理。
- sidecar 桥接层补齐动态注册/注销接口：允许新增入口、注册插件扩展、在单元
  未运行时只清理本地登记、按项目范围限制会话可见性。
- 保持旧的用户级/项目级扩展目录行为不变。

## Capabilities

### New Capabilities

- `plugin-extension-scripts`: 已启用插件 `extensions/` 目录下的脚本按稳定索引
  装载到扩展 sidecar，并在插件禁用、卸载或版本变化时清理。

### Modified Capabilities

- 无。

## Impact

- `crates/core/contracts/plugin-management-contracts`：新增插件扩展目录服务契约
  与数据传输对象。
- `crates/core/plugins/tools-and-extensions/plugin-management`：reconcile 时收集
  已启用插件实例并调用扩展目录服务；`PluginInstance` 补充规范化版本；retire
  时清理插件扩展；`PluginReloaded` 增加扩展失败报告。
- `crates/core/bootstrap-runtime`：只要 sidecar 运行时入口存在且开关启用就挂载
  sidecar，不再因旧扩展为空而跳过。
- `crates/compatibility/plugin-host-manager`：新增插件扩展的注册/注销、按插件
  的入口白名单、会话范围策略、cwd 记录与本地清理；事件、SDK、工具和
  `$/active` 全部按策略过滤。
- `crates/core/plugins/tools-and-extensions/ecosystem-compatibility`：实现索引、
  扫描、diff 与 sidecar 注册，发布服务；会话创建/恢复/cwd 变更写入 cwd；工具
  按会话过滤并加插件命名空间。
- 新增环境变量 `CODEAGENT_PLUGIN_EXTENSIONS`（默认启用）作为运行时回滚开关。
- 不修改 `boundary-wire` 外部协议，不修改 CodeAgentPluginHost 的加载协议；
  单元继续使用既有 `plugin/load` / `plugin/unload`。
