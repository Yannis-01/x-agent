use super::{connected, heartbeat};
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn control_frames_preserve_supplied_ids() {
    assert_eq!(connected("epoch", Some("c1")).data["id"], "c1");
    assert_eq!(heartbeat(15_000, Some("h1")).data["id"], "h1");
}

#[test]
fn control_frames_generate_emission_timestamp_ids_when_unsupplied() {
    let heartbeat_frame = heartbeat(15_000, None);
    let connected_frame = connected("epoch", None);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    for (frame, prefix) in [
        (&heartbeat_frame, "evt_heartbeat_"),
        (&connected_frame, "evt_connected_"),
    ] {
        let id = frame.data["id"].as_str().unwrap();
        let emitted_at: u64 = id
            .strip_prefix(prefix)
            .unwrap_or_else(|| panic!("id {id} carries the {prefix} prefix"))
            .parse()
            .expect("id suffix is epoch millis");
        assert!(
            emitted_at <= now && now - emitted_at < 60_000,
            "id {id} must be stamped near now {now}"
        );
    }
    assert_eq!(heartbeat_frame.data["properties"]["intervalMs"], 15000.0);
}
