## Context

`file-backup` 的文件历史是「每次编辑一行」的持久事实（SQLite `file_history.db`），进程内没有快照需要收敛；因此 `BackupService::checkpoint` 从设计上就不承担状态保存职责。契约文档（`context-management-contracts` 的 `session/session-history/api.rs`）明确允许无状态服务直接返回成功。

发布端口 `FileBackupEvents::history_updated` 的语义是「快照或跟踪状态发生变化时发布一次」（`codeagent/file_backup/events.rs`），映射到对外 SSE `file_history.updated`（`bootstrap/src/service/public_events.rs`，载荷只带会话 ID）。

触达频率：`agent-runtime` 的 `engine::run_turn` 每次轮次收口都 `emit_stage(LoopStage::TurnEnd)`；`session-revert` 的 Cordis 适配器把 `TurnEnd` 转成检查点请求，`session-history.record_checkpoint` 依次调用每个已注册 `BackupService::checkpoint`，`file-backup` 已通过 `register_backup_service` 注册。所以检查点是无状态服务的「每轮一次」回调，而不是「文件变化一次」回调。

## Goals / Non-Goals

**Goals**

- 无文件变化的轮次收口不发布 `file_history.updated`。
- 文件历史真实变化（编辑落库、回退成功）恰好发布一次。
- 不新增跨模块状态、不改事件名称 / 载荷 / SSE 映射。

**Non-Goals**

- 不改 `TurnEnd` 的触发节奏、不改 `session-revert` 的检查点编排（压缩期门控、串行化）。
- 不把「每轮多次编辑」合并成一条事件（编辑即发布是既有行为，属于真实变化）。
- 不改对外事件的总线上限 / 节流策略。

## Decisions

### 1. 检查点不再发布事件，而不是加「脏标记」门控

备选方案是给 `FileBackup` 加 per-session 脏标记：编辑落库置脏、检查点取脏并发布。这样能对「一轮内多次编辑」做合并，但代价是：编辑在落库时已经即时发布过（既有行为），脏标记只有在去掉即时发布时才有意义；而把发布全部推迟到轮次收口会让回退（HTTP 触发、不一定有后续轮次）与长轮次里的文件面板长时间不刷新。

选择：**编辑落库即发布**（保留现状），**检查点纯空操作**。语义最直接：一个变化一条事件，没有变化没有事件。

### 2. 回退成功补发一次

`rollback` 会真正改写（或删除）工作区文件，属于文件历史的变化。此前该变化没有任何直接发布点，只能靠下一次检查点顺带发出；去掉检查点发布后必须由回退自己负责，否则客户端要等下一次编辑才知道文件已被回退。

位置：文件写回 / 删除成功且记录置 `reverted` 之后、返回 `EffectRollbackReport` 之前。幂等闸门（记录已 `reverted` 直接 `skipped = 1`）不发布——那一次没有改动任何文件。

### 3. 回退按记录发布，不做整次回退的合并

`session-history` 逐条分发回退，`file-backup` 看不到整次回退的边界；为一次回退的多条记录各发一条事件是可接受的（每条都对应一次真实文件恢复），换来的实现保持无跨调用状态。

## Risks / Trade-offs

- 客户端若依赖「轮次收口必有一条 `file_history.updated`」来刷新文件面板，改为按变化发布后会少刷新；但事件语义本就是变更通知，且编辑落库时已经发布，面板在真实变化时仍然刷新。
- 回退现在会在回退过程中即时发布多次事件（每条记录一次）；事件很轻（只有会话 ID），客户端按会话回读，重复回读在回退场景可接受。

## Migration / Rollout

无迁移：不涉及存储、配置或事件契约；服务端发布行为变化即可生效。

## Verification

- `file-backup` 集成测试：检查点（无变化）不发布；编辑落库发布一次且带正确会话 ID；回退成功发布一次。
- `cargo check` / `clippy` 覆盖 `codeagent-plugin-session-management`，`openspec validate --strict` 覆盖本 change。
