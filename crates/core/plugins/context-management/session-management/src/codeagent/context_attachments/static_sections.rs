//! 静态附件段：注册、求值与限流。

use super::*;

/// 一组附件消息对应的会话消息，顺序不变；不做注入决策。
fn messages_of(attachments: &[AttachmentMessage]) -> Vec<Message> {
    attachments
        .iter()
        .cloned()
        .map(Message::Attachment)
        .collect()
}

impl ContextAttachments {
    /// 按注册顺序调用静态附件段。先取段快照再调用，避免持锁调用用户代码。
    /// 某一段求值失败时跳过这一段并记一条 warn，其余段照常求值。
    pub(super) fn static_sections(&self, context: &AttachmentContext) -> StaticSections {
        let sections: Vec<_> = Self::locked(&self.sections)
            .iter()
            .map(|(_, name, provider)| (name.clone(), Arc::clone(provider)))
            .collect();
        sections
            .into_iter()
            .map(|(name, provider)| {
                let attachments = provider(context).unwrap_or_else(|_| {
                    agent_telemetry::event!(
                        Warn,
                        "static_attachment_section_failed",
                        session_id = &context.session_id,
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = %context.session_id,
                        section = %name,
                        "error.type" = "attachment_provider",
                        "static_attachment_section_failed"
                    );
                    Vec::new()
                });
                (name, attachments)
            })
            .collect()
    }

    /// 静态段限流：静态段总 token 超过 `static_limit(context_window)` 时按注册顺序从尾部
    /// 逐段移除。窗口未知、token 服务缺席或计量失败时跳过限流，本次收集的静态段全部保留。
    /// 每次请求都会经过这里，跳过属于正常流程，不记日志；只有真的移除了静态段才留痕。
    pub(super) fn limit_static_sections(
        &self,
        meter: Option<&ContextTokenMeterService>,
        session_id: &SessionId,
        model: &ModelRef,
        context_window: Option<u64>,
        sections: &mut StaticSections,
    ) {
        if sections.is_empty() {
            return;
        }
        let Some(meter) = meter else {
            return;
        };
        let Some(context_window) = context_window else {
            return;
        };
        let mut static_tokens = match self.static_tokens(meter, session_id, model, sections) {
            Ok(tokens) => tokens,
            Err(_) => {
                Self::meter_unavailable(session_id, "token_estimate");
                return;
            }
        };
        let limit = static_limit(context_window);
        self.truncate_sections(
            meter,
            session_id,
            model,
            sections,
            &mut static_tokens,
            limit,
        );
    }

    /// 从尾部逐段移除，直到静态段总量不超过上限；计量失败时停止并保留已截断结果。
    fn truncate_sections(
        &self,
        meter: &ContextTokenMeterService,
        session_id: &SessionId,
        model: &ModelRef,
        sections: &mut StaticSections,
        static_tokens: &mut u64,
        limit: u64,
    ) {
        while *static_tokens > limit
            && let Some((name, _)) = sections.pop()
        {
            agent_telemetry::event!(
                Warn,
                "static_attachment_section_truncated",
                session_id = &session_id,
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                section = %name,
                static_tokens = *static_tokens,
                limit,
                "static_attachment_section_truncated"
            );
            match self.static_tokens(meter, session_id, model, sections) {
                Ok(tokens) => *static_tokens = tokens,
                Err(_) => {
                    Self::meter_unavailable(session_id, "token_estimate");
                    break;
                }
            }
        }
    }

    /// 静态段全部消息的总 token，一次计量：每个附件按一条附件消息计量。
    fn static_tokens(
        &self,
        meter: &ContextTokenMeterService,
        session_id: &SessionId,
        model: &ModelRef,
        sections: &StaticSections,
    ) -> Result<u64, MeterError> {
        let messages: Vec<_> = sections
            .iter()
            .flat_map(|(_, attachments)| messages_of(attachments))
            .collect();
        let _ = session_id;
        meter.api.estimate_messages(&messages, model)
    }
}
