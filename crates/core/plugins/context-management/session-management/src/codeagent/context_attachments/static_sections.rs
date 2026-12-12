//! 静态附件段：注册、求值与限流。

use super::*;

/// 静态段截断前的 token 占比快照：只用于观测日志，参数打包避免观测入口过长。
struct TokenShare<'a> {
    context_window: u64,
    sections: &'a StaticSections,
    dynamic: &'a [AttachmentMessage],
    static_tokens: u64,
}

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
                let attachments = provider(context).unwrap_or_else(|error| {
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = %context.session_id,
                        section = %name,
                        error = ?error,
                        "static_attachment_section_failed"
                    );
                    Vec::new()
                });
                (name, attachments)
            })
            .collect()
    }

    /// 静态段限流：静态段总 token 超过 `static_limit(context_window)` 时按注册顺序从尾部
    /// 逐段移除。token 服务缺席或计量失败时跳过限流（缺席已由 `context_window` 记过 warn，
    /// 这里不再重复），本次收集的静态段全部保留。
    pub(super) fn limit_static_sections(
        &self,
        meter: Option<&ContextTokenMeterService>,
        session_id: &SessionId,
        model: &ModelRef,
        context_window: Option<u64>,
        sections: &mut StaticSections,
        dynamic: &[AttachmentMessage],
    ) {
        if sections.is_empty() {
            return;
        }
        let Some(meter) = meter else {
            return;
        };
        let Some(context_window) = context_window else {
            Self::log_truncation_skipped(session_id, sections);
            return;
        };
        let mut static_tokens = match self.static_tokens(meter, session_id, model, sections) {
            Ok(tokens) => tokens,
            Err(error) => {
                Self::meter_unavailable(session_id, error);
                return;
            }
        };
        let limit = static_limit(context_window);
        self.log_token_share(
            meter,
            session_id,
            model,
            TokenShare {
                context_window,
                sections,
                dynamic,
                static_tokens,
            },
        );
        self.truncate_sections(
            meter,
            session_id,
            model,
            sections,
            &mut static_tokens,
            limit,
        );
    }

    fn log_truncation_skipped(session_id: &SessionId, sections: &StaticSections) {
        // 窗口未知时只跳过截断：按 50 000 保底值截断会误删本来放得下的静态段。
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %session_id,
            sections = sections.len(),
            "static_attachment_truncation_skipped"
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
                Err(error) => {
                    Self::meter_unavailable(session_id, error);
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

    /// 记录截断前各静态段与动态总量的 token 占比。这几项只用于观测，不参与限流，计量失败按缺省值记。
    /// 静态段总量在上限之内时是 debug 级的常规记录；超过上限才升为 error 级报错。
    /// 未超限且 debug 未启用时直接返回：占比要做 N+1 次计量，常规路径不再付这笔开销。
    /// 启用判定与记录使用同一个 target，按 `codeagent_context_attachments=debug` 过滤时记录照常输出。
    fn log_token_share(
        &self,
        meter: &ContextTokenMeterService,
        session_id: &SessionId,
        model: &ModelRef,
        share: TokenShare<'_>,
    ) {
        let TokenShare {
            context_window,
            sections,
            dynamic,
            static_tokens,
        } = share;
        let limit = static_limit(context_window);
        if static_tokens > limit || tracing::enabled!(target: LOG_TARGET, tracing::Level::DEBUG) {
            let tokens_of = |attachments: &[AttachmentMessage]| {
                meter
                    .api
                    .estimate_messages(&messages_of(attachments), model)
            };
            let section_tokens: Vec<_> = sections
                .iter()
                .filter_map(|(name, attachments)| {
                    tokens_of(attachments)
                        .ok()
                        .map(|tokens| (name.as_str(), tokens))
                })
                .collect();
            let dynamic_tokens = tokens_of(dynamic).unwrap_or(0);
            // 同一条记录只按是否超限区分级别，字段保持一致。
            macro_rules! token_share {
                ($level:ident) => {
                    tracing::$level!(
                        target: LOG_TARGET,
                        session_id = %session_id,
                        context_window,
                        limit,
                        static_tokens,
                        dynamic_tokens,
                        sections = ?section_tokens,
                        "attachment_token_share"
                    )
                };
            }
            if static_tokens > limit {
                token_share!(error);
            } else {
                token_share!(debug);
            }
        }
    }
}
