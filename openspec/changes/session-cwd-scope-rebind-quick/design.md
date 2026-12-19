## Context

`session-meta-cwd` 的 `cd` 在目录切换、转录迁移和 session-meta 写入后调用 `CwdScopeSwitch::switch_workspace`。当前端口返回 `()`，生产适配器在 `bind_session(B)` 失败时回绑 A 并吞掉错误，`cd` 随后发布 `cwd_change` 并返回成功。事件作用域与真实目录不一致，重试又会被同目录幂等判断跳过。

## Goals / Non-Goals

**Goals:**

- 作用域改绑失败时 `cd` 返回错误（`CwdError::Migration`），不发布 `cwd_change`。
- 改绑失败后保持原绑定，并把会话目录、转录和 session-meta 的 cwd 记录回滚到原目录（仅当本次确实写过元数据时回滚元数据），状态一致且允许重试。
- 生产适配器在绑定新工作区失败时恢复旧绑定；恢复失败也返回错误。
- 测试覆盖观察者拒绝在安装时失败、回滚与撤除拒绝后重试。

**Non-Goals:**

- 不改 `EventScopeRegistry` 契约与 `session-controller` 的 HTTP 错误映射（作用域失败按既有 `Migration` → 500 上报）。
- 不改幂等分支语义，不改 Worktree 的临时 cwd 行为。
- 不改创建 / 恢复时的作用域绑定。

## Decisions

- 端口 `CwdScopeSwitch::switch_workspace(...) -> Result<(), String>`：`Err` 表示改绑失败且实现已保持原绑定。
- `CordisScopeSwitch` 继续先 `release_session` 再同代次 `bind_session` 到新目录；新绑定失败时用记住的原 workspace 重新 `bind_session`，成功则返回原始错误，失败则返回包含恢复失败的错误并记 warn。没有作用域注册表或会话未绑定时仍返回成功（不改绑）。
- 业务层在 session-meta 写成功后、发 `cwd_change` 前调用改绑。失败路径：
  1. 记录 warn `session_cwd_scope_switch_failed`；
  2. 如本次写了 cwd 元数据，写回原目录（失败只改变返回错误并记 warn，不跳过目录/转录回滚）；
  3. 把会话目录改回原目录，再把转录迁回原目录（复用既有回滚逻辑）；
  4. 返回 `CwdError::Migration`，不调 `CwdEventSink::directory_changed`。
- 因为失败时目录回到 A，撤掉拒绝条件后重试 `cd B` 不会命中同目录幂等分支。

## Test Design

- 业务单测：`RecordingScope` 注入失败；`cd A→B` 返回 `Err(CwdError::Migration(_))`，cwd 为 A，转录依次迁到 B 再迁回 A，元数据最终为 A，事件 0 条；清除失败注入后重试成功，cwd/元数据/作用域为 B，事件 1 条。
- 插件测试 `codeagent_session_meta_cwd`：真实 `EventScopesPlugin` 上注册拒绝 B 工作区的观察者，`cd B` 返回错误、会话绑定仍在 A、cwd/转录/元数据回到 A、无事件；释放该观察者后重试 `cd B` 成功，绑定为 B、事件目录为 B。
- 既有成功/迁移失败/元数据失败/信任拒绝/幂等测试保持通过。

## Risks / Trade-offs

- 改绑失败的清理涉及目录、转录与元数据回滚；回滚自身失败时仍按既有回滚失败口径返回更具体的 `Migration` 错误并记日志。
- 没有作用域注册表或会话尚未绑定作用域时 `cd` 仍成功，行为不变。
