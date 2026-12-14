//! 等待下一次运行的限制在超时之后被丢弃。

use super::*;

#[test]
fn a_restriction_that_waited_for_too_long_is_dropped() {
    let start = Instant::now();
    assert_eq!(
        disallowed_tools_at("expired", "run-a", start),
        BTreeSet::new()
    );
    restrict("expired", Scope::NextRun, &["Bash".to_owned()]);
    // Still waiting while the run in progress continues.
    let soon = start + PENDING_LIFETIME - Duration::from_secs(1);
    assert_eq!(
        disallowed_tools_at("expired", "run-a", soon),
        BTreeSet::new()
    );
    assert_eq!(
        disallowed_tools_at("expired", "run-b", soon),
        BTreeSet::from(["Bash".to_owned()])
    );
}

#[test]
fn a_restriction_that_never_got_its_run_does_not_reach_a_later_prompt() {
    let start = Instant::now();
    restrict("never-started", Scope::NextRun, &["Bash".to_owned()]);
    // The submission did not start; much later the user sends an ordinary prompt.
    let much_later = start + PENDING_LIFETIME + Duration::from_secs(1);
    assert_eq!(
        disallowed_tools_at("never-started", "run-b", much_later),
        BTreeSet::new()
    );
}

#[test]
fn forgetting_sessions_keeps_the_ones_with_restrictions() {
    let mut sessions = BTreeMap::new();
    sessions.insert("idle".to_owned(), Session::default());
    sessions.insert(
        "busy".to_owned(),
        Session {
            current_run: None,
            restrictions: vec![Restriction {
                run_at_record: None,
                bound_to: None,
                scope: Scope::NextRun,
                tools: BTreeSet::from(["Bash".to_owned()]),
                recorded_at: Instant::now(),
            }],
        },
    );
    for index in 0..=REMEMBERED_SESSIONS {
        sessions.insert(format!("filler-{index}"), Session::default());
    }
    forget_excess_sessions(&mut sessions);
    assert!(sessions.contains_key("busy"));
    assert!(!sessions.contains_key("idle"));
    assert_eq!(sessions.len(), 1);
}
