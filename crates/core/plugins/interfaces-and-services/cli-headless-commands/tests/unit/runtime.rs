use super::*;

fn request() -> HeadlessRequest {
    HeadlessRequest {
        execution_mode: crate::ExecutionMode::Standalone,
        sdk_url: None,
        worktree: None,
        model_address: None,
        cwd: None,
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

/// UT: Forward session-specific additional directories.
#[test]
fn ut_headless_forwards_additional_directories_with_the_session_parameters() {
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

/// UT: Session fields and execution options retain independent ownership.
#[test]
fn ut_headless_options_use_session_and_run_fields() {
    let request = request();
    let session = session_params(&request);
    assert_eq!(session.agent.as_deref(), Some("reviewer"));
    assert_eq!(session.model.as_deref(), Some("acme/llm-x"));
    assert_eq!(session.permission_mode, Some(PermissionMode::Plan));
    // The HTTP request and session event use the same permission_mode key.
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

/// UT: Submission carries the prompt and session independently of host launch mode.
#[test]
fn ut_headless_submission_keeps_session_and_prompt() {
    let submission = submission(&request(), "session".into());
    assert_eq!(submission.session_id.as_str(), "session");
    assert_eq!(submission.prompt.text, "hello");
}

/// UT: An absent permission mode does not introduce an override parameter.
#[test]
fn ut_headless_without_permission_mode_forwards_no_parameter() {
    let session = session_params(&HeadlessRequest {
        permission_mode: None,
        ..request()
    });
    assert!(session.params.is_empty());
}

/// UT: Missing identities and temporarily unavailable execution stay distinguishable.
#[test]
fn ut_agent_errors_preserve_transport_categories() {
    for error in [
        AgentError::NotFound,
        AgentError::SessionNotFound,
        AgentError::UnknownId,
    ] {
        assert_eq!(agent_error(error).kind(), io::ErrorKind::NotFound);
    }
    assert_eq!(
        agent_error(AgentError::RuntimeClosed).kind(),
        io::ErrorKind::NotConnected
    );
    assert_eq!(
        agent_error(AgentError::QueueFull).kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(
        agent_error(AgentError::InvalidInput).kind(),
        io::ErrorKind::InvalidInput
    );
    assert_eq!(
        agent_error(AgentError::AgentOptionsConflict).kind(),
        io::ErrorKind::AlreadyExists
    );
}
