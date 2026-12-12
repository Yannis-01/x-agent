//! 会话级缓存分桶与淘汰测试（Test Design T11、T16）。

use context_management_contracts::SessionId;
use context_management_contracts::session::session_media::{
    MediaCacheControl, MediaError, MediaPath, MediaType,
};

use super::super::path::make_media_path;
use super::MediaCache;

const SID_A: &str = "11111111-1111-4111-8111-111111111111";
const SID_B: &str = "22222222-2222-4222-8222-222222222222";

fn path(session: &str, id: &str) -> MediaPath {
    make_media_path(&SessionId::new(session), MediaType::Image, id).expect("path")
}

fn control(subtype: Option<&str>, entries: Option<u64>, bytes: Option<u64>) -> MediaCacheControl {
    MediaCacheControl {
        media_type: MediaType::Image,
        subtype: subtype.map(str::to_owned),
        max_entries: entries,
        max_bytes: bytes,
    }
}

#[test]
fn evicts_oldest_entry_within_one_session() {
    let mut cache = MediaCache::default();
    cache
        .register(control(Some("png"), Some(1_u64), None))
        .expect("control");
    let first = path(SID_A, "first");
    let second = path(SID_A, "second");
    cache.insert(
        first.clone(),
        vec![0_u8; 1],
        SessionId::new(SID_A),
        MediaType::Image,
        Some("png".to_owned()),
    );
    cache.insert(
        second.clone(),
        vec![0_u8; 1],
        SessionId::new(SID_A),
        MediaType::Image,
        Some("png".to_owned()),
    );
    assert_eq!(cache.get(&first), None);
    assert_eq!(cache.get(&second), Some(vec![0_u8; 1]));
}

#[test]
fn sessions_have_independent_buckets() {
    let mut cache = MediaCache::default();
    cache
        .register(control(Some("png"), Some(1_u64), None))
        .expect("control");
    let first = path(SID_A, "first");
    let second = path(SID_B, "second");
    cache.insert(
        first.clone(),
        vec![0_u8; 1],
        SessionId::new(SID_A),
        MediaType::Image,
        Some("png".to_owned()),
    );
    cache.insert(
        second.clone(),
        vec![0_u8; 1],
        SessionId::new(SID_B),
        MediaType::Image,
        Some("png".to_owned()),
    );
    assert_eq!(cache.get(&first), Some(vec![0_u8; 1]));
    assert_eq!(cache.get(&second), Some(vec![0_u8; 1]));
}

#[test]
fn clear_session_removes_only_that_session() {
    let mut cache = MediaCache::default();
    let first = path(SID_A, "first");
    let second = path(SID_B, "second");
    cache.insert(
        first.clone(),
        vec![0_u8; 1],
        SessionId::new(SID_A),
        MediaType::Image,
        Some("png".to_owned()),
    );
    cache.insert(
        second.clone(),
        vec![0_u8; 1],
        SessionId::new(SID_B),
        MediaType::Image,
        Some("png".to_owned()),
    );
    cache.clear_session(&SessionId::new(SID_A));
    assert_eq!(cache.get(&first), None);
    assert_eq!(cache.get(&second), Some(vec![0_u8; 1]));
}

#[test]
fn type_wide_control_aggregates_subtypes() {
    let mut cache = MediaCache::default();
    cache
        .register(control(None, Some(1_u64), None))
        .expect("control");
    let png = path(SID_A, "png");
    let jpeg = path(SID_A, "jpeg");
    cache.insert(
        png.clone(),
        vec![0_u8; 1],
        SessionId::new(SID_A),
        MediaType::Image,
        Some("png".to_owned()),
    );
    cache.insert(
        jpeg.clone(),
        vec![0_u8; 1],
        SessionId::new(SID_A),
        MediaType::Image,
        Some("jpeg".to_owned()),
    );
    assert_eq!(cache.get(&png), None);
    assert_eq!(cache.get(&jpeg), Some(vec![0_u8; 1]));
}

#[test]
fn control_without_limits_is_rejected() {
    let mut cache = MediaCache::default();
    assert!(matches!(
        cache.register(control(Some("png"), None, None)),
        Err(MediaError::Rejected(_))
    ));
}

#[test]
fn oversized_entry_is_evicted_after_insert() {
    let mut cache = MediaCache::default();
    cache
        .register(control(Some("png"), None, Some(10_u64)))
        .expect("control");
    let large = path(SID_A, "large");
    cache.insert(
        large.clone(),
        vec![0_u8; 11],
        SessionId::new(SID_A),
        MediaType::Image,
        Some("png".to_owned()),
    );
    assert_eq!(cache.get(&large), None);
    assert_eq!(cache.len(), 0_usize);
}
