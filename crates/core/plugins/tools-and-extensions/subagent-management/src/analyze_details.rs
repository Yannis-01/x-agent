//! `/context` 的 agent 明细：订阅 `post/context/analyze`，把自定义 agent 定义的 token 估算
//! 回填到 `TokenDetails.agents`。
//!
//! 明细口径归本域（子代理目录）：内置 agent 已随工具 schema 出现在 tools 分类，这里只列自定义
//! 定义（设计 AR-CAT-A04 / AR-TOOL-05 的防双计口径）。系统提示词与 `/context` 都不再反向依赖
//! 本插件取数，由本订阅方在事件上补齐。
//!
//! 计量口径复用 context-token-meter 的 `estimate_text`；该服务缺席时本轮不补明细（不伪造数值）。

use std::sync::Arc;

use context_management_contracts::context::context_token_meter::AgentTokenDetail;
use context_management_contracts::context::service::{
    ContextAnalyzeEvent, ContextAnalyzePayload, ContextTokenMeterService,
};
use cordis_plugin_sdk::{
    CallbackError, Listener, ListenerOptions, PluginRunContext, ResourceError,
};
use subagent_management_contracts::{AgentSource, SubagentCatalogService};

/// 订阅 `post/context/analyze`，用目录里的自定义 agent 定义补齐明细。
pub(super) fn mount(
    context: &PluginRunContext,
    catalog: &Arc<SubagentCatalogService>,
) -> Result<(), ResourceError> {
    let catalog = Arc::clone(catalog);
    let meter = context.service_snapshot::<ContextTokenMeterService>().ok();
    context
        .on(
            Listener::<ContextAnalyzeEvent>::mapper(move |_, payload: ContextAnalyzePayload| {
                let catalog = Arc::clone(&catalog);
                let meter = meter.clone();
                async move {
                    let details = agent_details(&catalog, meter.as_deref(), &payload);
                    let mut payload = payload;
                    payload.details.agents.extend(details);
                    Ok::<_, CallbackError>(payload)
                }
            })
            .options(ListenerOptions::global()),
        )
        .map(|_| ())
}

/// 自定义 agent 的逐条明细：名字 + 定义文本（name / description / system_prompt）的估算。
fn agent_details(
    catalog: &SubagentCatalogService,
    meter: Option<&ContextTokenMeterService>,
    payload: &ContextAnalyzePayload,
) -> Vec<AgentTokenDetail> {
    let Some(meter) = meter else {
        return Vec::new();
    };
    let Ok(definitions) = catalog.list() else {
        return Vec::new();
    };
    definitions
        .into_iter()
        .filter(|definition| !matches!(definition.source, AgentSource::Builtin))
        .filter_map(|definition| {
            let text = format!(
                "{}\n{}\n{}",
                definition.name, definition.description, definition.system_prompt
            );
            meter
                .api
                .estimate_text(&text, &payload.model)
                .ok()
                .map(|tokens| AgentTokenDetail {
                    agent_type: definition.name,
                    tokens,
                })
        })
        .collect()
}
