//! 自留项：日期、上下文用量与输出用量。

use super::*;

impl ContextAttachments {
    /// 自留项（设计 §1597 的主流程成分）：在动态收集之后按会话状态产出。
    ///
    /// 已落地的三项——跨日通知（`date_change`）、当前上下文用量（`token_usage`）、
    /// 最近响应的输出用量（`output_token_usage`）；其余三项的提供方未实现，只经统一漏斗留痕。
    ///
    /// 用量类附件（`token_usage` / `output_token_usage`）每轮只注入一次：轮次开始时随本次请求
    /// 注入，用户输入提交与轮次结束不再重复注入。`token_usage` 默认关闭，只在
    /// `CODEAGENT3_ENABLE_TOKEN_USAGE_ATTACHMENT` 为真值时注入。
    pub(super) fn self_retained(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        messages: &[Message],
        phase: &AttachmentCollectPhase,
    ) -> Vec<Attachment> {
        let mut attachments = Vec::new();
        attachments.extend(self.date_change(session_id, messages));
        if let AttachmentCollectPhase::TurnStart { .. } = phase {
            let meter = self.meter(session_id);
            if token_usage_attachment_enabled() {
                attachments.extend(self.token_usage(session_id, messages, model, meter.as_deref()));
            }
            attachments.extend(self.output_token_usage(session_id, messages, meter.as_deref()));
        }
        self.log_unimplemented_self_retained(session_id, model);
        attachments
    }

    /// 解析 token 服务：缺席时记一条 debug（自留项按"无数据"处理，不伪造用量）。
    fn meter(&self, session_id: &SessionId) -> Option<Arc<ContextTokenMeterService>> {
        match self.run.service_snapshot::<ContextTokenMeterService>() {
            Ok(meter) => Some(meter),
            Err(error) => {
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "attachment_self_retained_meter_absent"
                );
                None
            }
        }
    }

    /// 跨日通知（设计 §1597 `date_change`）：按会话记录最近一次已发布的本地日期，
    /// 日期变化时发布一次；写入成功后才把日期记入 `last_dates`，写入失败下次重发。
    ///
    /// 除了进程内的日期状态，还要看会话本身：插件每代次重建时进程内状态是空的，
    /// 只靠它会让同一天的跨日通知在后续时机重复写入，因此已落在会话里的同日通知同样跳过。
    fn date_change(&self, session_id: &SessionId, messages: &[Message]) -> Option<Attachment> {
        let today = chrono::Local::now().date_naive();
        let content = format!("Today's date is now {today}.");
        let published = Self::locked(date_state())
            .get(session_id)
            .copied()
            .is_some_and(|previous| previous == today)
            || has_date_change(messages, &content);
        if published {
            return None;
        }
        Some(Attachment {
            r#type: AttachmentType::DateChange,
            content: Arc::new(content),
        })
    }

    /// 当前上下文用量（设计 §1597 `token_usage`）：经域内 context-token-meter 计量。
    fn token_usage(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        model: &ModelRef,
        meter: Option<&ContextTokenMeterService>,
    ) -> Option<Attachment> {
        let meter = meter?;
        // TODO(design): tool catalog provider not wired into this orchestration layer——
        // token_usage 暂只计消息侧，工具定义随工具目录提供方接入后计入。
        match meter
            .api
            .get_token(session_id, messages, &ToolsContext::default(), model, false)
        {
            Ok(tokens) => Some(Attachment {
                r#type: AttachmentType::TokenUsage,
                content: Arc::new(format!("Current context usage: {tokens} tokens.")),
            }),
            Err(error) => {
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "attachment_token_usage_unavailable"
                );
                None
            }
        }
    }

    /// 最近一次响应的输出用量（设计 §1597 `output_token_usage`）：只读 meter 的 usage 锚点，
    /// 无锚点（流式未完成 / 压缩边界后）时不产出附件。
    fn output_token_usage(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        meter: Option<&ContextTokenMeterService>,
    ) -> Option<Attachment> {
        let meter = meter?;
        match meter.api.get_last_api_usage(session_id, messages) {
            Ok(Some(usage)) => Some(Attachment {
                r#type: AttachmentType::OutputTokenUsage,
                content: Arc::new(format!(
                    "Last response output tokens: {}.",
                    usage.output_tokens
                )),
            }),
            Ok(None) => None,
            Err(error) => {
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "attachment_output_token_usage_unavailable"
                );
                None
            }
        }
    }

    /// 未落地的自留项统一漏斗：每次收集记一条 debug（列出缺失的提供方），不伪造任何数据。
    // TODO(design): budget_usd provider not implemented——计价表与成本累计服务未落地。
    // TODO(design): changed_files provider not implemented——文件变更追踪（session-worktree /
    // file-backup）未接入本编排层。
    // TODO(design): critical_system_reminder provider not implemented——关键系统提醒的规则源未落地。
    fn log_unimplemented_self_retained(&self, session_id: &SessionId, model: &ModelRef) {
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %session_id,
            model = ?model,
            items = "budget_usd, changed_files, critical_system_reminder",
            "attachment_self_retained_unavailable"
        );
    }
}

/// 会话里是否已有同一条跨日通知：按序列化后的附件内容比对，避免同日重复注入。
fn has_date_change(messages: &[Message], content: &str) -> bool {
    messages.iter().any(|message| {
        message.content.iter().any(|block| {
            let MessageBlock::Attachment(value) = block else {
                return false;
            };
            value.get("type").and_then(|kind| kind.as_str()) == Some("date_change")
                && value.get("content").and_then(|text| text.as_str()) == Some(content)
        })
    })
}
