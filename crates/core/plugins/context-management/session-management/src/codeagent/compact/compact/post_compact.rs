//! `post/compact` 的载荷构造与失败发布：候选结果已生成时发布成功载荷；引擎阶段失败或被取消时
//! 发布带失败原因的载荷，使 `pre/compact` 与 `post/compact` 在引擎阶段的任何结局下都成对。

use context_management_contracts::session::Message;
use context_management_contracts::session_management::compact::{
    CompactError, CompactResultOrigin, CompactTrigger, CompactionResult, PostCompactDecision,
    PostCompactPayload,
};
use context_management_contracts::session_management::service::compact::CompactPostCompactEvent;
use context_management_contracts::{DecisionAction, QuerySource};
use cordis_plugin_sdk::CallbackError;
use core_contracts::{ModelRef, SessionId};

use super::{Compact, CompactionScope, LOG_TARGET, boundary_message, summary_body_of};

impl Compact {
    /// 引擎阶段失败或被取消：`pre/compact` 已经发布，这里以带失败原因的 `post/compact` 收尾。
    ///
    /// 失败载荷上的决策没有可作用的对象，所以不读取；发布本身出错只记一条 warn，压缩仍以
    /// 调用方手里的原始错误结束。
    pub(super) async fn publish_post_compact_failure(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        scope: &CompactionScope<'_>,
        error: &CompactError,
    ) {
        let payload = PostCompactPayload {
            session_id: session_id.clone(),
            messages: messages.to_vec(),
            model: scope.model.clone(),
            trigger: scope.trigger,
            query_source: QuerySource("compact".to_owned()),
            candidate: failed_candidate(scope),
            summary: String::new(),
            summary_text: String::new(),
            failure: Some(error.clone()),
        };
        let decision = self
            .run
            .context()
            .waterfall::<CompactPostCompactEvent, _, _>(payload, |_payload| async move {
                Ok::<_, CallbackError>(PostCompactDecision {
                    action: DecisionAction::Final,
                    result_override: None,
                    autocontinue_enabled: false,
                })
            })
            .await;
        if let Err(publish) = decision {
            agent_telemetry::event!(
                Warn,
                "post_compact_failure_publish_failed",
                session_id = &session_id,
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                error = ?publish,
                "post_compact_failure_publish_failed"
            );
        }
    }
}

/// 候选结果已生成时的载荷：摘要正文随候选结果给出。
pub(super) fn success_payload(
    session_id: &SessionId,
    messages: Vec<Message>,
    model: ModelRef,
    trigger: CompactTrigger,
    candidate: CompactionResult,
) -> PostCompactPayload {
    let summary = candidate.raw_summary.clone();
    let summary_text = summary_body_of(&candidate);
    PostCompactPayload {
        session_id: session_id.clone(),
        messages,
        model,
        trigger,
        query_source: QuerySource("compact".to_owned()),
        candidate,
        summary,
        // 将要写入转录的摘要消息正文：`post/compact` 替换结果时以替换后的消息为准。
        summary_text,
        failure: None,
    }
}

/// 失败时的空壳候选：边界消息按请求的操作标识构造，没有摘要，计数为 0；不会被写入会话。
fn failed_candidate(scope: &CompactionScope<'_>) -> CompactionResult {
    CompactionResult {
        boundary_marker: boundary_message(scope.operation_id),
        summary_messages: Vec::new(),
        attachments: Vec::new(),
        hook_results: Vec::new(),
        replace_until: None,
        pre_compact_token_count: 0_u64,
        post_compact_token_count: 0_u64,
        true_post_compact_token_count: 0_u64,
        summary_output_tokens: 0_u64,
        trigger: scope.trigger,
        messages_summarized: 0_u32,
        direction: scope.direction,
        raw_summary: String::new(),
        // 空壳结果不会提交：没有提交票据，来源按默认的引擎路径标记。
        commit_ticket: None,
        origin: CompactResultOrigin::Engine,
    }
}
