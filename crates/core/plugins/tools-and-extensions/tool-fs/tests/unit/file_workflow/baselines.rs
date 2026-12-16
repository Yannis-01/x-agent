use super::*;

#[test]
fn bound_observations_expire_without_evicting_a_refresh_or_another_session() {
    let mut history = History::default();
    let start = Instant::now();
    let key = |index: usize| (format!("session-{index}"), PathBuf::from("same-file"));
    let observed = |when| Observed {
        when,
        version: Some(FsVersion::new("v")),
        digest: Some(1),
    };
    for index in 0..MAX_FILES {
        history.record(
            key(index),
            observed(start + Duration::from_millis(index as u64)),
        );
    }
    let refreshed = start + Duration::from_secs(30);
    history.record(key(0), observed(refreshed));
    history.record(key(MAX_FILES), observed(refreshed));
    assert_eq!(history.files.len(), MAX_FILES);
    assert_eq!(history.order.len(), MAX_FILES);
    assert!(!history.files.contains_key(&key(1)));
    history.expire(start + RETENTION + Duration::from_secs(29));
    assert_eq!(history.files.len(), 2);
    assert!(history.files.contains_key(&key(0)));
    assert!(history.files.contains_key(&key(MAX_FILES)));
    history.expire(refreshed + RETENTION);
    assert!(history.files.is_empty() && history.order.is_empty());
}
