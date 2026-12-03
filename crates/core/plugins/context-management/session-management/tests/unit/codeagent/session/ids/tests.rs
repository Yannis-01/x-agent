use super::*;

#[test]
fn default_session_id_has_timestamp_and_six_char_suffix() {
    let id = generate_session_id(1_735_670_000_000, 0x0123_4567_89ab_cdef);
    assert_eq!(id.as_str(), "session-1735670000000-012345");
    assert_eq!(random_suffix(u128::MAX).len(), 6);
}

#[test]
fn iso_timestamp_is_utc_with_millisecond_precision() {
    let iso = now_iso8601();
    assert!(iso.ends_with('Z') && iso.len() == 24, "{iso}");
    assert!(now_epoch_ms() > 1_700_000_000_000);
}
