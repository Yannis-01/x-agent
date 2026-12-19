## Context

`SessionCwdChangeEvent`（`session-management/session/cwd_change`）在 `cd` 成功后、作用域改绑之后发布；Worktree 进出也经同一事件广播目录变化。三个登记表都在进程内缓存目录，供对外 `session.updated` 或关闭 / 删除通知构造信封前取用：

| 位置 | 字段 | 使用点 |
|---|---|---|
| `plugin/codeagent/session_meta.rs` `SessionFactsIndex` | `SessionFactsEntry.directory` | `SessionMetaUpdatedEvent` 外层标签 |
| `plugin/codeagent/session/session_facts.rs` `SessionFactsCache` | `SessionEntry.cwd` | `SessionClosedEvent` / `SessionDeletedEvent` 显示标签 |
| `codeagent/context/mod.rs` `SessionPublicFactsIndex` | `SessionPublicFacts.directory` | `ContextUsageEvent` 用量增量标签 |

三者目前只在创建 / 恢复事件里登记目录；`cd` 只改会话上下文与事件作用域，不改这些登记表，因此新工作区收到的事件仍带旧目录。

## Goals / Non-Goals

**Goals:**

- 会话创建 / 恢复后发生 `cwd_change`，三个登记表的目录同步更新到事件载荷中的 `directory`。
- 未登记的会话收到 `cwd_change` 时不凭空创建事实条目。
- 更新目录不改变创建时刻、父子关系、标题等既有事实。
- 插件集成测试同时断言公开事件接收工作区与会话目录标签。

**Non-Goals:**

- 不改契约类型、事件名、HTTP 路由、`bootstrap` 与其它插件。
- 不改变 `SessionFactsIndex` 的创建 / 恢复口径与缓存保留策略。
- 不把目录标签改为异步回查；`cwd_change` 观察者使用同步观察者，在事件分发阶段立即更新。

## Decisions

- 每个登记表提供窄更新方法（只改目录字段），订阅 `SessionCwdChangeEvent` 时从统一外层取 `session_id` 与载荷 `directory`。观察者以 `Listener::observer_sync` + `ListenerOptions::global()` 注册，事件发出时同步落表，避免异步尾延迟导致紧接着的元数据写入仍读到旧目录。
- `session-meta` 的观察者在 `SessionMetaPlugin::apply` 注册，和创建 / 恢复监听同代次；`session` 的观察者在 `SessionPlugin::apply` 无条件注册（不只依赖传输适配器在 `public_events::register` 中注册），保证没有公开事件适配器时关闭 / 删除通知也带正确目录；`context` 的观察者挂在 `register_recovery` 的会话生命周期订阅组里。
- 未登记会话的更新忽略：事实仍以创建 / 恢复为登记入口，避免关闭后迟到事件重新造出条目。

## Test Design

- 单元测试：
  - `SessionFactsIndex::record_directory` 更新已登记目录并保留创建时刻 / 父子标签；未登记会话仍无标签。
  - `SessionFactsCache` 经 `observe_cwd_changes` 收到 `cwd_change` 后 `facts.directory` 与 `session_display_tags` 的目录为新值，未登记会话不新增。
  - `SessionPublicFactsIndex` 更新目录后父子事实保持，未登记会话忽略。
- 插件集成测试 `tests/plugin/session_cwd_directory_tag.rs`：
  - 挂载 `EventScopesPlugin`、测试用 `PublicEventMappingService` 记录器（按 `EventScopesService` 会话绑定解析接收工作区）、`Transcript` + `TranscriptJsonl`、`SessionMetaPlugin`、`SessionPlugin`、`SessionMetaCwdPlugin`。
  - 在 A 目录创建并落盘会话，`set_cwd` 切到 B（`trust=true`），清空记录后用 `set_session_meta` 写一条元数据。
  - 断言记录到的公开事件：`event_type` 为 `SessionMetaUpdated`、接收工作区为规范化 B、`meta.tags["session_directory"]` 为 B、反序列化载荷的 `changed_entries` 包含本次写入的字段。
- 上下文用量标签更新用插件测试或单元测试覆盖目录更新入口（若现有用量测试夹具可直接复用则在 `codeagent_context.rs` 增加断言）。

## Risks / Trade-offs

- 观察者只更新已登记条目：插件重启后尚未重放创建 / 恢复事件的会话不会因为一次 cwd_change 获得目录标签；这与旧投影的登记时序一致（会话必须先经创建 / 恢复登记）。
- `hook-management` 的 `cwd_cache` 同样未监听 `cwd_change`，但属于工具扩展域，本次未改；后续由该域按相同模式接入。
