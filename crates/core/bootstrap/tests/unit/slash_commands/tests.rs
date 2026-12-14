//! 斜杠命令入口按请求解析当前代次的对话运行时；服务缺席时按运行时关闭处理。

use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use agent_runtime_contracts::services::AgentRuntimeService;
use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
use codeagent_plugin_session_management::codeagent::session::config::SessionConfig;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::plugin::codeagent::context::ContextPlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_prompt::ContextPromptPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use context_management_contracts::context::service::{ContextPromptService, ContextService};
use context_management_contracts::session::service::{SessionMetaService, SessionService};
use context_management_contracts::transcript::service::TranscriptService;

#[tokio::test]
async fn agent_runtime_is_absent_without_the_mounted_service() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(service::<AgentRuntimeService>(&state).is_none());
}

#[tokio::test]
async fn agent_runtime_is_resolved_through_the_lifecycle_context() {
    let data = tempfile::tempdir().unwrap();
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, TranscriptService>(Transcript::new(), ())
        .await
        .unwrap();
    runtime
        .mount_service::<_, SessionMetaService>(
            SessionMetaPlugin,
            SessionMetaConfig {
                config_home: Some(data.path().join(".cac")),
                db_path: Some(data.path().join("session_meta.db")),
            },
        )
        .await
        .unwrap();
    runtime
        .mount_service::<_, SessionService>(
            SessionPlugin,
            SessionConfig {
                config_home: data.path().join(".cac"),
                ..SessionConfig::from_env()
            },
        )
        .await
        .unwrap();
    runtime
        .mount_service::<_, ContextPromptService>(ContextPromptPlugin, ())
        .await
        .unwrap();
    runtime
        .mount_service::<_, ContextService>(ContextPlugin, ())
        .await
        .unwrap();
    runtime
        .mount_service::<_, AgentRuntimeService>(AgentRuntimePlugin, None)
        .await
        .unwrap();

    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(service::<AgentRuntimeService>(&state).is_some());
}
