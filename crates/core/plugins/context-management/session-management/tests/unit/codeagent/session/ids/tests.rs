use super::*;

#[test]
fn default_session_id_is_a_lowercase_hyphenated_uuid() {
    let id = generate_session_id(0x0123_4567_89ab_cdef);
    assert_eq!(id.as_str(), "00000000-0000-4000-8123-456789abcdef");
}

#[test]
fn default_session_id_is_uuid_v4_for_any_random_value() {
    for random in [0, u128::MAX, 0x0123_4567_89ab_cdef, new_random()] {
        let id = generate_session_id(random);
        let uuid = Uuid::parse_str(id.as_str()).unwrap();
        assert_eq!(uuid.get_version_num(), 4, "{id}");
        assert_eq!(uuid.get_variant(), Variant::RFC4122, "{id}");
    }
}

#[test]
fn generated_message_id_is_uuid_v4_for_any_random_value() {
    for random in [0, u128::MAX, 0x0123_4567_89ab_cdef, new_random()] {
        let id = generate_message_id(random);
        let uuid = Uuid::parse_str(id.0.as_str()).unwrap();
        assert_eq!(uuid.get_version_num(), 4, "{}", id.0);
        assert_eq!(uuid.get_variant(), Variant::RFC4122, "{}", id.0);
    }
}

#[test]
fn legacy_message_id_is_a_stable_uuid_v4_per_position() {
    let session = SessionId::new("s".to_owned());
    let first = legacy_message_id(&session, 1);
    // 同一会话的同一位置恒等：恢复幂等。
    assert_eq!(first, legacy_message_id(&session, 1));
    let second = legacy_message_id(&session, 2);
    assert_ne!(first, second);
    // 不同会话的同一位置不会串号。
    assert_ne!(
        first,
        legacy_message_id(&SessionId::new("other".to_owned()), 1)
    );
    for id in [first, second] {
        let uuid = Uuid::parse_str(id.0.as_str()).unwrap();
        assert_eq!(uuid.get_version_num(), 4, "{}", id.0);
        assert_eq!(uuid.get_variant(), Variant::RFC4122, "{}", id.0);
    }
}

#[test]
fn iso_timestamp_is_utc_with_millisecond_precision() {
    let iso = now_iso8601();
    assert!(iso.ends_with('Z') && iso.len() == 24, "{iso}");
    assert!(now_epoch_ms() > 1_700_000_000_000);
}
