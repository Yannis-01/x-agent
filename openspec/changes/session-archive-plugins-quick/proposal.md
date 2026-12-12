## Why

会话管理设计稿（`function_spec/内核/Core-Context/会话/详细设计-内核-上下文-会话管理.md`）把会话域拆成 session / session-meta / session-meta-title / session-archive 等插件。当前代码里 `session-archive` 只是一个所有方法都报「未实现」的桩；会话标签 `tag` 没有归属插件，`session.update` 对带 `tag` 或 `time` 的请求一律按「字段不支持」拒绝；`core-openapi` 已定义 `session.statusline`（`POST /session/{sessionID}/statusline`），但没有任何插件注册这条路由。

## What Changes

- 新增 `session-meta-tag` 组件：会话标签的唯一归属，经 session-meta 读写 `tag`，校验控制字符、64 码点上限与保留字（`archived`、`all`），空值与 `null` 表示移除，并在 `pre/session-meta-change` waterfall 上拦截其他写入方的非法标签；归档通道 `set_archived` 是写入保留字 `archived` 的唯一入口。
- 开发 `session-archive` 组件：归档与取消归档走标签通道；删除按「ID 校验 → 存在性 → 标题生成落地（至多 5 s）→ 会话删除管线」编排并返回 `DeleteReport`，`DELETE /api/v{1,2}/session/{session_id}` 仍由会话插件注册、在归档组件在场时经它编排；提供按保留天数清理过期会话的函数与默认关闭的定期清理（配置 `cleanupPeriodDays` 为正整数才开启，`0` 为关闭）。
- session-meta 增加离线写入（`set_session_meta_detached` / `delete_session_meta_key_detached`）：标签、归档与用户命名对未在本进程打开的会话（服务重启后尚未加载，或已经关闭）同样生效；普通写入的活跃会话门闩不变。
- `session.update` 接入：`tag` 分发给 `session-meta-tag`（`null` 表示移除），`time.archived` 分发给 `session-archive`（有值归档、`null` 或缺省取消归档）；响应带写入后的 `tag` 与 `time.archived`。
- 新增 `session-statusline` 组件：注册 v2 的 `session.statusline`，从会话、权限、选模与计量服务组装状态简报；注册 `statusLine` 配置项（`type`、`command`、`padding`），配置了命令且 `disableAllHooks` 不为 `true` 时把简报写进标准输入执行命令并返回标准输出，未配置或未执行时按契约返回 `succeeded: false`。
- bootstrap 挂载三个组件，并补充真实回环 HTTP 的黑盒测试。

阻塞点（均以 `TODO(<组件>)` 标注在代码中，不伪装成已实现）：

- 删除报告里的 `generation` 与 `unfinished_resources` 恒为 `0` 与空：代次仲裁与超时强制推进属于目标态新增设计。
 - 状态栏命令执行前不做工作区信任判断：这个判断目前没有面向本组件的入口，命令直接执行；`disableAllHooks` 已可读取，按配置契约的说明同时停用状态栏命令。
- 状态栏简报的 `cost`、`addedDirs` 没有任何服务提供，保持缺省；`vimMode` 只有 TUI 知道，按设计取请求体的值。

## Capabilities

### New Capabilities

- `session-meta-tag`：会话标签的校验、读写、保留字门控、归档通道，以及 `session.update` 对 `tag` 与 `time.archived` 的分发。
- `session-archive`：归档、取消归档、删除编排、`DELETE` 端点与归档服务的协作、过期清理与默认关闭的定期清理。
- `session-statusline`：`session.statusline` 端点、状态简报组装、`statusLine` 配置项与状态栏命令的执行。
- `session-meta`：未在本进程打开的会话的离线元数据写入。
- `session-meta-title`：用户命名对未在本进程打开的会话同样生效。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

改动位于 `crates/core/contracts/context-management-contracts`（新增标签契约、标题契约补一个带默认实现的等待方法、session-meta 契约补两个带默认实现的离线写入方法）、`crates/core/plugins/context-management/session-management`（三个组件、session-meta 的离线写入及其测试）与 `crates/core/bootstrap`（挂载与黑盒测试）。`session.update` 的分发位于 `crates/core/plugins/session-controller`，这是用户明确要求接入的接口，改动限于 `api/session_update.rs`、会话 JSON 投影与对应的测试。不改 wire DTO 与 `core-openapi` 契约。
