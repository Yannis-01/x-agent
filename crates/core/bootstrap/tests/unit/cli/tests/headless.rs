use super::*;

fn request() -> HeadlessRequest {
    HeadlessRequest {
        prompt: "hello".into(),
        model: Some(("acme".into(), "llm-x".into())),
        agent: Some("reviewer".into()),
        permission_mode: Some(HeadlessPermissionMode::Plan),
        system_prompt: Some("Custom system prompt.".into()),
        allowed_tools: Some(vec!["Read".into()]),
        disallowed_tools: vec!["Bash".into()],
        additional_directories: Vec::new(),
        replay_user_messages: false,
    }
}

/// SDV for the directories of a print request.
/// # Brief
/// The additional directories are forwarded with the session creation parameters under the key the
/// HTTP request body uses; the key is absent when no directory is given.
#[test]
fn headless_forwards_additional_directories_with_the_session_parameters() {
    let session = session_params(&HeadlessRequest {
        additional_directories: vec![std::path::PathBuf::from("/tmp/extra")],
        ..request()
    });
    assert_eq!(
        session.params.get("additionalDirectories"),
        Some(&serde_json::json!([std::path::Path::new("/tmp/extra")]))
    );
    assert_eq!(
        session.params.get("permission_mode"),
        Some(&serde_json::json!("plan"))
    );
}

#[test]
fn headless_options_use_session_and_run_fields() {
    let request = request();
    let session = session_params(&request);
    assert_eq!(session.agent.as_deref(), Some("reviewer"));
    assert_eq!(session.model.as_deref(), Some("acme/llm-x"));
    assert_eq!(session.permission_mode, Some(PermissionMode::Plan));
    // 权限模式同时写进随 session/created 转交的请求参数，键名与 HTTP 请求体一致。
    assert_eq!(
        session.params.get("permission_mode"),
        Some(&serde_json::json!("plan"))
    );

    let options = agent_options(&request, "session");
    assert_eq!(options.agent_type, "reviewer");
    let model = options.presenter.model.unwrap();
    assert_eq!(model.provider, "acme");
    assert_eq!(model.model, "llm-x");
    assert_eq!(options.system_prompt, "Custom system prompt.");
    let policy = options.presenter.tool_policy.unwrap();
    assert_eq!(policy.allow, Some(vec!["Read".into()]));
    assert_eq!(policy.deny, vec!["Bash".to_owned()]);
    assert!(options.extras.is_empty());
}

/// 运行请求不再携带启动方式：一次性的 -p/--print 运行由宿主判为非交互式启动，
/// TUI、SDK、serve 等其余启动方式都是交互式。
#[test]
fn only_a_headless_run_launches_the_process_as_non_interactive() {
    assert_eq!(launch_mode(true), LaunchMode::NonInteractiveCli);
    assert_eq!(launch_mode(false), LaunchMode::Interactive);

    let submission = submission(&request(), "session".into());
    assert_eq!(submission.session_id.as_str(), "session");
    assert_eq!(submission.prompt.text, "hello");
}

/// SDV for a print request without a permission mode.
/// # Brief
/// No permission mode parameter is forwarded with the session creation parameters.
#[test]
fn headless_without_permission_mode_forwards_no_parameter() {
    let session = session_params(&HeadlessRequest {
        permission_mode: None,
        ..request()
    });
    assert!(session.params.is_empty());
}
