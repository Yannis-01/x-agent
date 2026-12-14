use super::*;

#[test]
fn a_recorded_path_is_known_only_to_its_session() {
    let registry = ReadRegistry::default();
    let path = Path::new("/work/a.txt");
    assert!(!registry.has_read(Some("one"), path));
    registry.record("one", path);
    assert!(registry.has_read(Some("one"), path));
    assert!(
        !registry.has_read(Some("two"), path),
        "sessions are isolated"
    );
}

#[test]
fn a_call_without_a_session_is_not_checked() {
    let registry = ReadRegistry::default();
    assert!(registry.has_read(None, Path::new("/work/a.txt")));
}

#[test]
fn the_oldest_path_is_evicted_beyond_the_per_session_limit() {
    let registry = ReadRegistry::default();
    let first = Path::new("/work/0.txt");
    registry.record("session", first);
    for index in 1..=PER_SESSION_LIMIT {
        registry.record("session", &PathBuf::from(format!("/work/{index}.txt")));
    }
    assert!(
        !registry.has_read(Some("session"), first),
        "the oldest entry is evicted"
    );
    assert!(registry.has_read(
        Some("session"),
        &PathBuf::from(format!("/work/{PER_SESSION_LIMIT}.txt"))
    ));
}

#[test]
fn re_reading_the_same_path_does_not_consume_another_slot() {
    let registry = ReadRegistry::default();
    let path = Path::new("/work/a.txt");
    for _ in 0..3 {
        registry.record("session", path);
    }
    for index in 0..PER_SESSION_LIMIT - 1 {
        registry.record("session", &PathBuf::from(format!("/work/{index}.txt")));
    }
    assert!(registry.has_read(Some("session"), path));
}
