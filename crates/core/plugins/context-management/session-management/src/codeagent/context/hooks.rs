//! pre/post 决策 hook：`waterfall` 分发与 `Final` 覆盖项应用。

use super::*;
use cordis_plugin_sdk::CallbackError;
use model_access_contracts::inference::{SystemBlock, ToolSchema};

impl Inner {
    /// 发布决策 hook 并取链条给出的决策；分发失败返回 `None`，即默认流程。
    ///
    /// `waterfall` 分发：`around` 订阅方不调用 `next` 即以自己的决策短路，先放行则可以再改写
    /// 下游的决策；`mapper` 对载荷的改写只传给下游订阅方，要改变请求必须通过决策的覆盖项。
    /// 无人决策时取 `passthrough`：不带覆盖项的 `Final`，应用后请求不变。
    /// 分发失败按 fail-open 告警并继续默认流程。
    pub(super) async fn decide<E: Event>(
        &self,
        payload: E::Args,
        passthrough: impl Fn() -> E::Output + Send + Sync + 'static,
    ) -> Option<E::Output>
    where
        E::Args: Clone,
    {
        match self
            .run
            .context()
            .waterfall::<E, _, _>(payload, move |_| {
                let decision = passthrough();
                async move { Ok::<_, CallbackError>(decision) }
            })
            .await
        {
            Ok(decision) => Some(decision),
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
        attachments: &[AttachmentMessage],
    ) {
        apply_edits(&mut request.system, edits);
        if let Some(definitions) = tools_override {
            request.tools = definitions.to_vec();
        }
        let extra =
            self.adapter_messages(&request.session_id, self.attachment_messages(attachments));
        request.messages.extend(extra);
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
