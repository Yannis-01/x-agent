//! session-history 的业务 trait 接口。

use crate::BoxFuture;
use crate::SessionId;
use crate::session::MessageId;
use crate::session::session_history::{
    CheckpointCtx, EffectRange, EffectRollbackReport, HistoryError, ReversibleEffect,
};

/// 变更服务经 SessionHistoryApi 注册。服务可在无检查点或恢复工作时返回成功。
pub trait BackupService: Send + Sync {
    /// 返回服务键：注册时的去重主键（重复注册覆盖），也是回退分发时匹配 `ReversibleEffect.service_key` 的路由键。
    /// # 返回值
    /// 静态服务键，file-backup 为 `FILE_BACKUP_SERVICE_KEY`（`"file"`）。
    fn service_key(&self) -> &'static str;

    /// 从本服务自己的持久化记录中查询回退范围内的可逆变更。
    ///
    /// `revert_effects` / `get_effects` 会把内存注册表与各服务返回的记录合并（按
    /// `message_id` + `service_key` + `payload` 去重）。文件类服务以 SQLite 为准，进程重启后
    /// 回退时仍能查到变更；无需持久化的服务返回空列表即可。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `from`：回退起点消息 ID（含）。
    /// - `to`：回退终点消息 ID（含）；`None` 表示到最新。
    /// # 返回值
    /// 范围内的可逆变更；服务不可用或记录不可读时返回 `HistoryError`，调用方按 warn 降级。
    fn effects_in_range(
        &self,
        _session_id: &SessionId,
        _from: &MessageId,
        _to: Option<&MessageId>,
    ) -> Result<Vec<ReversibleEffect>, HistoryError> {
        Ok(Vec::new())
    }

    /// 回退一条已登记的可逆变更，由 `revert_effects` 逐条分发调用；单条失败不中止其余分发。
    /// # 参数
    /// - `session_id`：变更所属的会话 ID。
    /// - `effect`：要回退的变更，`payload` 为服务自定义的回退载荷（file 类为 `{hash}@v{n}` 备份引用）。
    /// # 返回值
    /// 回退报告，含回退数、跳过数、命中的检查点原因与步骤 ID 以及 diff 统计。服务内部失败（如原文件已被外部修改、快照 I/O 失败）返回 `Service`。
    fn rollback(
        &self,
        session_id: &SessionId,
        effect: &ReversibleEffect,
    ) -> Result<EffectRollbackReport, HistoryError>;

    /// 轮内检查点钩子：保存服务当前状态（快照收敛与落盘），供后续回退与恢复使用；由 `record_checkpoint` 以同一上下文分发至全部已注册服务。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `ctx`：检查点上下文，含消息 ID、原因、标签、截断消息 ID 与步骤 ID。
    /// # 返回值
    /// 成功返回 `Ok(())`；无需保存状态的服务可直接返回成功。快照落盘等失败返回 `HistoryError`，由调用方按 warn 降级消费，不中断流程。
    fn checkpoint(&self, session_id: &SessionId, ctx: &CheckpointCtx) -> Result<(), HistoryError>;

    /// 会话恢复重建钩子：session-history 订阅 `session/state-restored` 重建 effects 注册表后分发，服务据此从落盘记录恢复自身状态（file-backup 恢复含 readHistory 的文件历史状态）。
    /// # 参数
    /// - `session_id`：被恢复的会话 ID。
    /// # 返回值
    /// 成功返回 `Ok(())`；无需恢复的服务可直接返回成功。重建失败返回 `HistoryError`，走 warn 遥测降级，不阻塞恢复主流程。
    fn restore(&self, session_id: &SessionId) -> Result<(), HistoryError>;
}

/// session-history 的业务接口，提供可逆变更的登记、回退与检查点。
pub trait SessionHistoryApi: Send + Sync {
    /// 登记可逆变更：挂到对应消息的锚点上（同一消息多条追加、不覆盖），并随转录落盘以跨重启保留。
    /// # 参数
    /// - `session_id`：定位目标会话的 effects 注册表。
    /// - `message_id`：注册锚点，变更挂到该消息上。
    /// - `effect`：可逆变更，`service_key` 指明归属服务，`payload` 为回退所需载荷。
    /// # 返回值
    /// 成功返回 `Ok(())`。落盘 I/O 失败返回 `Io`，此时内存注册表照常登记（本进程内仍可回退），调用方按 warn 降级、不阻塞编辑主流程。
    fn record_effect<'a>(
        &'a self,
        session_id: &'a SessionId,
        message_id: MessageId,
        effect: ReversibleEffect,
    ) -> BoxFuture<'a, Result<(), HistoryError>>;

    /// 注册变更服务到进程级全局注册表（契约层持注册表、实现插件 apply 时注册），同一服务键的后续注册覆盖先前注册。
    /// # 参数
    /// - `service`：实现 `BackupService` 的变更服务，提供服务键、回退、检查点与恢复钩子。
    /// # 返回值
    /// 成功返回 `Ok(())`；重复 `service_key` 覆盖先注册的服务并记 info 日志，同样返回 `Ok(())`。
    fn register_backup_service(&self, service: Box<dyn BackupService>) -> Result<(), HistoryError>;

    /// 按回退范围查询全部已登记的可逆变更，供回退编排与查询场景消费；文件视图为按 `service_key == "file"` 过滤的派生结果。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `range`：回退范围，自 `from` 起至 `to` 止；`to` 为 `None` 时覆盖到最新消息。
    /// # 返回值
    /// 区间内的可逆变更列表；为空表示范围内无可逆变更，回退编排据此跳过服务回退。失败时返回 `HistoryError`。
    fn get_effects(
        &self,
        session_id: &SessionId,
        range: EffectRange,
    ) -> Result<Vec<ReversibleEffect>, HistoryError>;

    /// 回退编排：按回退范围取出全部可逆变更，逐条按 `service_key` 分发给对应变更服务执行回退，聚合各服务报告返回；范围内无变更时不做服务回退。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `from`：回退起点消息 ID。
    /// - `to`：回退终点消息 ID；`None` 时覆盖到最新消息。
    /// # 返回值
    /// 聚合回退报告，含回退与跳过的数量、命中的检查点原因与步骤 ID 以及 diff 统计。单条变更失败（服务内部错误 `Service`、原文件被外部修改）或其服务键未注册（`UnknownService`）只记 warn 并跳过该条，不中止其余分发；其他失败返回相应 `HistoryError`。
    fn revert_effects<'a>(
        &'a self,
        session_id: &'a SessionId,
        from: MessageId,
        to: Option<MessageId>,
    ) -> BoxFuture<'a, Result<EffectRollbackReport, HistoryError>>;

    /// 泛化轮内检查点入口：记录检查点信息，并以同一上下文分发至全部已注册服务的 `checkpoint` 钩子（快照收敛由各服务自行实现）。调用方（如 session-revert 的 CheckpointManager）负责串行化、压缩期门控与截断点解析后再调用。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `message_id`：检查点所在的消息 ID。
    /// - `reason`：记录检查点的原因，如 `user_message`（压缩期间恒放行）。
    /// - `label`：检查点的展示标签；`None` 表示无标签。
    /// - `cut_message_id`：会话截断位置的消息 ID，由调用方回溯最后一条 assistant/user 消息解析；`None` 表示不截断。
    /// - `step_id`：触发检查点的步骤 ID；`None` 表示与步骤无关。
    /// # 返回值
    /// 成功返回 `Ok(())`；服务检查点钩子失败返回 `Service`，其他失败返回相应 `HistoryError`。调用方按 warn 降级消费，不中断引擎流程。
    fn record_checkpoint<'a>(
        &'a self,
        session_id: &'a SessionId,
        message_id: MessageId,
        reason: &'a str,
        label: Option<&'a str>,
        cut_message_id: Option<MessageId>,
        step_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), HistoryError>>;
}
