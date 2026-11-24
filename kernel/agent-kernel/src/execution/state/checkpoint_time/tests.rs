use super::*;

#[test]
fn restored_deadline_only_allows_remaining_wall_time() {
    let time = CheckpointTime {
        issued_at: Duration::from_secs(100),
        expires_at: Duration::from_secs(110),
    };
    let monotonic = Instant::now();
    let restore = |seconds| {
        time.restore_at(
            monotonic,
            Duration::from_secs(seconds),
            Duration::from_secs(10),
        )
    };
    assert_eq!(restore(107).unwrap(), monotonic + Duration::from_secs(3));
    assert_eq!(restore(110).unwrap_err(), CheckpointError::Expired);
    assert_eq!(restore(99).unwrap_err(), CheckpointError::Timing);
}
