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

/// 快速 SHA-256/UUID 格式化必须与原始 Sha256 + Uuid::to_string 输出逐字节一致。
#[test]
fn legacy_message_id_matches_sha256_reference() {
    use sha2::{Digest, Sha256};
    use uuid::Uuid;
    let session = SessionId::new("sess-legacy-check".to_owned());
    for index in [0_usize, 1, 9, 10, 999, 1000, 123_456_789] {
        let mut hasher = Sha256::new();
        hasher.update(b"codeagent.message-id.v1\0");
        hasher.update(session.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(index.to_string().as_bytes());
        let digest = hasher.finalize();
        let mut raw = [0_u8; 16];
        raw.copy_from_slice(&digest[..16]);
        raw[6] = (raw[6] & 0x0f) | 0x40;
        raw[8] = (raw[8] & 0x3f) | 0x80;
        assert_eq!(
            legacy_message_id(&session, index),
            MessageId(Uuid::from_bytes(raw).to_string())
        );
    }
}
