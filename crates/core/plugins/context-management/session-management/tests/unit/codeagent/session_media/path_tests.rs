//! 媒体路径、ID 与子类型校验测试（Test Design T1～T4）。

use context_management_contracts::SessionId;
use context_management_contracts::session::session_media::{
    MEDIA_ID_MAX_LENGTH, MediaError, MediaType,
};

use super::{
    MEDIA_TYPES, MediaLayout, media_type_name, normalize_media_subtype, parse_media_type,
    parse_media_uri, validate_media_id,
};

const SID: &str = "11111111-1111-4111-8111-111111111111";
const OTHER_SID: &str = "22222222-2222-4222-8222-222222222222";
const UUID: &str = "33333333-3333-4333-8333-333333333333";

fn session_id() -> SessionId {
    SessionId::new(SID)
}

#[test]
fn parses_canonical_path() {
    let raw = format!("session-media://{SID}/image/png-{UUID}");
    let parsed = parse_media_uri(&session_id(), &raw).expect("canonical path");
    assert_eq!(parsed.session_id, session_id());
    assert_eq!(parsed.media_type, MediaType::Image);
    assert_eq!(parsed.id, format!("png-{UUID}"));
    assert_eq!(parsed.path.0, raw);
}

#[test]
fn omitted_session_uses_parameter() {
    let parsed =
        parse_media_uri(&session_id(), "session-media:///audio/voice-1").expect("default session");
    assert_eq!(parsed.session_id, session_id());
    assert_eq!(parsed.media_type, MediaType::Audio);
    assert_eq!(
        parsed.path.0,
        "session-media://11111111-1111-4111-8111-111111111111/audio/voice-1"
    );
}

#[test]
fn full_path_ignores_session_parameter() {
    let raw = format!("session-media://{OTHER_SID}/image/pic-1");
    let parsed = parse_media_uri(&session_id(), &raw).expect("full path");
    assert_eq!(parsed.session_id, SessionId::new(OTHER_SID));
    assert_eq!(parsed.path.0, raw);
}

#[test]
fn omitted_session_rejects_invalid_parameter() {
    assert_eq!(
        parse_media_uri(
            &SessionId::new("not-a-uuid"),
            "session-media:///image/pic-1"
        ),
        Err(MediaError::InvalidSessionId)
    );
}

#[test]
fn rejects_invalid_paths() {
    let cases = [
        ("image/pic", MediaError::InvalidPath("image/pic".to_owned())),
        (
            "session-media://11111111-1111-4111-8111-111111111111/unknown/x",
            MediaError::InvalidType("unknown".to_owned()),
        ),
        (
            "session-media://11111111-1111-4111-8111-111111111111/image/..",
            MediaError::InvalidId("..".to_owned()),
        ),
        (
            "session-media://11111111-1111-4111-8111-111111111111/image/",
            MediaError::InvalidPath(
                "session-media://11111111-1111-4111-8111-111111111111/image/".to_owned(),
            ),
        ),
        (
            "http://example.com/image/pic-1",
            MediaError::InvalidPath("http://example.com/image/pic-1".to_owned()),
        ),
        (
            "file:///tmp/image/pic-1",
            MediaError::InvalidPath("file:///tmp/image/pic-1".to_owned()),
        ),
    ];
    for (raw, expected) in cases {
        assert_eq!(
            parse_media_uri(&session_id(), raw),
            Err(expected),
            "input: {raw}"
        );
    }
}

#[test]
fn accepts_legacy_paths_and_canonicalizes_them() {
    let raw = format!("//{SID}/image/png-{UUID}");
    let parsed = parse_media_uri(&session_id(), &raw).expect("legacy full path");
    assert_eq!(
        parsed.path.0,
        format!("session-media://{SID}/image/png-{UUID}")
    );
    let parsed = parse_media_uri(&session_id(), "///audio/voice-1").expect("legacy omitted");
    assert_eq!(
        parsed.path.0,
        format!("session-media://{SID}/audio/voice-1")
    );
}

#[test]
fn media_types_round_trip() {
    for media_type in MEDIA_TYPES {
        assert_eq!(
            parse_media_type(media_type_name(media_type)),
            Ok(media_type),
            "type: {media_type:?}"
        );
    }
    assert_eq!(parse_media_type("Image"), Ok(MediaType::Image));
    assert_eq!(
        parse_media_type("unknown"),
        Err(MediaError::InvalidType("unknown".to_owned()))
    );
}

#[test]
fn validates_ids_and_subtypes() {
    let maximum = "a".repeat(MEDIA_ID_MAX_LENGTH);
    assert!(validate_media_id(&maximum).is_ok());
    let too_long = "a".repeat(MEDIA_ID_MAX_LENGTH + 1_usize);
    assert_eq!(
        validate_media_id(&too_long),
        Err(MediaError::InvalidId(too_long.clone()))
    );
    assert_eq!(
        normalize_media_subtype(Some("vnd+json.1")),
        Ok(Some("vnd+json.1".to_owned()))
    );
    assert_eq!(
        normalize_media_subtype(Some("a-b")),
        Err(MediaError::InvalidSubtype("a-b".to_owned()))
    );
    assert_eq!(normalize_media_subtype(Some("   ")), Ok(None));
    assert_eq!(normalize_media_subtype(None), Ok(None));
}

#[test]
fn rejects_invalid_session_in_path() {
    assert_eq!(
        parse_media_uri(&session_id(), "session-media://not-a-uuid/image/pic-1"),
        Err(MediaError::InvalidSessionId)
    );
}

#[test]
fn layout_uses_projects_root() {
    let layout = MediaLayout::new("config-home");
    assert_eq!(
        layout.projects_root(),
        std::path::Path::new("config-home").join("projects")
    );
}

#[test]
fn resolves_existing_session_directory() {
    let home = tempfile::tempdir().expect("temp home");
    let directory = home.path().join("projects").join("project").join(SID);
    std::fs::create_dir_all(&directory).expect("session directory");
    let layout = MediaLayout::new(home.path());
    assert_eq!(
        layout
            .resolve_session_dir(&session_id())
            .expect("session dir"),
        directory
    );
}
