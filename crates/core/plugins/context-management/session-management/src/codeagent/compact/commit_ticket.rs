//! 压缩提交前的票据核对与结果来源判定。
//!
//! 两者都是纯函数：输入是压缩结果与当前会话修订，输出是「能否提交」与「下游是否还有撤销
//! 机会」，便于单测覆盖，不依赖 Cordis 上下文。

use context_management_contracts::session::MessageRevision;
use context_management_contracts::session_management::compact::{
    CompactError, CompactResultOrigin, CompactionResult,
};

/// 核对提交票据：结果没有票据时不核对；票据目标修订与当前修订不一致时返回可诊断错误。
///
/// 位置要求：调用方在提交重试循环内、每次写入前调用。放在循环外会让重试路径绕过核对，
/// 出现「重试若干次后拿着过期摘要写成功」。
pub(crate) fn verify_commit_ticket(
    result: &CompactionResult,
    revision: &MessageRevision,
) -> Result<(), CompactError> {
    match &result.commit_ticket {
        None => Ok(()),
        Some(ticket) if ticket.target_revision == *revision => Ok(()),
        Some(_) => Err(CompactError::CommitTicketMismatch),
    }
}

/// 下游 `pre/compact` 订阅方是否还有机会撤销这次压缩。
///
/// 只对普通压缩结果成立：预备摘要由预备插件在事件链中途给出决策，给出决策即结束事件链，
/// 排在它后面的订阅方（`PreCompact` hook 的中止、自定义指令改写或自行给出结果）不会运行。
/// 主流程因此不能对预备摘要期待下游撤销，只能按「结果已锁定」处理。
pub(crate) fn downstream_can_revoke(origin: CompactResultOrigin) -> bool {
    matches!(origin, CompactResultOrigin::Engine)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact/commit_ticket.rs"]
mod tests;
