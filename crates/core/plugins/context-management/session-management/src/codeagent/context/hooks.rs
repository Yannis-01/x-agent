//! pre/post 决策 hook：单次 `query_with` 分发与 `Final` 覆盖项应用。

use super::*;
use model_access_contracts::inference::{SystemBlock, ToolSchema};

impl Inner {
    /// 发布 hook 并取第一个响应的决策；无人响应返回 `None`，即默认流程。
    ///
    /// 单次 `query_with` 分发：首个满足 predicate 的响应即胜出，`None` 表示透传。
    /// 分发失败按 fail-open 告警并继续默认流程。
    pub(super) async fn decide<E: Event>(&self, payload: E::Args) -> Option<E::Output>
    where
        E::Args: Clone,
    {
        match self
            .run
            .context()
            .query_with::<E>(EventRouting::Broadcast, payload, |_| true)
            .await
        {
            Ok(decision) => decision,
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    event = E::NAME,
                    error = ?error,
                    "context_hook_failed"
                );
                None
            }
        }
    }

    /// 应用 `Final` 决策的覆盖项：改写系统提示词、覆写工具清单，并把附件追加为消息。
    pub(super) fn apply_overrides(
        &self,
        request: &mut RequestContext,
        edits: &[SystemMessageEdit],
        tools_override: Option<&[ToolSchema]>,
        attachments: &[Attachment],
    ) {
        apply_edits(&mut request.system, edits);
        if let Some(definitions) = tools_override {
            request.tools = definitions.to_vec();
        }
        request
            .messages
            .extend(super::request::adapter_messages(self.attachment_messages(attachments)));
    }
}

fn apply_edits(prompt: &mut Vec<SystemBlock>, edits: &[SystemMessageEdit]) {
    for edit in edits {
        match edit {
            SystemMessageEdit::Append(lines) => prompt.extend_from_slice(lines),
            SystemMessageEdit::Override(lines) => *prompt = lines.clone(),
        }
    }
}
