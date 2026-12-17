//! `/context` 的 skill 明细：订阅 `post/context/analyze`，把技能 frontmatter 的 token 估算
//! 回填到 `TokenDetails.skill_info`。
//!
//! 明细口径归本域（技能目录）：只列进入模型清单的技能（`On` / `NameOnly`），逐条按
//! name / description / when_to_use 估算。系统提示词与 `/context` 都不再反向依赖本插件取数，
//! 由本订阅方在事件上补齐。
//!
//! 计量口径复用 context-token-meter 的 `estimate_text`；该服务缺席时本轮不补明细（不伪造数值）。

use std::sync::Arc;

use context_management_contracts::context::context_token_meter::SkillTokenDetail;
use context_management_contracts::context::service::{
    ContextAnalyzeEvent, ContextAnalyzePayload, ContextTokenMeterService,
};
use cordis_plugin_sdk::{
    CallbackError, Listener, ListenerOptions, PluginRunContext, ResourceError,
};
use skill_command_contracts::{SkillCatalogService, SkillState, SkillSummary};

/// 订阅 `post/context/analyze`，用技能目录补齐明细。
pub(super) fn mount(
    context: &PluginRunContext,
    catalog: &Arc<SkillCatalogService>,
) -> Result<(), ResourceError> {
    let catalog = Arc::clone(catalog);
    let meter = context.service_snapshot::<ContextTokenMeterService>().ok();
    context
        .on(
            Listener::<ContextAnalyzeEvent>::mapper(move |_, payload: ContextAnalyzePayload| {
                let catalog = Arc::clone(&catalog);
                let meter = meter.clone();
                async move {
                    let details = skill_details(&catalog, meter.as_deref(), &payload);
                    let mut payload = payload;
                    payload.details.skill_info.extend(details);
                    Ok::<_, CallbackError>(payload)
                }
            })
            .options(ListenerOptions::global()),
        )
        .map(|_| ())
}

/// 模型可见技能的逐条明细：只计 `On` / `NameOnly`，`UserOnly` / `Off` 不占模型上下文。
fn skill_details(
    catalog: &SkillCatalogService,
    meter: Option<&ContextTokenMeterService>,
    payload: &ContextAnalyzePayload,
) -> Vec<SkillTokenDetail> {
    let Some(meter) = meter else {
        return Vec::new();
    };
    let Ok(skills) = catalog.list() else {
        return Vec::new();
    };
    skills
        .into_iter()
        .filter(model_visible)
        .filter_map(|skill| {
            let text = frontmatter_text(&skill);
            meter
                .api
                .estimate_text(&text, &payload.model)
                .ok()
                .map(|tokens| SkillTokenDetail {
                    name: skill.name,
                    tokens,
                })
        })
        .collect()
}

/// 技能是否出现在给模型的清单里。
fn model_visible(skill: &SkillSummary) -> bool {
    matches!(skill.state, SkillState::On | SkillState::NameOnly)
}

/// 技能 frontmatter 的计费文本：name / description / when_to_use，缺省段跳过。
fn frontmatter_text(skill: &SkillSummary) -> String {
    let mut text = format!("{}\n{}", skill.name, skill.description);
    if let Some(when_to_use) = skill.when_to_use.as_deref() {
        text.push('\n');
        text.push_str(when_to_use);
    }
    text
}
