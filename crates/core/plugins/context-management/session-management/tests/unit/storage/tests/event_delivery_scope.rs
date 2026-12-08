//! 订阅范围校验：目录只是实例流的过滤键，显式绑定的会话才校验归属。

use super::*;
use core_contracts::sse_event::SseEventSource;

#[test]
fn directory_only_scope_is_allowed_without_registered_sessions() {
    let store = SqliteStore::open_in_memory().unwrap();
    for (directory, session) in [(Some("/new/project"), None), (None, None)] {
        assert!(
            store
                .allows_scope("local-user", directory, session)
                .unwrap()
        );
    }
}

#[test]
fn session_scope_still_requires_a_registered_local_session() {
    let store = SqliteStore::open_in_memory().unwrap();
    let now = "2026-11-22T00:00:00Z";
    assert!(
        !store
            .allows_scope("local-user", None, Some("missing"))
            .unwrap()
    );
    store
        .create_workspace("w", "local-user", "/project", "p", now)
        .unwrap();
    store
        .create_session("s", "w", "c", "2027-02-20T00:00:00Z", now)
        .unwrap();
    store
        .create_workspace("foreign", "another-user", "/outside", "p", now)
        .unwrap();
    store
        .create_session("other", "foreign", "c", "2027-02-20T00:00:00Z", now)
        .unwrap();
    assert!(
        store
            .allows_scope("local-user", Some("/project"), Some("s"))
            .unwrap()
    );
    assert!(
        !store
            .allows_scope("local-user", Some("/another-directory"), Some("s"))
            .unwrap()
    );
    assert!(
        !store
            .allows_scope("local-user", None, Some("other"))
            .unwrap()
    );
}
