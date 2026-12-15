use super::super::super::plugin::watch::classify_file_event;

#[test]
fn file_changed_events_follow_claude_vocabulary() {
    assert_eq!(classify_file_event(false, true), "add");
    assert_eq!(classify_file_event(true, true), "change");
    assert_eq!(classify_file_event(true, false), "unlink");
    assert_eq!(classify_file_event(false, false), "unlink");
}
