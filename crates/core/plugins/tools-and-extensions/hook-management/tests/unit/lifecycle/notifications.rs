use super::*;
#[test]
fn retired_notification_handle_cannot_recreate_session_state() {
    let notifications = Notifications::default();
    notifications.set_session_state("before", true, vec!["running".into()]);
    notifications.clear();
    for i in 0..100 {
        notifications.set_session_state(&i.to_string(), true, vec!["running".into()]);
    }
    assert!(notifications.0.lock().unwrap().sessions.is_empty());
    assert!(notifications.take_next("before").is_none());
}
