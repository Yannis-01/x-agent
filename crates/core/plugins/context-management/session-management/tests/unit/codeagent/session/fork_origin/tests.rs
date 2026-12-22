use super::*;

fn params(pairs: &[(&str, serde_json::Value)]) -> BTreeMap<String, serde_json::Value> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

#[test]
fn origin_round_trips_through_the_created_params() {
    let origin = ForkOrigin::new(SessionId::from("source"), ForkMode::Clone, None);
    let params = origin
        .clone()
        .into_create_params(ForkRequestParams::default());
    assert_eq!(params.get(FORK_FLAG), Some(&serde_json::json!(true)));
    assert_eq!(params.get(FORK_SOURCE), Some(&serde_json::json!("source")));
    assert_eq!(params.get(FORK_MODE), Some(&serde_json::json!("clone")));
    assert_eq!(
        params.get(FORK_PARENT_TYPE),
        Some(&serde_json::json!("fork_root"))
    );
    assert!(!params.contains_key(FORK_AGENT_ID));
    assert!(!params.contains_key(FORK_TITLE));
    assert!(!is_persistence_disabled(&params));
    assert_eq!(ForkOrigin::from_create_params(&params), Some(origin));
}

#[test]
fn agent_fork_carries_the_agent_id_the_parent_type_and_the_title() {
    let origin = ForkOrigin::new(
        SessionId::from("source"),
        ForkMode::Branch,
        Some("agent-1".to_owned()),
    );
    let params = origin.clone().into_create_params(ForkRequestParams {
        title: Some(" 分叉 "),
        disable_persistence: false,
        permission_mode: None,
    });
    assert_eq!(
        params.get(FORK_AGENT_ID),
        Some(&serde_json::json!("agent-1"))
    );
    assert_eq!(
        params.get(FORK_PARENT_TYPE),
        Some(&serde_json::json!("parent"))
    );
    assert_eq!(params.get(FORK_MODE), Some(&serde_json::json!("branch")));
    assert_eq!(params.get(FORK_TITLE), Some(&serde_json::json!("分叉")));
    assert_eq!(ForkOrigin::from_create_params(&params), Some(origin));
}

#[test]
fn blank_titles_are_not_attached() {
    let origin = ForkOrigin::new(SessionId::from("source"), ForkMode::Clone, None);
    let params = origin.into_create_params(ForkRequestParams {
        title: Some("  \t"),
        disable_persistence: false,
        permission_mode: None,
    });
    assert!(!params.contains_key(FORK_TITLE));
}

#[test]
fn an_in_memory_fork_declares_that_it_has_no_transcript() {
    let origin = ForkOrigin::new(SessionId::from("source"), ForkMode::Clone, None);
    let params = origin.into_create_params(ForkRequestParams {
        title: None,
        disable_persistence: true,
        permission_mode: None,
    });
    assert_eq!(
        params.get(DISABLE_PERSISTENCE_PARAM),
        Some(&serde_json::json!(true))
    );
    assert!(is_persistence_disabled(&params));
    // 不落盘只是新会话的属性，不影响分叉事实本身。
    assert_eq!(
        ForkOrigin::from_create_params(&params),
        Some(ForkOrigin::new(
            SessionId::from("source"),
            ForkMode::Clone,
            None
        ))
    );
    assert!(!is_persistence_disabled(&BTreeMap::new()));
}

#[test]
fn only_an_explicit_flag_with_a_source_marks_a_fork() {
    // 旧键齐全但没有 `isFork`、标记为假、来源为空：都不判成分叉。
    let unflagged = params(&[
        (FORK_SOURCE, serde_json::json!("source")),
        (FORK_MODE, serde_json::json!("clone")),
    ]);
    assert_eq!(ForkOrigin::from_create_params(&unflagged), None);
    let false_flag = params(&[
        (FORK_FLAG, serde_json::json!(false)),
        (FORK_SOURCE, serde_json::json!("source")),
    ]);
    assert_eq!(ForkOrigin::from_create_params(&false_flag), None);
    let blank_source = params(&[
        (FORK_FLAG, serde_json::json!(true)),
        (FORK_SOURCE, serde_json::json!("  ")),
    ]);
    assert_eq!(ForkOrigin::from_create_params(&blank_source), None);
    assert_eq!(ForkOrigin::from_create_params(&BTreeMap::new()), None);
}

#[test]
fn unknown_values_fall_back_without_dropping_the_fork() {
    // 内容形态无法识别按 clone；父类型缺失时按有无 agentId 推导。
    let unknown = params(&[
        (FORK_FLAG, serde_json::json!(true)),
        (FORK_SOURCE, serde_json::json!("source")),
        (FORK_MODE, serde_json::json!("future")),
    ]);
    assert_eq!(
        ForkOrigin::from_create_params(&unknown),
        Some(ForkOrigin::new(
            SessionId::from("source"),
            ForkMode::Clone,
            None
        ))
    );
    let with_agent = params(&[
        (FORK_FLAG, serde_json::json!(true)),
        (FORK_SOURCE, serde_json::json!("source")),
        (FORK_AGENT_ID, serde_json::json!("agent-1")),
    ]);
    assert_eq!(
        ForkOrigin::from_create_params(&with_agent),
        Some(ForkOrigin::new(
            SessionId::from("source"),
            ForkMode::Clone,
            Some("agent-1".to_owned())
        ))
    );
}

#[test]
fn a_fork_carries_the_inherited_permission_mode() {
    let origin = ForkOrigin::new(SessionId::from("source"), ForkMode::Clone, None);
    let params = origin.into_create_params(ForkRequestParams {
        title: None,
        disable_persistence: true,
        permission_mode: Some(" bypassPermissions "),
    });
    assert_eq!(
        params.get(FORK_PERMISSION_MODE),
        Some(&serde_json::json!("bypassPermissions"))
    );
    assert!(is_persistence_disabled(&params));

    let blank = ForkOrigin::new(SessionId::from("source"), ForkMode::Clone, None)
        .into_create_params(ForkRequestParams {
            title: None,
            disable_persistence: false,
            permission_mode: Some("  \t"),
        });
    assert!(!blank.contains_key(FORK_PERMISSION_MODE));
}
