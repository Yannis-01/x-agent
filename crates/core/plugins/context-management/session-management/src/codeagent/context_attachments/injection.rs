//! 注入决策：可见性、预算与重复抑制。

use super::*;

impl ContextAttachments {
    /// 注入决策（本插件自有策略）：可见性 / 预算 / 重复抑制，只返回可注入会话的附件。
    pub(super) fn decide_injection(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        attachments: Vec<Attachment>,
    ) -> Vec<Attachment> {
        if attachments.is_empty() {
            return attachments;
        }
        let (window, meter) = self.context_window(session_id, model);
        // 窗口未知时不做预算裁剪：不伪造窗口，也不因此丢掉附件。
        let budget = window.map(attachment_budget);
        let mut accepted = Vec::new();
        let mut dropped: Vec<(Attachment, DropReason)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut used = 0_u64;
        // 估算失败的附件数（连同首个类型）：逐附件不记，随汇总日志记一条。
        let mut unmetered = 0_u64;
        let mut unmetered_type: Option<AttachmentType> = None;
        for attachment in attachments {
            // 可见性：空串内容注入后不可见，直接丢弃。
            // TODO(design): visibility limit is empty content only——设计要求的可见内容判定
            // （README/代码围栏等过滤）尚无独立规则源，当前只拦空串。
            if attachment
                .content
                .downcast_ref::<String>()
                .is_some_and(String::is_empty)
            {
                dropped.push((attachment, DropReason::Visibility));
                continue;
            }
            if !seen.insert(dedupe_key(&attachment)) {
                dropped.push((attachment, DropReason::Duplicate));
                continue;
            }
            // 计量归 context-token-meter：本插件只消费估算结果。
            let estimate = match meter.as_ref() {
                Some(meter) => match meter.api.estimate_attachment(&attachment, model) {
                    Ok(estimate) => Some(estimate.tokens),
                    Err(_) => {
                        // 估算失败时该附件绕过预算直接放行，这里只累计，循环结束后汇总。
                        unmetered += 1;
                        if unmetered_type.is_none() {
                            unmetered_type = Some(attachment.r#type);
                        }
                        None
                    }
                },
                None => None,
            };
            if let (Some(budget), Some(estimate)) = (budget, estimate) {
                if used.saturating_add(estimate) > budget {
                    // 预算按单条判定：装不下的这一条丢弃，其后仍能装下的附件照常注入。
                    dropped.push((attachment, DropReason::Budget));
                    continue;
                }
                used = used.saturating_add(estimate);
            }
            accepted.push(attachment);
        }
        Self::log_injection_drops(session_id, &dropped, budget, used, accepted.len());
        Self::log_unmetered_estimate(session_id, unmetered, unmetered_type);
        accepted
    }

    /// 按丢弃原因汇总注入决策丢弃的附件数量。全部接受时不记录。
    fn log_injection_drops(
        session_id: &SessionId,
        dropped: &[(Attachment, DropReason)],
        budget: Option<u64>,
        used: u64,
        accepted: usize,
    ) {
        if dropped.is_empty() {
            return;
        }
        let mut visibility = 0usize;
        let mut budget_drops = 0usize;
        let mut duplicate = 0usize;
        for (_, reason) in dropped {
            match reason {
                DropReason::Visibility => visibility += 1,
                DropReason::Budget => budget_drops += 1,
                DropReason::Duplicate => duplicate += 1,
            }
        }
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %session_id,
            dropped = dropped.len(),
            visibility,
            budget = budget_drops,
            duplicate,
            budget_tokens = ?budget,
            used_tokens = used,
            accepted,
            "attachment_injection_dropped"
        );
    }

    /// 估算失败而绕过预算的附件数量：每次注入决策汇总一条，不逐附件记录。
    fn log_unmetered_estimate(
        session_id: &SessionId,
        unmetered: u64,
        attachment_type: Option<AttachmentType>,
    ) {
        let Some(attachment_type) = attachment_type.filter(|_| unmetered > 0) else {
            return;
        };
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %session_id,
            attachment_type = ?attachment_type,
            count = unmetered,
            error.type = "estimate_failed",
            "attachment_estimate_unavailable"
        );
    }
}

/// 附件注入预算：窗口的 20%，且不低于 50000 token。
fn attachment_budget(context_window: u64) -> u64 {
    context_window
        .saturating_mul(ATTACHMENT_BUDGET_PERCENT)
        .checked_div(100)
        .unwrap_or(0)
        .max(ATTACHMENT_BUDGET_FLOOR)
}

/// 附件去重键：字符串内容按 (类型, 内容) 去重；不透明负载没有可比对内容，
/// 只能按承载同一 `Arc` 的身份去重。
fn dedupe_key(attachment: &Attachment) -> String {
    // `AttachmentType` 未实现 `Hash`，用其序列化标签参与哈希键。
    let tag = serde_json::to_string(&attachment.r#type)
        .unwrap_or_else(|_| format!("{:?}", attachment.r#type));
    match attachment.content.downcast_ref::<String>() {
        Some(text) => format!("{tag}|text:{text}"),
        None => {
            let pointer = Arc::as_ptr(&attachment.content) as *const () as usize;
            format!("{tag}|opaque:{pointer:x}")
        }
    }
}
