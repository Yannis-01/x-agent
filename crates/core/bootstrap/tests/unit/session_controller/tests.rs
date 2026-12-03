//! SessionController 的 v2 parts 映射，以及 prompt_async/abort 两个 HTTP 端点的测试。

use super::*;
use crate::session_controller::{PromptInputError, prompt_from_parts};
use agent_runtime_contracts::execution_and_scheduling::PromptPart;
use core_wire::requests::prompt::{
    PromptAsyncRequestPartsItem, PromptAsyncRequestPartsItemAgent,
    PromptAsyncRequestPartsItemAgentType, PromptAsyncRequestPartsItemFile,
    PromptAsyncRequestPartsItemFileType, PromptAsyncRequestPartsItemSubtask,
    PromptAsyncRequestPartsItemSubtaskType, PromptAsyncRequestPartsItemText,
    PromptAsyncRequestPartsItemTextType,
};

/// 构造一个带 Controller 的测试宿主；返回的宿主必须与测试同寿命。
pub(super) async fn detached_agent_controller(
    build: impl FnOnce(
        cordis_rs::PluginRunContext,
    ) -> codeagent_plugin_agent_runtime::AgentRuntimeService,
) -> (
    cordis_rs::Runtime,
    std::sync::Arc<codeagent_plugin_agent_runtime::AgentRuntimeController>,
) {
    let (host, ctx) = crate::tests::detached_agent_context().await;
    let service = build(ctx.clone());
    let controller = std::sync::Arc::new(
        codeagent_plugin_agent_runtime::AgentRuntimeController::with_service(
            ctx,
            std::sync::Arc::new(service),
        )
        .expect("valid controller assembly"),
    );
    (host, controller)
}

/// 默认装配的调度服务，供只验证 HTTP 分流的测试使用。
pub(super) fn default_agent_service(
    ctx: cordis_rs::PluginRunContext,
) -> codeagent_plugin_agent_runtime::AgentRuntimeService {
    codeagent_plugin_agent_runtime::AgentRuntimeService::with_delegates(
        ctx,
        agent_runtime_contracts::execution_and_scheduling::RuntimeConfig::default(),
        codeagent_plugin_agent_runtime::DefaultLoopFactory::default(),
        codeagent_plugin_agent_runtime::InMemorySessionDelegate::default(),
    )
    .expect("valid default agent service")
}

#[path = "../../support/agent_model.rs"]
mod agent_model;

async fn agent_controller_with_model(
    model: impl model_access_contracts::inference::LlmRuntimeApi + 'static,
) -> (
    codeagent_plugin_plugin_framework::BuiltinRuntime,
    std::sync::Arc<codeagent_plugin_agent_runtime::AgentRuntimeController>,
) {
    use codeagent_plugin_agent_runtime::{
        AgentRuntimeController, AgentRuntimePlugin, LlmRuntimePlugin, LlmRuntimeService,
    };
    let mut host = codeagent_plugin_plugin_framework::BuiltinRuntime::new();
    let model = LlmRuntimeService(std::sync::Arc::new(model));
    host.mount_service::<_, LlmRuntimeService>(LlmRuntimePlugin::new(model), ())
        .await
        .unwrap();
    let controller = host
        .mount_service::<_, AgentRuntimeController>(AgentRuntimePlugin, ())
        .await
        .unwrap();
    (host, controller)
}

#[path = "prompt_async.rs"]
mod prompt_async;

#[path = "abort.rs"]
mod abort;

fn text(value: &str) -> PromptAsyncRequestPartsItem {
    PromptAsyncRequestPartsItem::Text(PromptAsyncRequestPartsItemText {
        field_type: PromptAsyncRequestPartsItemTextType::Text,
        text: value.into(),
    })
}

#[test]
fn prompt_from_parts_maps_text_and_joins_with_newline() {
    let prompt = prompt_from_parts(vec![text("first"), text("second")]).unwrap();
    assert_eq!(prompt.text, "first\nsecond");
    assert_eq!(
        prompt.parts,
        vec![
            PromptPart::Text {
                text: "first".into()
            },
            PromptPart::Text {
                text: "second".into()
            },
        ]
    );
}

#[test]
fn prompt_from_parts_preserves_all_part_kinds() {
    let file = PromptAsyncRequestPartsItem::File(PromptAsyncRequestPartsItemFile {
        id: Some("file-1".into()),
        field_type: PromptAsyncRequestPartsItemFileType::File,
        mime: "text/plain".into(),
        filename: Some("note.txt".into()),
        url: "file:///note.txt".into(),
        source: None,
    });
    let agent = PromptAsyncRequestPartsItem::Agent(PromptAsyncRequestPartsItemAgent {
        field_type: PromptAsyncRequestPartsItemAgentType::Agent,
        name: "helper".into(),
        prompt: Some("do it".into()),
        additional_properties: Default::default(),
    });
    let subtask = PromptAsyncRequestPartsItem::Subtask(PromptAsyncRequestPartsItemSubtask {
        field_type: PromptAsyncRequestPartsItemSubtaskType::Subtask,
        description: Some("subtask".into()),
        additional_properties: Default::default(),
    });
    let prompt = prompt_from_parts(vec![text("hello"), file, agent, subtask]).unwrap();
    assert_eq!(prompt.text, "hello");
    assert_eq!(prompt.parts.len(), 4);
    assert!(
        matches!(&prompt.parts[1], PromptPart::File { media_type, .. } if media_type == "text/plain")
    );
    assert!(matches!(&prompt.parts[2], PromptPart::Agent { name, .. } if name == "helper"));
    assert!(matches!(&prompt.parts[3], PromptPart::Subtask { .. }));
}

#[test]
fn prompt_from_parts_rejects_empty_parts_and_blank_text() {
    assert!(matches!(
        prompt_from_parts(Vec::new()).unwrap_err(),
        PromptInputError::EmptyParts
    ));
    assert!(matches!(
        prompt_from_parts(vec![text("   ")]).unwrap_err(),
        PromptInputError::EmptyText
    ));
}
