//! `tool_search_guidance` 段：按会话取工具清单，只有清单含检索/执行工具时才产出内容。

use super::*;

use agent_runtime_contracts::execution_and_scheduling::runtime::AgentIdentity;
use context_management_contracts::{ToolCatalogApi, ToolCatalogError};
use core_contracts::{ModelRef, SessionId};
use model_access_contracts::inference::ToolSchema;

/// 固定返回给定工具清单的目录服务替身。
struct FakeCatalog(Vec<ToolSchema>);

impl ToolCatalogApi for FakeCatalog {
    fn list_tools<'a>(
        &'a self,
        session_id: &'a SessionId,
        _agent: Option<&'a AgentIdentity>,
        _model: &'a ModelRef,
    ) -> context_management_contracts::BoxFuture<'a, Result<Vec<ToolSchema>, ToolCatalogError>>
    {
        let tools = if session_id.as_str() == "with-tools" {
            self.0.clone()
        } else {
            Vec::new()
        };
        Box::pin(async move { Ok(tools) })
    }
}

fn catalog(tools: Vec<ToolSchema>) -> Arc<ToolCatalogService> {
    Arc::new(ToolCatalogService {
        api: Box::new(FakeCatalog(tools)),
    })
}

fn opts(session: &str) -> PromptOpts {
    PromptOpts {
        session_id: SessionId::from(session),
        model: ModelRef {
            provider_id: Some("test".to_string()),
            model_id: "test-model".to_string(),
        },
    }
}

fn tool(name: &str) -> ToolSchema {
    ToolSchema {
        name: name.to_string(),
        description: Some(String::new()),
        input_schema: serde_json::json!({}),
        cache_control: None,
        allowed_callers: None,
        defer_loading: None,
        eager_input_streaming: None,
        strict: None,
    }
}

#[tokio::test]
async fn guidance_needs_the_catalog() {
    // 工具目录缺席时不产出段落：不虚构延迟工具能力。
    assert_eq!(render(None, &opts("with-tools")).await, "");
}

#[tokio::test]
async fn guidance_only_appears_with_the_discovery_tools() {
    let plain = catalog(vec![tool("Read"), tool("Bash")]);
    assert_eq!(render(Some(&plain), &opts("with-tools")).await, "");

    let deferred = catalog(vec![tool("Read"), tool(TOOL_SEARCH_NAME)]);
    let text = render(Some(&deferred), &opts("with-tools")).await;
    assert!(text.starts_with("# Deferred tools"));
    assert!(text.contains("`ToolSearch`"));
    assert!(text.contains("`ExecuteTool`"));
}

#[tokio::test]
async fn guidance_is_per_session() {
    // 另一个会话的工具清单为空：同一份目录下，本段必须按会话产出不同结果。
    let deferred = catalog(vec![tool(TOOL_SEARCH_NAME)]);
    assert!(
        render(Some(&deferred), &opts("with-tools"))
            .await
            .starts_with("# Deferred tools")
    );
    assert_eq!(render(Some(&deferred), &opts("other-session")).await, "");
}

#[tokio::test]
async fn execute_tool_alone_also_triggers_the_guidance() {
    // `ExecuteTool` 同样是延迟工具的一环：只出现它时也要说明如何检索。
    let execute_only = catalog(vec![tool(EXECUTE_TOOL_NAME)]);
    assert!(
        render(Some(&execute_only), &opts("with-tools"))
            .await
            .starts_with("# Deferred tools")
    );
}

#[test]
fn the_section_is_volatile_and_low_priority() {
    // 工具清单随会话与延迟策略变化：段落必须每轮重算，并排在环境信息之前。
    let section = section(None);
    assert_eq!(section.name, SECTION_NAME);
    assert!(section.cache_break);
    assert!(section.priority < 100);
}
