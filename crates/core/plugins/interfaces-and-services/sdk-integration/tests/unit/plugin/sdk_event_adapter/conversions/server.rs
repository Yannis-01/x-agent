use super::{connected, heartbeat};

#[test]
fn control_frames_preserve_supplied_ids() {
    assert_eq!(connected("epoch", Some("c1")).data["id"], "c1");
    assert_eq!(heartbeat(15_000, Some("h1")).data["id"], "h1");
}
