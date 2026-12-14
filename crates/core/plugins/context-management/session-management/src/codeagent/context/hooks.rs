//! pre/post 决策 hook：`waterfall` 分发与 `Final` 覆盖项应用。

use super::*;
use context_management_contracts::context::service::{ContextAnalyzeEvent, ContextAnalyzePayload};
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
        let extra = self.adapter_messages(
            &request.session_id,
            &request.query_source,
            self.attachment_messages(attachments),
        );
        request.messages.extend(extra);
    }

    /// `/context` 分析的四类明细 hook（`post/context/analyze`）：把当前明细作为种子派发，
    /// 订阅方按自己的数据源回填，回填结果整体替换这四类明细。
    ///
    /// 四类明细的数据源各自属于其他业务域（技能清单、MCP 工具、子代理定义、记忆文件），
    /// context 域只提供挂载点与合并口径。没有订阅方时分发返回种子，结果与派发前一致；
    /// 分发失败由 [`Self::decide`] 留痕并保留种子。
    pub(super) async fn apply_token_details_hook(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        data: &mut ContextData,
    ) {
        let payload = ContextAnalyzePayload {
            session_id: session_id.clone(),
            model: model.clone(),
            details: current_details(data),
        };
        // 终端返回它收到的载荷：订阅方的回填经 `next.run` 逐层传下来，没有订阅方时原样返回。
        match self
            .run
            .context()
            .waterfall::<ContextAnalyzeEvent, _, _>(payload, |payload| async move {
                Ok::<_, CallbackError>(payload)
            })
            .await
        {
            Ok(filled) => apply_details(data, filled.details),
            Err(error) => tracing::warn!(
                target: LOG_TARGET,
                event = ContextAnalyzeEvent::NAME,
                error = ?error,
                "context_hook_failed"
            ),
        }
    }
}

/// 组装基础口径给出的四类明细，作为 hook 的种子载荷。
fn current_details(data: &ContextData) -> TokenDetails {
    TokenDetails {
        memory_files: data.memory_files.clone(),
        mcp_tools: data.mcp_tools.clone(),
        agents: data.agents.clone(),
        skill_info: data.skill_info.clone(),
    }
}

/// 用 hook 回填的明细整体替换分析结果的四类明细；其余字段（分类项、总量、消息分项）不动。
fn apply_details(data: &mut ContextData, details: TokenDetails) {
    data.memory_files = details.memory_files;
    data.mcp_tools = details.mcp_tools;
    data.agents = details.agents;
    data.skill_info = details.skill_info;
}

fn apply_edits(prompt: &mut Vec<SystemBlock>, edits: &[SystemMessageEdit]) {
    for edit in edits {
        match edit {
            SystemMessageEdit::Append(lines) => prompt.extend_from_slice(lines),
            SystemMessageEdit::Override(lines) => *prompt = lines.clone(),
        }
    }
}
