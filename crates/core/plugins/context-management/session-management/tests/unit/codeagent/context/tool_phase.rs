use super::*;

fn ids(items: &[&str]) -> HashSet<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

#[test]
fn ut_tracks_inflight_ids_per_session_and_clears_on_end() {
    let tracker = ToolPhaseTracker::default();
    let first = SessionId::from("first");
    let second = SessionId::from("second");

    tracker.begin(&first, ids(&["call-a", "call-b"]));
    tracker.begin(&second, ids(&["call-c"]));
    assert_eq!(
        tracker.inflight(),
        ids(&["call-a", "call-b", "call-c"]),
        "子代理查询要能看到父会话的在途调用"
    );

    tracker.end(&first);
    assert_eq!(tracker.inflight(), ids(&["call-c"]));
}

#[test]
fn ut_a_new_batch_replaces_the_previous_one() {
    let tracker = ToolPhaseTracker::default();
    let session = SessionId::from("session");

    tracker.begin(&session, ids(&["old"]));
    tracker.begin(&session, ids(&["new"]));

    assert_eq!(tracker.inflight(), ids(&["new"]));
}
