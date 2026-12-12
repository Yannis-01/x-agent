//! 会话媒体存储、空间策略与缓存的集成单元测试（Test Design T6～T18）。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use context_management_contracts::SessionId;
use context_management_contracts::session::session_media::{
    MediaCacheControl, MediaError, MediaFilter, MediaPath, MediaSpaceControl, MediaType,
    MediaUpdate, SessionMediaApi,
};

use super::SessionMedia;
use super::path::parse_media_uri;

const SID_A: &str = "11111111-1111-4111-8111-111111111111";
const SID_B: &str = "22222222-2222-4222-8222-222222222222";

fn sid(value: &str) -> SessionId {
    SessionId::new(value)
}

fn media_id(path: &MediaPath) -> String {
    parse_media_uri(&sid(SID_A), &path.0)
        .expect("canonical path")
        .id
}

fn session_dir(home: &Path, project: &str, session: &str) -> PathBuf {
    let directory = home.join("projects").join(project).join(session);
    fs::create_dir_all(&directory).expect("session directory");
    directory
}

fn space(
    media_type: MediaType,
    subtype: Option<&str>,
    max_entries: Option<u64>,
    max_bytes: Option<u64>,
    max_age: Option<Duration>,
) -> MediaSpaceControl {
    MediaSpaceControl {
        media_type,
        subtype: subtype.map(str::to_owned),
        max_entries,
        max_bytes,
        max_age,
    }
}

fn cache(
    media_type: MediaType,
    subtype: Option<&str>,
    max_entries: Option<u64>,
    max_bytes: Option<u64>,
) -> MediaCacheControl {
    MediaCacheControl {
        media_type,
        subtype: subtype.map(str::to_owned),
        max_entries,
        max_bytes,
    }
}

#[tokio::test]
async fn create_inspect_load_and_delete() {
    let home = tempfile::tempdir().expect("temp home");
    let directory = session_dir(home.path(), "project-a", SID_A);
    let media = SessionMedia::new(home.path());
    let path = media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), b"hello")
        .await
        .expect("write");
    assert_eq!(path.0, format!("//{SID_A}/image/{}", media_id(&path)));

    let meta = media
        .get_media(&sid(SID_A), path.0.as_str())
        .await
        .expect("metadata");
    assert_eq!(meta.size_bytes, 5_u64);
    assert_eq!(meta.subtype.as_deref(), Some("png"));
    assert!(meta.updated_at_ms >= meta.created_at_ms);

    let bytes = media
        .load_media(&sid(SID_A), path.0.as_str())
        .await
        .expect("bytes");
    assert_eq!(bytes, b"hello");
    let file = directory.join("media").join("image").join(media_id(&path));
    assert!(file.is_file());

    media
        .delete_media(&sid(SID_A), path.0.as_str())
        .await
        .expect("delete");
    assert_eq!(
        media
            .get_media(&sid(SID_A), path.0.as_str())
            .await
            .expect_err("missing"),
        MediaError::NotFound
    );
    assert!(!file.exists());
}

#[tokio::test]
async fn update_replaces_bytes_and_subtype() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path(), "project-a", SID_A);
    let media = SessionMedia::new(home.path());
    let path = media
        .to_media(&sid(SID_A), MediaType::Plain, Some("txt"), b"a")
        .await
        .expect("write");
    let meta = media
        .update_media(
            &sid(SID_A),
            path.0.as_str(),
            &MediaUpdate {
                bytes: Some(b"abcd".to_vec()),
                subtype: Some("md".to_owned()),
            },
        )
        .await
        .expect("update");
    assert_eq!(meta.size_bytes, 4_u64);
    assert_eq!(meta.subtype.as_deref(), Some("md"));
    assert_eq!(
        media
            .load_media(&sid(SID_A), path.0.as_str())
            .await
            .expect("bytes"),
        b"abcd"
    );

    let unchanged = media
        .update_media(&sid(SID_A), path.0.as_str(), &MediaUpdate::default())
        .await
        .expect("no-op");
    assert_eq!(unchanged.size_bytes, 4_u64);
    assert_eq!(unchanged.subtype.as_deref(), Some("md"));
}

#[tokio::test]
async fn lists_and_filters_media() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path(), "project-a", SID_A);
    session_dir(home.path(), "project-b", SID_B);
    let media = SessionMedia::new(home.path());
    media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), &[0_u8; 10])
        .await
        .expect("png");
    media
        .to_media(&sid(SID_B), MediaType::Image, Some("jpeg"), &[0_u8; 20])
        .await
        .expect("jpeg");
    media
        .to_media(&sid(SID_B), MediaType::Audio, Some("mp3"), &[0_u8; 30])
        .await
        .expect("mp3");

    let all = media
        .list_media(None, &MediaFilter::default())
        .await
        .expect("all");
    assert_eq!(all.len(), 3_usize);

    let images = media
        .list_media(
            None,
            &MediaFilter {
                media_type: Some(MediaType::Image),
                ..MediaFilter::default()
            },
        )
        .await
        .expect("images");
    assert_eq!(images.len(), 2_usize);

    let png = media
        .list_media(
            None,
            &MediaFilter {
                subtype: Some("png".to_owned()),
                ..MediaFilter::default()
            },
        )
        .await
        .expect("png");
    assert_eq!(png.len(), 1_usize);

    let larger = media
        .list_media(
            None,
            &MediaFilter {
                min_size_bytes: Some(15_u64),
                ..MediaFilter::default()
            },
        )
        .await
        .expect("larger");
    assert_eq!(larger.len(), 2_usize);

    let limited = media
        .list_media(
            None,
            &MediaFilter {
                limit: Some(2_usize),
                ..MediaFilter::default()
            },
        )
        .await
        .expect("limited");
    assert_eq!(limited.len(), 2_usize);

    let session_b = media
        .list_media(Some(&sid(SID_B)), &MediaFilter::default())
        .await
        .expect("session b");
    assert_eq!(session_b.len(), 2_usize);
}

#[tokio::test]
async fn rejects_invalid_and_missing_sessions() {
    let home = tempfile::tempdir().expect("temp home");
    let media = SessionMedia::new(home.path());
    assert_eq!(
        media
            .to_media(&sid("not-a-uuid"), MediaType::Image, None, b"x")
            .await
            .expect_err("invalid"),
        MediaError::InvalidSessionId
    );
    assert_eq!(
        media
            .to_media(&sid(SID_A), MediaType::Image, None, b"x")
            .await
            .expect_err("missing"),
        MediaError::NotFound
    );
}

#[tokio::test]
async fn index_is_rebuilt_after_loss() {
    let home = tempfile::tempdir().expect("temp home");
    let directory = session_dir(home.path(), "project-a", SID_A);
    let media = SessionMedia::new(home.path());
    let path = media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), b"hello")
        .await
        .expect("write");
    fs::remove_file(directory.join("media").join("index.json")).expect("remove index");

    let meta = media
        .get_media(&sid(SID_A), path.0.as_str())
        .await
        .expect("metadata");
    assert_eq!(meta.subtype, None);
    let listed = media
        .list_media(Some(&sid(SID_A)), &MediaFilter::default())
        .await
        .expect("list");
    assert_eq!(listed.len(), 1_usize);
    assert_eq!(listed[0].path, path);
}

#[tokio::test]
async fn space_control_removes_oldest_by_age_and_size() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path(), "project-a", SID_A);
    let media = SessionMedia::new(home.path());

    media
        .register_media_space_control(space(
            MediaType::Image,
            Some("png"),
            Some(2_u64),
            None,
            None,
        ))
        .await
        .expect("entry control");
    let mut paths = Vec::new();
    for _ in 0..3_u8 {
        paths.push(
            media
                .to_media(&sid(SID_A), MediaType::Image, Some("png"), b"x")
                .await
                .expect("write"),
        );
        tokio::time::sleep(Duration::from_millis(5_u64)).await;
    }
    let listed = media
        .list_media(Some(&sid(SID_A)), &MediaFilter::default())
        .await
        .expect("list");
    assert_eq!(listed.len(), 2_usize);
    assert!(
        listed.iter().all(|meta| meta.path != paths[0]),
        "oldest entry should be removed"
    );

    let byte_home = tempfile::tempdir().expect("temp home");
    session_dir(byte_home.path(), "project-a", SID_A);
    let byte_media = SessionMedia::new(byte_home.path());
    byte_media
        .register_media_space_control(space(
            MediaType::Image,
            Some("png"),
            None,
            Some(12_u64),
            None,
        ))
        .await
        .expect("byte control");
    let first = byte_media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), &[0_u8; 5])
        .await
        .expect("first");
    tokio::time::sleep(Duration::from_millis(5_u64)).await;
    byte_media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), &[0_u8; 5])
        .await
        .expect("second");
    tokio::time::sleep(Duration::from_millis(5_u64)).await;
    byte_media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), &[0_u8; 5])
        .await
        .expect("third");
    let remaining = byte_media
        .list_media(Some(&sid(SID_A)), &MediaFilter::default())
        .await
        .expect("list");
    assert_eq!(remaining.len(), 2_usize);
    assert!(remaining.iter().all(|meta| meta.path != first));
    assert_eq!(
        remaining.iter().map(|meta| meta.size_bytes).sum::<u64>(),
        10_u64
    );

    let age_home = tempfile::tempdir().expect("temp home");
    session_dir(age_home.path(), "project-a", SID_A);
    let age_media = SessionMedia::new(age_home.path());
    age_media
        .register_media_space_control(space(
            MediaType::Image,
            Some("png"),
            None,
            None,
            Some(Duration::from_millis(50_u64)),
        ))
        .await
        .expect("age control");
    age_media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), b"x")
        .await
        .expect("write");
    tokio::time::sleep(Duration::from_millis(80_u64)).await;
    let removed = age_media.enforce_space().await.expect("enforce");
    assert_eq!(removed, 1_usize);
    assert!(
        age_media
            .list_media(Some(&sid(SID_A)), &MediaFilter::default())
            .await
            .expect("list")
            .is_empty()
    );
}

#[tokio::test]
async fn rejects_control_without_limits_and_accepts_zero_limit() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path(), "project-a", SID_A);
    let media = SessionMedia::new(home.path());
    assert!(matches!(
        media
            .register_media_space_control(space(MediaType::Image, None, None, None, None))
            .await,
        Err(MediaError::Rejected(_))
    ));
    media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), b"x")
        .await
        .expect("write");
    media
        .register_media_space_control(space(
            MediaType::Image,
            Some("png"),
            Some(0_u64),
            None,
            None,
        ))
        .await
        .expect("zero control");
    assert!(
        media
            .list_media(Some(&sid(SID_A)), &MediaFilter::default())
            .await
            .expect("list")
            .is_empty()
    );
}

#[tokio::test]
async fn cache_is_populated_by_loads_and_invalidated_by_mutations() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path(), "project-a", SID_A);
    let media = SessionMedia::new(home.path());
    media
        .register_media_cache_control(cache(MediaType::Image, Some("png"), Some(1_u64), None))
        .await
        .expect("cache control");
    let path = media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), b"hello")
        .await
        .expect("write");
    assert_eq!(
        media
            .load_media_with_cache(&sid(SID_A), path.0.as_str())
            .await
            .expect_err("cold cache"),
        MediaError::CacheMiss
    );
    assert_eq!(
        media
            .load_media(&sid(SID_A), path.0.as_str())
            .await
            .expect("load"),
        b"hello"
    );
    assert_eq!(
        media
            .load_media_with_cache(&sid(SID_A), path.0.as_str())
            .await
            .expect("cached"),
        b"hello"
    );

    media
        .update_media(
            &sid(SID_A),
            path.0.as_str(),
            &MediaUpdate {
                bytes: Some(b"updated".to_vec()),
                subtype: None,
            },
        )
        .await
        .expect("update");
    assert_eq!(
        media
            .load_media_with_cache(&sid(SID_A), path.0.as_str())
            .await
            .expect_err("updated entry is invalidated"),
        MediaError::CacheMiss
    );
    assert_eq!(
        media
            .load_media(&sid(SID_A), path.0.as_str())
            .await
            .expect("updated load"),
        b"updated"
    );
    assert_eq!(
        media
            .load_media_with_cache(&sid(SID_A), path.0.as_str())
            .await
            .expect("updated cache"),
        b"updated"
    );

    media
        .delete_media(&sid(SID_A), path.0.as_str())
        .await
        .expect("delete");
    assert_eq!(
        media
            .load_media_with_cache(&sid(SID_A), path.0.as_str())
            .await
            .expect_err("deleted"),
        MediaError::CacheMiss
    );
}

#[tokio::test]
async fn cache_evicts_entries_beyond_limit() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path(), "project-a", SID_A);
    let media = SessionMedia::new(home.path());
    media
        .register_media_cache_control(cache(MediaType::Image, Some("png"), Some(1_u64), None))
        .await
        .expect("cache control");
    let first = media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), b"a")
        .await
        .expect("first");
    let second = media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), b"b")
        .await
        .expect("second");
    media
        .load_media(&sid(SID_A), first.0.as_str())
        .await
        .expect("load first");
    media
        .load_media(&sid(SID_A), second.0.as_str())
        .await
        .expect("load second");
    assert_eq!(
        media
            .load_media_with_cache(&sid(SID_A), first.0.as_str())
            .await
            .expect_err("evicted"),
        MediaError::CacheMiss
    );
    assert_eq!(
        media
            .load_media_with_cache(&sid(SID_A), second.0.as_str())
            .await
            .expect("cached"),
        b"b"
    );
}

#[tokio::test]
async fn list_rejects_missing_session_directory() {
    let home = tempfile::tempdir().expect("temp home");
    let media = SessionMedia::new(home.path());
    assert_eq!(
        media
            .list_media(Some(&sid(SID_A)), &MediaFilter::default())
            .await
            .expect_err("missing"),
        MediaError::NotFound
    );
    assert!(
        media
            .list_media(None, &MediaFilter::default())
            .await
            .expect("all")
            .is_empty()
    );
}

#[tokio::test]
async fn path_with_omitted_session_binds_default() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path(), "project-a", SID_A);
    let media = SessionMedia::new(home.path());
    let path = media
        .to_media(&sid(SID_A), MediaType::Audio, Some("wav"), b"x")
        .await
        .expect("write");
    let raw = format!("///audio/{}", media_id(&path));
    let resolved = parse_media_uri(&sid(SID_A), &raw).expect("resolve");
    assert_eq!(resolved.path, path);
}
