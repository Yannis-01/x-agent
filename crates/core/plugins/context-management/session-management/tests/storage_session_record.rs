use codeagent_plugin_session_management::storage::SqliteStore;
use context_management_contracts::{SessionCreateCommand, SessionCreator};
use core_contracts::{CreateSession, SessionId};

fn titled_request(session_id: &str, title: &str) -> CreateSession {
    CreateSession {
        request_id: format!("request-{session_id}").into(),
        idempotency_key: format!("key-{session_id}").into(),
        workspace_id: "workspace-local".into(),
        title: title.into(),
        config_profile: "default".into(),
    }
}

#[test]
fn session_record_reads_directory_title_and_times() {
    let store = SqliteStore::open_in_memory().unwrap();
    let creator: &dyn SessionCreator = &store;
    creator
        .create_session(
            SessionCreateCommand::new(
                &SessionId::from("titled"),
                Some(&titled_request("titled", "Fix login")),
            )
            .unwrap(),
        )
        .unwrap();
    creator
        .create_session(SessionCreateCommand::new(&SessionId::from("legacy"), None).unwrap())
        .unwrap();

    let titled = store
        .session_record("titled")
        .unwrap()
        .expect("the session exists");
    assert_eq!(titled.title.as_deref(), Some("Fix login"));
    assert_eq!(titled.state, "Active");
    // 默认工作区的根目录是 `.`。
    assert_eq!(titled.directory, ".");
    // 创建时更新时间等于创建时间；两者都是 Unix 秒。
    assert_eq!(titled.updated_at, titled.created_at);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    assert!(
        (titled.created_at - now).abs() < 60.0,
        "{}",
        titled.created_at
    );

    // 旧式创建没有回执，也就没有标题。
    let legacy = store.session_record("legacy").unwrap().unwrap();
    assert_eq!(legacy.title, None);
    assert!(store.session_record("missing").unwrap().is_none());
}
