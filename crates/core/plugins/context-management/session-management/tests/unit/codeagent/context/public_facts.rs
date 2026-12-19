//! context 插件内会话公开事实登记表的单元测试；由 `src/codeagent/context/mod.rs` 挂入。
//!
//! 登记表是 `session.updated` 用量增量信封外层标签的数据源：目录与父子关系在构造信封前
//! 取好，读侧翻译 `info` 时带出；会话关闭时清除。

use super::*;

#[test]
fn registered_facts_are_returned_until_the_session_closes() {
    let index = SessionPublicFactsIndex::default();
    let session = SessionId::from("child");
    index.register(
        &session,
        SessionPublicFacts {
            directory: "/proj".into(),
            parent_session_id: Some("parent".into()),
            parent_type: Some("parent".into()),
        },
    );
    let facts = index.get(&session).expect("registered facts are returned");
    assert_eq!(facts.directory, "/proj");
    assert_eq!(facts.parent_session_id.as_deref(), Some("parent"));
    assert_eq!(facts.parent_type.as_deref(), Some("parent"));

    index.remove(&session);
    assert!(index.get(&session).is_none());
    // 未登记过的会话没有事实：用量增量的 `info` 不带目录，客户端按不可绑定丢弃。
    assert!(index.get(&SessionId::from("unknown")).is_none());
}

#[test]
fn re_registration_keeps_the_latest_facts() {
    let index = SessionPublicFactsIndex::default();
    let session = SessionId::from("s");
    index.register(
        &session,
        SessionPublicFacts {
            directory: "/old".into(),
            ..Default::default()
        },
    );
    index.register(
        &session,
        SessionPublicFacts {
            directory: "/new".into(),
            ..Default::default()
        },
    );
    assert_eq!(
        index.get(&session).expect("facts present").directory,
        "/new"
    );
}
