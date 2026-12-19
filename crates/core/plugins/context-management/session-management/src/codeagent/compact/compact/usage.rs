//! 压缩候选结果的 token 记账：替换前/后计数与摘要 usage 锚点。

use context_management_contracts::ToolCatalogService;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::SessionMetaService;
use model_access_contracts::inference::ToolSchema;

use super::*;
use crate::codeagent::context_token_meter::replacement::{
    ReplacementInput, apply_replacement_accounting,
};
use crate::codeagent::session_meta_usage;

impl Compact {
    /// 按 `[start..=end]` 的替换区间给结果补三项计数，并把摘要 usage 锚点写入摘要消息 meta。
    ///
    /// 计量服务缺席时不改结果（保留既有行为，测试的假装配不受影响）；
    /// 服务在场时 `pre` 为替换前 `get_token(input_only=true)`，`post` 与 `true_post`
    /// 都取写入后（同一消息视图模拟）`get_token(input_only=true)` 的值。
    pub(super) async fn account_result(
        &self,
        session_id: &SessionId,
        old_messages: &[Message],
        start: usize,
        end: usize,
        result: &mut CompactionResult,
        model: &ModelRef,
    ) {
        let meter = match self.run.service_snapshot::<ContextTokenMeterService>() {
            Ok(meter) => meter,
            Err(_) => return,
        };
        let tools = self.tool_schemas(session_id, model).await;
        let static_usage = match self.run.service_snapshot::<SessionMetaService>() {
            Ok(meta) => session_meta_usage::read_static_usage(&meta, session_id).await,
            Err(_) => None,
        };
        let summary_output_tokens =
            (result.summary_output_tokens > 0).then_some(result.summary_output_tokens);
        let mut replacement = Vec::with_capacity(1 + result.summary_messages.len());
        replacement.push(result.boundary_marker.clone());
        replacement.extend(result.summary_messages.iter().cloned());
        let input = ReplacementInput {
            session_id,
            old_messages,
            range: (start, end),
            summary_output_tokens,
            model,
            tools: &tools,
            static_usage,
        };
        let Some(accounting) = apply_replacement_accounting(&input, &meter, &mut replacement)
        else {
            return;
        };
        result.pre_compact_token_count = accounting.pre_tokens;
        result.post_compact_token_count = accounting.post_tokens;
        result.true_post_compact_token_count = accounting.post_tokens;
        let mut messages = replacement.into_iter();
        if let Some(boundary) = messages.next() {
            result.boundary_marker = boundary;
        }
        result.summary_messages = messages.collect();
    }

    /// 会话当前模型对应的工具定义清单；目录缺席或查询失败按空清单估算。
    async fn tool_schemas(&self, session_id: &SessionId, model: &ModelRef) -> Vec<ToolSchema> {
        let catalog = match self.run.service_snapshot::<ToolCatalogService>() {
            Ok(catalog) => catalog,
            Err(_) => return Vec::new(),
        };
        catalog
            .api
            .list_tools(session_id, None, model)
            .await
            .unwrap_or_default()
    }
}
