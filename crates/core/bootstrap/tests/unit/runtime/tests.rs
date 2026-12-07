use super::{default_workers, resolve};

#[test]
fn worker_default_caps_at_eight_and_floors_at_one() {
    assert_eq!(default_workers(0), 1);
    assert_eq!(default_workers(1), 1);
    assert_eq!(default_workers(8), 8);
    assert_eq!(default_workers(20), 8);
}

#[test]
fn resolve_falls_back_on_missing_or_invalid_values() {
    assert_eq!(resolve(None, 8, 1, 64), 8);
    assert_eq!(resolve(Some(""), 8, 1, 64), 8);
    assert_eq!(resolve(Some("abc"), 8, 1, 64), 8);
    assert_eq!(resolve(Some("-3"), 8, 1, 64), 8);
}

#[test]
fn resolve_clamps_into_the_supported_range() {
    assert_eq!(resolve(Some("0"), 8, 1, 64), 1);
    assert_eq!(resolve(Some("2"), 8, 1, 64), 2);
    assert_eq!(resolve(Some("999"), 8, 1, 64), 64);
}
