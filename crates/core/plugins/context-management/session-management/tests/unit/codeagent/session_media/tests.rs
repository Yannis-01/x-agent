//! 文件即事实的媒体存储、空间策略与会话缓存测试（Test Design T5～T16）。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use context_management_contracts::SessionId;
use context_management_contracts::session::session_media::{
    MediaCacheControl, MediaError, MediaFilter, MediaPath, MediaSpaceControl, MediaType,
    MediaUpdate, SessionMediaApi,
};

use super::SessionMedia;

const SID_A: &str = "11111111-1111-4111-8111-111111111111";
const SID_B: &str = "22222222-2222-4222-8222-222222222222";

fn sid(value: &str) -> SessionId {
    SessionId::new(value)
}

fn session_dir(home: &Path, project: &str, session: &str) -> PathBuf {
    let directory = home.join("projects").join(project).join(session);
    fs::create_dir_all(&directory).expect("session directory");
    directory
}

fn open_media(home: &Path) -> SessionMedia {
    SessionMedia::new(home).expect("media store")
}

fn entry_count(home: &Path) -> i64 {
    let connection = rusqlite::Connection::open(home.join("media.db")).expect("media database");
    connection
        .query_row("SELECT COUNT(*) FROM media_entries", [], |row| row.get(0))
        .expect("entry count")
}

fn filename(path: &MediaPath) -> String {
    path.0
        .rsplit('/')
        .next()
        .expect("media filename")
        .to_owned()
}

fn file_path(directory: &Path, media_type: MediaType, path: &MediaPath) -> PathBuf {
    directory
        .join("media")
        .join(match media_type {
            MediaType::Image => "image",
            MediaType::Video => "video",
            MediaType::Audio => "audio",
            MediaType::Plain => "plain",
            MediaType::Application => "application",
        })
        .join(filename(path))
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
    let media = open_media(home.path());
    let path = media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), b"hello")
        .await
        .expect("write");
    assert!(
        path.0
            .starts_with(&format!("session-media://{SID_A}/image/png-"))
    );
    assert_eq!(entry_count(home.path()), 1_i64);
    assert!(!directory.join("media").join("index.json").exists());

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
    let file = file_path(&directory, MediaType::Image, &path);
    assert!(file.is_file());
    assert_eq!(fs::read(&file).expect("raw media file"), b"hello");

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
    assert_eq!(entry_count(home.path()), 0_i64);
}

#[tokio::test]
async fn update_replaces_bytes_and_renames_subtype() {
    let home = tempfile::tempdir().expect("temp home");
    let directory = session_dir(home.path(), "project-a", SID_A);
    let media = open_media(home.path());
    let path = media
        .to_media(&sid(SID_A), MediaType::Plain, Some("txt"), b"a")
        .await
        .expect("write");
    let old_file = file_path(&directory, MediaType::Plain, &path);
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
    assert!(filename(&meta.path).starts_with("md-"));
    assert_eq!(
        media
            .load_media(&sid(SID_A), meta.path.0.as_str())
            .await
            .expect("bytes"),
        b"abcd"
    );
    assert!(!old_file.exists());

    let unchanged = media
        .update_media(&sid(SID_A), meta.path.0.as_str(), &MediaUpdate::default())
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
    let media = open_media(home.path());
    media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), &[0_u8; 10])
        .await
        .expect("png");
    media
        .to_media(&sid(SID_B), MediaType::Image, Some("jpeg"), &[1_u8; 20])
        .await
        .expect("jpeg");
    media
        .to_media(&sid(SID_B), MediaType::Audio, Some("mp3"), &[2_u8; 30])
        .await
        .expect("mp3");

    let all = media
        .list_media(None, &MediaFilter::default())
        .await
        .expect("all");
    assert_eq!(all.len(), 3_usize);
    assert_eq!(
        media
            .list_media(
                None,
                &MediaFilter {
                    media_type: Some(MediaType::Image),
                    ..MediaFilter::default()
                },
            )
            .await
            .expect("images")
            .len(),
        2_usize
    );
    assert_eq!(
        media
            .list_media(
                None,
                &MediaFilter {
                    subtype: Some("png".to_owned()),
                    ..MediaFilter::default()
                },
            )
            .await
            .expect("png")
            .len(),
        1_usize
    );
    assert_eq!(
        media
            .list_media(
                None,
                &MediaFilter {
                    min_size_bytes: Some(15_u64),
                    ..MediaFilter::default()
                },
            )
            .await
            .expect("larger")
            .len(),
        2_usize
    );
    assert_eq!(
        media
            .list_media(
                None,
                &MediaFilter {
                    limit: Some(2_usize),
                    ..MediaFilter::default()
                },
            )
            .await
            .expect("limited")
            .len(),
        2_usize
    );
    assert_eq!(
        media
            .list_media(Some(&sid(SID_B)), &MediaFilter::default())
            .await
            .expect("session b")
            .len(),
        2_usize
    );
}

#[tokio::test]
async fn rejects_invalid_and_missing_sessions() {
    let home = tempfile::tempdir().expect("temp home");
    let media = open_media(home.path());
    assert_eq!(
        media
            .to_media(&sid("../escape"), MediaType::Image, None, b"x")
            .await
            .expect_err("invalid"),
        MediaError::InvalidSessionId
    );
    // 不再是 UUID 形状但能当文件名的 ID 通过校验，只是会话目录不存在。
    assert_eq!(
        media
            .to_media(&sid("not-a-uuid"), MediaType::Image, None, b"x")
            .await
            .expect_err("missing"),
        MediaError::NotFound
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
async fn get_media_checks_existence_and_evicts_cache() {
    let home = tempfile::tempdir().expect("temp home");
    let directory = session_dir(home.path(), "project-a", SID_A);
    let media = open_media(home.path());
    let path = media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), b"hello")
        .await
        .expect("write");
    media
        .load_media(&sid(SID_A), path.0.as_str())
        .await
        .expect("load");
    assert_eq!(
        media
            .load_media_with_cache(&sid(SID_A), path.0.as_str())
            .await
            .expect("cached"),
        b"hello"
    );
    fs::remove_file(file_path(&directory, MediaType::Image, &path)).expect("remove file");
    assert_eq!(
        media
            .get_media(&sid(SID_A), path.0.as_str())
            .await
            .expect_err("missing"),
        MediaError::NotFound
    );
    assert_eq!(
        media
            .load_media_with_cache(&sid(SID_A), path.0.as_str())
            .await
            .expect_err("evicted"),
        MediaError::CacheMiss
    );
    assert_eq!(entry_count(home.path()), 0_i64);
}

#[tokio::test]
async fn deduplicates_content_within_a_session() {
    let home = tempfile::tempdir().expect("temp home");
    let directory = session_dir(home.path(), "project-a", SID_A);
    session_dir(home.path(), "project-b", SID_B);
    let media = open_media(home.path());
    let first = media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), b"same")
        .await
        .expect("first");
    let second = media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), b"same")
        .await
        .expect("second");
    assert_eq!(first, second);
    assert_eq!(entry_count(home.path()), 1_i64);
    let other = media
        .to_media(&sid(SID_B), MediaType::Image, Some("png"), b"same")
        .await
        .expect("other session");
    assert_ne!(first, other);
    assert_eq!(entry_count(home.path()), 2_i64);
    assert_eq!(
        fs::read_dir(directory.join("media").join("image"))
            .expect("type dir")
            .count(),
        1_usize
    );
}

#[tokio::test]
async fn space_control_removes_oldest_by_age_and_size() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path(), "project-a", SID_A);
    let media = open_media(home.path());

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
    for index in 0..3_u8 {
        paths.push(
            media
                .to_media(&sid(SID_A), MediaType::Image, Some("png"), &[index])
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
    assert!(listed.iter().all(|meta| meta.path != paths[0]));
    assert_eq!(entry_count(home.path()), 2_i64);

    let byte_home = tempfile::tempdir().expect("temp home");
    session_dir(byte_home.path(), "project-a", SID_A);
    let byte_media = open_media(byte_home.path());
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
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), &[1_u8; 5])
        .await
        .expect("second");
    tokio::time::sleep(Duration::from_millis(5_u64)).await;
    byte_media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), &[2_u8; 5])
        .await
        .expect("third");
    let remaining = byte_media
        .list_media(Some(&sid(SID_A)), &MediaFilter::default())
        .await
        .expect("list");
    assert_eq!(remaining.len(), 2_usize);
    assert!(remaining.iter().all(|meta| meta.path != first));
    assert_eq!(entry_count(byte_home.path()), 2_i64);
    assert_eq!(
        remaining.iter().map(|meta| meta.size_bytes).sum::<u64>(),
        10_u64
    );

    let age_home = tempfile::tempdir().expect("temp home");
    session_dir(age_home.path(), "project-a", SID_A);
    let age_media = open_media(age_home.path());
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
    assert_eq!(age_media.enforce_space().await.expect("enforce"), 1_usize);
    assert!(
        age_media
            .list_media(Some(&sid(SID_A)), &MediaFilter::default())
            .await
            .expect("list")
            .is_empty()
    );
    assert_eq!(entry_count(age_home.path()), 0_i64);
}

#[tokio::test]
async fn rejects_control_without_limits_and_accepts_zero_limit() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path(), "project-a", SID_A);
    let media = open_media(home.path());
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
    let media = open_media(home.path());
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

    let updated = media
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
            .load_media_with_cache(&sid(SID_A), updated.path.0.as_str())
            .await
            .expect_err("invalidated"),
        MediaError::CacheMiss
    );

    media
        .load_media(&sid(SID_A), updated.path.0.as_str())
        .await
        .expect("load updated");
    media
        .delete_media(&sid(SID_A), updated.path.0.as_str())
        .await
        .expect("delete");
    assert_eq!(
        media
            .load_media_with_cache(&sid(SID_A), updated.path.0.as_str())
            .await
            .expect_err("deleted"),
        MediaError::CacheMiss
    );
}

#[tokio::test]
async fn cache_is_independent_per_session() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path(), "project-a", SID_A);
    session_dir(home.path(), "project-b", SID_B);
    let media = open_media(home.path());
    media
        .register_media_cache_control(cache(MediaType::Image, Some("png"), Some(1_u64), None))
        .await
        .expect("cache control");
    let first = media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), b"a")
        .await
        .expect("first");
    let second = media
        .to_media(&sid(SID_B), MediaType::Image, Some("png"), b"b")
        .await
        .expect("second");
    media
        .load_media(&sid(SID_A), first.0.as_str())
        .await
        .expect("load a");
    media
        .load_media(&sid(SID_B), second.0.as_str())
        .await
        .expect("load b");
    assert_eq!(
        media
            .load_media_with_cache(&sid(SID_A), first.0.as_str())
            .await
            .expect("cached a"),
        b"a"
    );
    assert_eq!(
        media
            .load_media_with_cache(&sid(SID_B), second.0.as_str())
            .await
            .expect("cached b"),
        b"b"
    );
}

#[tokio::test]
async fn purges_media_and_cache_on_session_delete() {
    let home = tempfile::tempdir().expect("temp home");
    let directory = session_dir(home.path(), "project-a", SID_A);
    let media = open_media(home.path());
    let path = media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), b"hello")
        .await
        .expect("write");
    media
        .load_media(&sid(SID_A), path.0.as_str())
        .await
        .expect("load");
    assert!(media.purge_session_media(&sid(SID_A)).await.expect("purge"));
    assert!(!directory.join("media").exists());
    assert_eq!(entry_count(home.path()), 0_i64);
    assert_eq!(
        media
            .load_media_with_cache(&sid(SID_A), path.0.as_str())
            .await
            .expect_err("cleared"),
        MediaError::CacheMiss
    );
}

#[tokio::test]
async fn list_rejects_missing_session_directory() {
    let home = tempfile::tempdir().expect("temp home");
    let media = open_media(home.path());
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
    let media = open_media(home.path());
    let path = media
        .to_media(&sid(SID_A), MediaType::Audio, Some("wav"), b"x")
        .await
        .expect("write");
    let raw = format!("session-media:///audio/{}", filename(&path));
    let parsed = super::path::parse_media_uri(&sid(SID_A), &raw).expect("resolve");
    assert_eq!(parsed.path, path);
}

#[tokio::test]
async fn returns_absolute_media_path() {
    let home = tempfile::tempdir().expect("temp home");
    session_dir(home.path(), "project-a", SID_A);
    let media = open_media(home.path());
    let path = media
        .to_media(&sid(SID_A), MediaType::Image, Some("png"), b"hello")
        .await
        .expect("write");
    let absolute = media
        .get_media_absolute_path(&sid(SID_A), path.0.as_str())
        .await
        .expect("absolute path");
    assert!(absolute.is_absolute());
    assert!(absolute.is_file());
    assert_eq!(fs::read(&absolute).expect("raw media file"), b"hello");
    let expected = filename(&path);
    assert_eq!(
        absolute.file_name().and_then(|name| name.to_str()),
        Some(expected.as_str())
    );

    let missing = format!("session-media://{SID_A}/image/png-33333333-3333-4333-8333-333333333333");
    assert_eq!(
        media
            .get_media_absolute_path(&sid(SID_A), &missing)
            .await
            .expect_err("missing"),
        MediaError::NotFound
    );
}
