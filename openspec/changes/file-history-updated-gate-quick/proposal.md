# 文件历史更新事件只在真正变化时发布

用户报告：会话里没有任何代码修改（纯问答、只读工具），SSE 仍持续收到 `file_history.updated`。该事件是「文件历史发生变化」的变更通知，客户端收到即回读文件列表 / diff，空发既是无效刷新，也让订阅方无法用事件判断是否真有改动。

## 现状

`file-backup` 只有两个 `FileBackupEvents::history_updated` 发布点：

- `FileBackup::record_completion`（编辑落库成功后，`file_backup.rs:518`）——真实变化；
- `FileBackup::checkpoint`（轮内检查点钩子，`file_backup.rs:1193`）——**无条件**发布，与是否改过文件无关。

检查点由 `agent-runtime/loop-stage` 的 `TurnEnd` 触发（`session-revert` → `session-history.record_checkpoint` → 分发每个 `BackupService::checkpoint`）。`engine::run_turn` 对每个已开启的轮次都发 `TurnEnd`，包括只产出文本、没有任何工具调用的轮次，因此每个轮次收口都会漏出一条空事件；长任务里一轮内多次 `TurnEnd` 就表现为连发。

## 变更

- `FileBackup::checkpoint` 回到契约允许的纯空操作：不发布事件。文件历史没有需要收敛的进程内状态，`sr`/契约（`session_history/api.rs` 的 `checkpoint` 文档）本就允许「无需保存状态的服务可直接返回成功」。
- 回退（`rollback`）成功恢复文件后补发一次事件：回退也是文件历史的变化，此前只能等下一次检查点顺带发出。
- 编辑落库处的发布保持不变。

净效果：事件与「文件历史真的变了」一一对应。

## 影响

- 无代码修改的轮次不再产生 `file_history.updated`，客户端只在编辑落库或回退成功时刷新。
- 回退后客户端能更早看到文件视图变化（不再依赖后续轮次的检查点）。
- 事件载荷、名称、SSE 映射（`bootstrap/public_events.rs` 的 `file_history_updated`）均不变。
