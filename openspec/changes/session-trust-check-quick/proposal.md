## Why

工作目录信任的查询能力已经存在：`workspace_management` 的 `WorkspaceService::is_trusted`（与 `GET /workspaces/trust` 同一实现）判断目录是否已受用户信任，信任范围按 Git 仓库根目录记录在 `~/.cac.json` 的 `projects[目录键].hasTrustDialogAccepted`。插件边界检查脚本明确允许任何插件依赖 `codeagent-plugin-workspace-management` 调用 Workspace 服务，因此上下文侧不需要另造查询入口或宿主适配器。

但上下文侧还没接上它，两处代码留了 `TODO`：

1. `session-meta-cwd` 的 `cd`（`TODO(trust-check)`）：任何已存在的目录都能切过去，设计 AR-CW-04 要求的「未受信任的目录必须由调用方声明 `trust=true` 才能切换」没有落实，`CwdChange::trusted` 与 `session/cwd_change` 事件里的 `trusted` 恒为 `true`；HTTP 侧早已把 `NotTrusted` 映射为 403，只是永远不会产生。
2. `session-statusline` 的状态栏命令（`TODO(session-statusline)`）：用户配置的 shell 命令不经信任判断就执行，`cd` 到别人的仓库后项目级 `.cac/settings.json` 里的 `statusLine` 也会被执行。hooks 在执行用户配置的命令前会先确认工作区受信任，状态栏缺了这一道。

两处 TODO 的解除条件都是「权限域/工作区域提供信任查询入口」，现在入口在场，把它接上即可，不需要改 `bootstrap`。

## What Changes

- `session-management` 新增插件依赖 `codeagent-plugin-workspace-management`，并新增业务端口 `codeagent::workspace_trust::DirectoryTrust`：唯一实现是把 `WorkspaceService::is_trusted` 的结论交给业务层（不重复实现查询逻辑），业务组件因此在单元测试里可以替换成替身。
- `cd`：目标目录校验之后、幂等判定与转录迁移之前查询信任。未受信任且调用方未声明 `trust=true` 时返回 `CwdError::NotTrusted`（HTTP 403，映射已在 session-controller），不 flush、不迁移、不改目录、不发事件；未受信任但声明 `trust=true` 时放行，结果与事件里的 `trusted` 如实反映信任存储的判定（仍是 `false`）。
- 状态栏命令：读取到 `statusLine` 配置之后、启动子进程之前查询会话工作目录的信任；未受信任时不执行命令，端点按「未执行」返回（`succeeded=false`、省略 `command`），并记一条 warn。
- 两个插件的 Cordis 适配入口把 `WorkspaceService` 声明为可选依赖并注入端口；它缺席（`workspace_management` 没挂载）或查询失败时按「未受信任」处理（失败关闭），装配不因此失败。
- `bootstrap` **不改**：`workspace_management` 与两个插件都由既有装配顺序挂载，可选依赖在服务晚发布时由 Cordis 重启消费方，无需手工接线。
- 同步清理两处 `TODO` 与相关文档、契约注释里「信任检查尚未接入/恒为 true」的口径。

## Capabilities

### New Capabilities

- `session-workspace-trust`：工作目录信任判断接入 `cd` 与状态栏命令执行；信任来源缺席/查询失败按未受信任处理。

### Modified Capabilities

无已发布的其他 openspec 条目。

## Impact

- 代码：`crates/core/plugins/context-management/session-management`（`codeagent/workspace_trust.rs` 新增，`codeagent/session_meta_cwd`、`codeagent/session_statusline`、两个 `plugin/codeagent/*` 适配层、`codeagent/mod.rs` 与相关 `tests/`）与 `Cargo.lock`（新增插件依赖边）。`crates/core/bootstrap` 无改动。
- 契约：只改 `context-management-contracts` 里 `session-meta-cwd` 的文档注释，传输类型与端点不变。
- 行为变化（需要联调确认）：
  - `cd` 到未受信任目录现在返回 403，除非请求体带 `trust: true`；`cd` 到已受信任目录不变。
  - 状态栏命令只在会话工作目录受信任时执行；未受信任时端点仍返回 200，但 `succeeded=false` 且不带 `command`。
  - `workspace_management` 插件不可用的部署里两个功能都按未受信任处理：`cd` 需显式 `trust=true`，状态栏命令不执行。
- 不改 `workspace_management`、权限插件、hooks 与任何 HTTP 路由。
