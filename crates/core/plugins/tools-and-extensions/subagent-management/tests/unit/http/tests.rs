//! 定义到 HTTP 投影的纯函数回归。

use super::*;
use cordis_plugin_sdk::Runtime;
use subagent_management_contracts::{
    AgentConfig, AgentEffort, AgentIsolation, AgentMemory, AgentPermissionMode,
};

fn definition() -> AgentDefinition {
    AgentDefinition {
        name: "reviewer".to_owned(),
        description: "Reviews changes".to_owned(),
        source: AgentSource::User,
        path: "C:/work/.cac/agents/reviewer.md".to_owned(),
        system_prompt: "Review the change.".to_owned(),
        config: AgentConfig {
            mode: AgentMode::All,
            tools: Some(vec!["*".to_owned(), "Read".to_owned()]),
            disallowed_tools: vec!["Edit".to_owned()],
            model: Some("openai/gpt-5".to_owned()),
            effort: Some(AgentEffort::High),
            max_turns: Some(3),
            memory: Some(AgentMemory::Project),
            permission_mode: Some(AgentPermissionMode::Plan),
            skills: vec!["review".to_owned()],
            mcp_servers: vec![AgentMcpServer::Named("docs".to_owned())],
            hooks: BTreeMap::new(),
            background: false,
            isolation: Some(AgentIsolation::Worktree),
            color: Some("blue".to_owned()),
            user_invocable: true,
            initial_prompt: Some("Start here.".to_owned()),
        },
    }
}

#[test]
fn model_reference_splits_provider_and_model() {
    assert_eq!(
        model_of(Some("openai/gpt-5")),
        Some(("gpt-5".to_owned(), "openai".to_owned()))
    );
    assert_eq!(
        model_of(Some("inherit")),
        Some(("inherit".to_owned(), String::new()))
    );
    assert_eq!(model_of(None), None);
}

#[test]
fn display_path_splits_into_directory_and_file() {
    assert_eq!(
        location(&definition()),
        ("C:/work/.cac/agents".to_owned(), "reviewer.md".to_owned())
    );
    let builtin = AgentDefinition {
        path: String::new(),
        ..definition()
    };
    assert_eq!(location(&builtin), (String::new(), String::new()));
}

#[test]
fn resolved_tools_report_the_wildcard_and_drop_it_from_the_valid_list() {
    let tools = vec!["*".to_owned(), "Read".to_owned()];
    let resolved = resolved_tools(Some(&tools));
    assert!(resolved.has_wildcard);
    assert_eq!(resolved.valid_tools, vec!["Read".to_owned()]);
    assert!(resolved.invalid_tools.is_empty());

    let inherited = resolved_tools(None);
    assert!(inherited.has_wildcard);
    assert!(inherited.valid_tools.is_empty());
}

#[test]
fn list_projection_keeps_the_contract_fields() {
    let info = info(&definition());
    assert_eq!(info.name, "reviewer");
    assert_eq!(info.mode, AgentInfoMode::All);
    assert_eq!(info.source, Some(AgentInfoSource::UserSettings));
    assert_eq!(info.steps, Some(3.0));
    assert_eq!(info.color.as_deref(), Some("blue"));
    assert_eq!(info.permission_mode.as_deref(), Some("plan"));
    assert_eq!(info.memory, Some(AgentInfoMemory::Project));
    assert_eq!(
        info.tools.as_deref(),
        Some(&["*".to_owned(), "Read".to_owned()][..])
    );
    assert_eq!(info.skills.as_deref(), Some(&["review".to_owned()][..]));
    let model = info.model.expect("model is declared");
    assert_eq!(model.provider_id, "openai");
    assert_eq!(model.model_id, "gpt-5");
}

#[test]
fn detail_projection_adds_prompt_location_and_resolved_tools() {
    let detail = detail(&definition());
    assert_eq!(detail.system_prompt, "Review the change.");
    assert_eq!(detail.base_dir, "C:/work/.cac/agents");
    assert_eq!(detail.file_path, "reviewer.md");
    assert_eq!(detail.disallowed_tools, vec!["Edit".to_owned()]);
    assert_eq!(detail.effort, "high");
    assert_eq!(detail.isolation, "worktree");
    assert_eq!(detail.initial_prompt, "Start here.");
    assert_eq!(detail.mcp_servers.len(), 1);
    assert_eq!(detail.mcp_servers[0]["name"], "docs");
    assert!(detail.resolved_tools.has_wildcard);
    assert_eq!(detail.resolved_tools.valid_tools, vec!["Read".to_owned()]);
}

/// UT for compatibility source projection.
///
/// # Brief
/// - Project compatibility sources stay in the project settings group.
/// - User compatibility sources stay in the user settings group.
#[test]
fn ut_compatibility_sources_preserve_project_and_user_scope() {
    for source in [
        AgentSource::OpenCodeProject,
        AgentSource::ClaudeProject,
        AgentSource::AgentsProject,
    ] {
        assert_eq!(source_of(source), AgentInfoSource::ProjectSettings);
        assert_eq!(
            detail_source_of(source),
            AgentDetailDataSource::ProjectSettings
        );
    }
    for source in [
        AgentSource::OpenCodeUser,
        AgentSource::ClaudeUser,
        AgentSource::AgentsUser,
    ] {
        assert_eq!(source_of(source), AgentInfoSource::UserSettings);
        assert_eq!(
            detail_source_of(source),
            AgentDetailDataSource::UserSettings
        );
    }
}

#[tokio::test]
async fn a_missing_catalogue_keeps_the_unavailable_response() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let routes = AgentRoutes {
        context: runtime.context().clone(),
    };
    assert!(routes.catalog().is_none());

    let response = unavailable();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the error body");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("error body is JSON");
    // 错误按 SDK 契约的 `ApiError` 格式返回：放在 `error` 字段下，`code` 是
    // 错误类别，`message` 是说明文字。
    assert_eq!(body["error"]["code"], "service_unavailable");
    assert_eq!(
        body["error"]["message"],
        "subagent catalogue is not mounted"
    );
}
