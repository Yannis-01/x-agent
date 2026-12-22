//! 问答插件装配时向权限豁免登记表登记自己的工具；退役时注销。

#[path = "support/fixture.rs"]
mod support;

use codeagent_plugin_tool_ask_user::{AskUserQuestionConfig, AskUserQuestionToolPlugin};
use cordis_plugin_sdk::{
    PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use permission_contracts::{
    ManagePermissionExemptTools, PermissionExemptRegistration, PermissionExemptToolsService,
};
use std::sync::{Arc, Mutex};
use tool_execution_contracts::{ToolName, ToolSourceId};

#[derive(Clone, Debug, PartialEq, Eq)]
enum RecordedCall {
    Register { source: String, tools: Option<Vec<String>> },
    Unregister,
}

/// 记录调用的豁免登记表。
struct Recorder(Arc<Mutex<Vec<RecordedCall>>>);

impl ManagePermissionExemptTools for Recorder {
    fn register(
        &self,
        source: ToolSourceId,
        tools: Option<Vec<ToolName>>,
    ) -> PermissionExemptRegistration {
        self.0
            .lock()
            .unwrap()
            .push(RecordedCall::Register {
                source: source.as_str().to_owned(),
                tools: tools.map(|tools| {
                    tools
                        .iter()
                        .map(|tool| tool.as_str().to_owned())
                        .collect()
                }),
            });
        PermissionExemptRegistration::new()
    }
    fn unregister(&self, _registration: &PermissionExemptRegistration) {
        self.0.lock().unwrap().push(RecordedCall::Unregister);
    }
    fn is_exempt(&self, _source: &ToolSourceId, _name: &ToolName) -> bool {
        false
    }
}

#[tokio::test]
async fn plugin_registers_its_tool_as_permission_exempt_and_unregisters_on_retire(
) -> Result<(), Box<dyn std::error::Error>> {
    let authority = Arc::new(tool_execution_contracts::ToolAuthority::new());
    let host = Arc::new(
        codeagent_plugin_tool_runtime::ToolRuntimeHost::new(
            Arc::clone(&authority),
            support::limits(),
            tokio::runtime::Handle::current(),
            support::test_recorder(),
        )
        .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    root.spawn(PreparedPlugin::prepare(
        codeagent_plugin_tool_runtime::ToolRuntimeProviderPlugin,
        host,
    )?)
    .await?;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recording = calls.clone();
    root.spawn(PreparedPlugin::prepare(
        FunctionPlugin::new("exempt-registry", move |ctx: cordis_plugin_sdk::PluginRunContext, _: Arc<()>| {
            let recording = recording.clone();
            async move {
                ctx.provide(Arc::new(PermissionExemptToolsService::new(Arc::new(
                    Recorder(recording),
                ))))
                .map(|_| ())
                .map_err(std::io::Error::other)
            }
        }),
        (),
    )?)
    .await?;
    root.get::<PermissionExemptToolsService>()?;
    let questions = root.spawn(PreparedPlugin::prepare(
        AskUserQuestionToolPlugin,
        AskUserQuestionConfig {
            tool_scope: Some(authority.root_scope()),
            origin: codeagent_plugin_tool_ask_user::QuestionOrigin {
                directory: "/work".to_owned(),
                owner_id: "alice".to_owned(),
            },
            ..Default::default()
        },
    )?)
    .await?;

    let registered = calls.lock().unwrap().clone();
    assert_eq!(
        registered,
        vec![RecordedCall::Register {
            source: codeagent_plugin_tool_ask_user::PLUGIN_ID.to_owned(),
            tools: Some(vec!["AskUserQuestion".to_owned()]),
        }]
    );

    questions.dispose().await?;
    let retired = calls.lock().unwrap().clone();
    assert_eq!(
        retired,
        vec![
            RecordedCall::Register {
                source: codeagent_plugin_tool_ask_user::PLUGIN_ID.to_owned(),
                tools: Some(vec!["AskUserQuestion".to_owned()]),
            },
            RecordedCall::Unregister,
        ]
    );
    Ok(())
}
