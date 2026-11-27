use super::*;

#[test]
fn counts_only_occupied_and_waiting_queue_states_and_reads_pages_in_maintenance() {
    let store = SqliteStore::open_in_memory().unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "local-user", "resources/storage", "c", now)
        .unwrap();
    store
        .create_session("s", "w", "c", "2027-02-20T00:00:00Z", now)
        .unwrap();
    store
        .with_connection(|connection| {
            // 覆盖当前等待状态、旧版等待状态及不会占用槽位的终态。
            for (sequence, state) in [
                "Running",
                "Queued",
                "Admitted",
                "Cancelled",
                "Completed",
                "Failed",
            ]
            .into_iter()
            .enumerate()
            {
                let sequence = (sequence + 1) as i64;
                connection.execute(
                "INSERT INTO queue_entries(queue_entry_id, session_id, request_id, idempotency_key,
                 queue_sequence, input_reference, state, admitted_at)
                 VALUES (?1, 's', ?1, ?1, ?2, 'fixture-reference', ?3, ?4)",
                rusqlite::params![sequence.to_string(), sequence, state, now],
            )?;
            }
            Ok(())
        })
        .unwrap();
    let observation = store.status_observation(true).unwrap();
    let activity = observation.activity.unwrap();
    assert_eq!(activity.active_turns, 1);
    assert_eq!(activity.queued_turns, 2);
    assert!(observation.allocated_bytes > 0);
    assert!(observation.reusable_bytes <= observation.allocated_bytes);
    let maintenance = store.status_observation(false).unwrap();
    assert_eq!(maintenance.allocated_bytes, observation.allocated_bytes);
    assert_eq!(maintenance.reusable_bytes, observation.reusable_bytes);
    assert!(maintenance.activity.is_none());
}
