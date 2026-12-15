use super::*;
use context_management_contracts::transcript::transcript::{
    ChainEntryInput, EntryInput, SessionInitEntryInput,
};

/// 最小的 init 条目：登记表只搬运它，不解释内容。
fn entry() -> EntryInput {
    EntryInput::SessionInit(SessionInitEntryInput {
        chain: ChainEntryInput {
            uuid: None,
            timestamp: "2026-01-01T00:00:00.000Z".to_owned(),
            is_sidechain: false,
            cwd: "/proj".to_owned(),
            user_type: "external".to_owned(),
            version: "0.0.0".to_owned(),
        },
        permission_mode: None,
        workspace_id: None,
        parent_session_id: None,
        parent_type: None,
    })
}

fn path(text: &str) -> PathBuf {
    PathBuf::from(text)
}

#[test]
fn defer_registers_a_pending_session_and_get_returns_a_copy() {
    let pending = PendingInits::default();
    let session = SessionId::from("s-1");
    assert!(!pending.is_pending(&session));
    pending.defer(&session, path("/proj"), None, entry());
    assert!(pending.is_pending(&session));
    assert_eq!(pending.len(), 1);
    let taken = pending
        .get(&session)
        .expect("the deferred init is readable");
    assert_eq!(taken.working_directory(), Path::new("/proj"));
    assert!(taken.parent_session_id().is_none());
    // `get` 不消费登记：物化失败时还要靠它重试。
    assert!(pending.is_pending(&session));
}

#[test]
fn defer_with_the_same_id_replaces_the_previous_location() {
    let pending = PendingInits::default();
    let session = SessionId::from("s-1");
    let parent = SessionId::from("parent");
    pending.defer(&session, path("/old"), None, entry());
    pending.defer(&session, path("/new"), Some(parent.clone()), entry());
    assert_eq!(pending.len(), 1);
    let taken = pending.get(&session).expect("still registered");
    assert_eq!(taken.working_directory(), Path::new("/new"));
    assert_eq!(taken.parent_session_id(), Some(&parent));
}

#[test]
fn forget_reports_whether_something_was_registered() {
    let pending = PendingInits::default();
    let session = SessionId::from("s-1");
    pending.defer(&session, path("/proj"), None, entry());
    assert!(pending.forget(&session));
    assert!(!pending.forget(&session));
    assert!(!pending.is_pending(&session));
    assert!(pending.is_empty());
}

#[test]
fn relocate_only_touches_pending_sessions() {
    let pending = PendingInits::default();
    let session = SessionId::from("s-1");
    // 还没登记：没有命中，不留下空登记。
    assert!(!pending.relocate(&session, Path::new("/elsewhere")));
    assert!(pending.is_empty());
    pending.defer(&session, path("/old"), None, entry());
    assert!(pending.relocate(&session, Path::new("/new")));
    assert_eq!(
        pending
            .get(&session)
            .expect("still registered")
            .working_directory(),
        Path::new("/new")
    );
}

#[test]
fn clones_share_the_same_registry() {
    let pending = PendingInits::default();
    let clone = pending.clone();
    clone.defer(&SessionId::from("s-1"), path("/proj"), None, entry());
    assert!(pending.is_pending(&SessionId::from("s-1")));
}
