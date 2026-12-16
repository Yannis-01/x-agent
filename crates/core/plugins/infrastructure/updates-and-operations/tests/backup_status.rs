use codeagent_plugin_updates_and_operations::backup::status::{BackupEvidence, BackupPositions};

#[derive(Clone)]
struct Evidence {
    completed_at: u64,
    sequence: i64,
}

impl BackupEvidence for Evidence {
    fn completed_at(&self) -> u64 {
        self.completed_at
    }

    fn recoverable_sequence(&self, session_id: &str) -> Option<i64> {
        (session_id == "session").then_some(self.sequence)
    }
}

fn evidence(completed_at: u64, sequence: i64) -> Evidence {
    Evidence {
        completed_at,
        sequence,
    }
}

#[test]
fn full_timestamp_and_latest_recoverable_cursor_are_independent() {
    let positions = BackupPositions::default();
    positions.record(evidence(10, 2), |_| true);
    positions.record(evidence(9, 1), |_| true);
    positions.record_wal(evidence(11, 3), evidence(12, 4), |_| true);
    assert_eq!(positions.diagnostic_times(|_| true), (Some(10), Some(12)));
    let position = positions.position(|_| true);
    assert_eq!(position.recoverable_sequence("session"), Some(4));
    assert_eq!(position.recoverable_sequence("other"), None);

    positions.record_wal_base(evidence(13, 3), |_| true);
    assert_eq!(
        positions.diagnostic_times(|m| m.completed_at >= 13),
        (Some(13), None)
    );
    assert_eq!(
        positions.position(|_| true).recoverable_sequence("session"),
        Some(3)
    );
}

#[test]
fn report_hides_stale_loss_window_and_unready_primary_position() {
    let positions = BackupPositions::default();
    positions.record(evidence(10, 2), |_| true);
    positions.record_wal(evidence(11, 3), evidence(12, 4), |_| true);
    let position = positions.position(|_| true);
    let report =
        position
            .clone()
            .session_status("session", (Some(5), Some("window")), |_| true, || true);
    let json = serde_json::to_value(report).unwrap();
    assert_eq!(json["possible_event_loss_window"], "window");
    assert!(json["current_cursor"].is_string());

    let report = position.clone().session_status(
        "session",
        (Some(5), Some("window")),
        |m| m.completed_at < 12,
        || true,
    );
    let json = serde_json::to_value(report).unwrap();
    assert!(json["possible_event_loss_window"].is_null());
    assert!(json["current_cursor"].is_string());

    let report = position.session_status("session", (Some(5), Some("window")), |_| true, || false);
    let json = serde_json::to_value(report).unwrap();
    assert!(json["possible_event_loss_window"].is_null());
    assert!(json["current_cursor"].is_null());
    assert!(json["recoverable_cursor"].is_string());
}
