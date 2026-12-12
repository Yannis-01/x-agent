use crate::workspace::{WorkspaceError, WorkspaceId};

#[test]
fn identifiers_carry_an_increasing_sequence() {
    let first = WorkspaceId::from_sequence(1);
    let tenth = WorkspaceId::from_sequence(10);
    assert_eq!(first.as_str(), "ws_1");
    assert_eq!(WorkspaceId::parse("ws_10"), Some(tenth.clone()));
    assert_eq!(tenth.sequence(), 10);
    // 文本顺序与序号顺序不同：`ws_10` 排在 `ws_2` 之前。
    assert!(tenth < WorkspaceId::from_sequence(2));
}

#[test]
fn malformed_identifiers_are_rejected() {
    for value in [
        "", "ws_", "ws_0", "ws_01", "ws_-1", "ws_ 1", "ws_1x", "w_1", "1",
    ] {
        assert_eq!(WorkspaceId::parse(value), None, "{value}");
    }
    assert_eq!(
        "ws_x".parse::<WorkspaceId>(),
        Err(WorkspaceError::InvalidId)
    );
}
