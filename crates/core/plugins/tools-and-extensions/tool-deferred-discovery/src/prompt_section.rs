//! 延迟工具检索指引段：由工具域注册，按会话取本次请求的工具清单。
//!
//! 段求值现在是异步的，因此可以直接向 `ToolCatalogService` 现查该会话的工具清单：清单里出现
//! `ToolSearch` / `ExecuteTool` 才输出两步用法，否则输出空串。会话之间工具可见性不同（权限、
//! 延迟策略、模型窗口），段落按 `PromptOpts.session_id` 取数，不会跨会话串用。

use std::sync::Arc;

use context_management_contracts::ToolCatalogService;
use context_management_contracts::context::context_prompt::ContextPromptApi;
use context_management_contracts::context::context_prompt::{PromptOpts, PromptSection};
use context_management_contracts::context::service::ContextPromptService;
use cordis_plugin_sdk::{PluginRunContext, ResourceError};

use crate::model::{EXECUTE_TOOL_NAME, TOOL_SEARCH_NAME};

/// 段名：与设计 §807 的静态段命名一致。
const SECTION_NAME: &str = "tool_search_guidance";
/// 段优先级：紧随静态前缀，先于环境信息与各域动态段。
const SECTION_PRIORITY: u32 = 10;
/// 段落正文：只在工具清单里出现了检索/执行工具时输出。
const TOOL_SEARCH_GUIDANCE: &str = concat!(
    "# Deferred tools\n",
    "- Tools that are not listed in this request are deferred from the catalog; ",
    "their schemas are not loaded to save context.\n",
    "- Use `ToolSearch` when the available tools do not cover the task. ",
    "It accepts keywords, `select:<exact-name>` to pick one tool, or `+word` to require a term, ",
    "and returns the matched tool names with their full input schemas.\n",
    "- Call a deferred tool through `ExecuteTool` with that schema. ",
    "Tools already listed here are called directly."
);

/// 诊断日志 target：本模块自己的固定值，避免与其他工具日志混在一起。
const LOG_TARGET: &str = "codeagent_tool_deferred_discovery";

/// 登记延迟工具检索指引段；提示词服务缺席或已登记过时只跳过，不影响工具注册。
pub(super) fn register(context: &PluginRunContext) -> Result<(), ResourceError> {
    let Ok(prompt) = context.service_snapshot::<ContextPromptService>() else {
        return Ok(());
    };
    let catalog = context.service_snapshot::<ToolCatalogService>().ok();
    let Ok(handle) = prompt.api.register_section(section(catalog)) else {
        agent_telemetry::event!(Warn, "tool_search_guidance_not_registered");
        tracing::warn!(
            target: LOG_TARGET,
            error_type = "section_registration_failed",
            "tool_search_guidance_not_registered"
        );
        return Ok(());
    };
    context
        .defer("tool-search-guidance-section", move || async move {
            if prompt.api.unregister_section(handle).is_err() {
                agent_telemetry::event!(Warn, "tool_search_guidance_unregister_failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    { "error.type" = "section_unregister_failed" },
                    "tool_search_guidance_unregister_failed"
                );
            }
            Ok::<(), ResourceError>(())
        })
        .map_err(ResourceError::from)?;
    Ok(())
}

/// 指引段：工具清单随会话与延迟策略变化，按易失段每轮重算。
fn section(catalog: Option<Arc<ToolCatalogService>>) -> PromptSection {
    PromptSection::from_fn(
        SECTION_NAME,
        SECTION_PRIORITY,
        true,
        move |opts: &PromptOpts| {
            let catalog = catalog.clone();
            Box::pin(async move { render(catalog.as_deref(), opts).await })
        },
    )
}

/// 段落正文：本次请求的工具清单里出现 `ToolSearch` / `ExecuteTool` 时给出两步用法，否则空串。
async fn render(catalog: Option<&ToolCatalogService>, opts: &PromptOpts) -> String {
    let Some(catalog) = catalog else {
        return String::new();
    };
    let Ok(tools) = catalog
        .api
        .list_tools(&opts.session_id, None, &opts.model)
        .await
    else {
        return String::new();
    };
    let has_deferred = tools
        .iter()
        .any(|tool| matches!(tool.name.as_str(), TOOL_SEARCH_NAME | EXECUTE_TOOL_NAME));
    if has_deferred {
        TOOL_SEARCH_GUIDANCE.to_string()
    } else {
        String::new()
    }
}

#[cfg(test)]
#[path = "../tests/unit/tools/prompt_section/tests.rs"]
mod tests;
