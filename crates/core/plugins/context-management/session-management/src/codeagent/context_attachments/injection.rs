//! 注入决策：可见性、预算与重复抑制。

use super::*;

impl ContextAttachments {
    /// 注入决策（本插件自有策略）：可见性 / 预算 / 重复抑制，只返回可注入会话的附件消息。
    pub(super) fn decide_injection(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        attachments: Vec<AttachmentMessage>,
    ) -> Vec<AttachmentMessage> {
        if attachments.is_empty() {
            return attachments;
        }
        let (window, meter) = self.context_window(session_id, model);
        // 窗口未知时不做预算裁剪：不伪造窗口，也不因此丢掉附件。
        let budget = window.map(attachment_budget);
        let mut accepted = Vec::new();
        let mut dropped: Vec<(AttachmentMessage, DropReason)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut used = 0_u64;
        // 估算失败的附件数（连同首个类型）：逐附件不记，随汇总日志记一条。
        let mut unmetered = 0_u64;
        let mut unmetered_type: Option<String> = None;
        // 插队消息只能写入连续前缀。其余来源仍各自进行预算与去重判断。
        let mut steer_blocked = false;
        for attachment in attachments {
            let steer = attachment.subtype == attachment_subtype::STEER;
            if steer && steer_blocked {
                continue;
            }
            // 可见性：空串内容注入后不可见，直接丢弃。
            // TODO(design): visibility limit is empty content only——设计要求的可见内容判定
            // （README/代码围栏等过滤）尚无独立规则源，当前只拦空串。
            if attachment.content.as_str().is_some_and(str::is_empty) {
                steer_blocked |= steer;
                dropped.push((attachment, DropReason::Visibility));
                continue;
            }
            if !seen.insert(dedupe_key(&attachment)) {
                steer_blocked |= steer;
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
                            unmetered_type = Some(attachment.subtype.clone());
                        }
                        None
                    }
                },
                None => None,
            };
            if let (Some(budget), Some(estimate)) = (budget, estimate) {
                if used.saturating_add(estimate) > budget {
                    steer_blocked |= steer;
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
        dropped: &[(AttachmentMessage, DropReason)],
        budget: Option<u64>,
        used: u64,
        accepted: usize,
    ) {
        if dropped.is_empty() {
            return;
        }
        let mut visibility = 0_usize;
        let mut budget_drops = 0_usize;
        let mut duplicate = 0_usize;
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
        attachment_type: Option<String>,
    ) {
        let Some(attachment_type) = attachment_type.filter(|_| unmetered > 0) else {
            return;
        };
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %session_id,
            attachment_type = %attachment_type,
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

/// 附件消息去重键：提供方类型加元数据的文本表示；元数据相同的两条附件消息视为重复。
fn dedupe_key(attachment: &AttachmentMessage) -> String {
    if attachment.subtype == attachment_subtype::STEER && !attachment.head.id.0.is_empty() {
        return format!("steer-submission|{}", attachment.head.id.0);
    }
    format!("{}|{}", attachment.subtype, attachment.content)
}
