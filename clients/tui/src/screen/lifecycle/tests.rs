use super::*;
use serde_json::json;

#[test]
fn an_older_activity_fact_cannot_unblock_an_archived_session() {
    let mut lifecycle = Lifecycle::default();
    assert!(lifecycle.observe("Active", 0));
    let archive = lifecycle.command(Action::Archive).unwrap();
    assert_eq!(lifecycle.command(Action::Archive).unwrap(), archive);
    assert!(lifecycle.observe("Archived", 3));
    assert!(!lifecycle.observe("Active", 2));
    assert!(!lifecycle.observe("Active", 3));
    assert!(lifecycle.command(Action::Archive).is_err());
    let restore = lifecycle.command(Action::Restore).unwrap();
    assert_eq!(restore.state_version, 3);
    assert_ne!(archive.idempotency_key, restore.idempotency_key);
    assert!(lifecycle.observe("Active", 4));
    assert!(!lifecycle.observe("Archived", 3));
    assert!(lifecycle.command(Action::Restore).is_err());
}

#[test]
fn retention_status_ignores_foreign_snapshots_and_never_carries_dates_into_isolation() {
    let mut screen = Screen::new("session".into(), Vec::<u8>::new());
    let initial = json!({"session_id":"session","state":"Active","state_version":0,
            "last_sequence":0,"retention_until_unix_seconds":1_806_537_600_i64});
    let snapshot = |value| serde_json::from_value(value).unwrap();
    screen.observe_session_snapshot(&snapshot(initial.clone()));
    let mut other = initial.clone();
    other["session_id"] = json!("another-session");
    other["retention_until_unix_seconds"] = json!(0);
    screen.observe_session_snapshot(&snapshot(other));
    screen.status().unwrap();
    let output = String::from_utf8(std::mem::take(&mut screen.output)).unwrap();
    assert!(output.contains("2027-04-01T00:00:00Z"), "{output}");
    assert!(!output.contains("1970-01-01"), "{output}");

    let mut invalid = initial.clone();
    invalid["retention_until_unix_seconds"] = json!(i64::MAX);
    screen.observe_session_snapshot(&snapshot(invalid));
    screen.status().unwrap();
    let output = String::from_utf8(std::mem::take(&mut screen.output)).unwrap();
    assert!(output.contains("会话保留截止时间未知"), "{output}");
    assert!(!output.contains("2027-04-01T00:00:00Z"), "{output}");

    screen.observe_session_snapshot(&snapshot(initial.clone()));
    let mut isolated = initial;
    isolated["state"] = json!("Recovering");
    isolated["state_version"] = json!(1);
    screen.observe_session_snapshot(&snapshot(isolated));
    screen.status().unwrap();
    let output = String::from_utf8(screen.output).unwrap();
    assert!(!output.contains("会话保留截止时间"), "{output}");
}
