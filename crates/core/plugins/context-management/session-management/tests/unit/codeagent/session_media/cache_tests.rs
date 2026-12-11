//! 内存缓存分桶与淘汰的单元测试（Test Design T16、T17、T19）。

use context_management_contracts::SessionId;
use context_management_contracts::session::session_media::{
    MediaCacheControl, MediaError, MediaPath, MediaType,
};

use super::MediaCache;
use crate::codeagent::session_media::path::make_media_path;

const SID: &str = "11111111-1111-4111-8111-111111111111";

fn path(id: &str) -> MediaPath {
    make_media_path(&SessionId::new(SID), MediaType::Image, id).expect("path")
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
fn evicts_oldest_entry_when_count_limit_is_exceeded() {
    let mut cache = MediaCache::default();
    cache
        .register(control(Some("png"), Some(1_u64), None))
        .expect("control");
    let first = path("first");
    let second = path("second");
    cache.insert(
        first.clone(),
        vec![0_u8; 1],
        MediaType::Image,
        Some("png".to_owned()),
    );
    cache.insert(
        second.clone(),
        vec![0_u8; 1],
        MediaType::Image,
        Some("png".to_owned()),
    );
    assert_eq!(cache.get(&first), None);
    assert_eq!(cache.get(&second), Some(vec![0_u8; 1]));
}

#[test]
fn evicts_oldest_entry_when_byte_limit_is_exceeded() {
    let mut cache = MediaCache::default();
    cache
        .register(control(Some("png"), None, Some(10_u64)))
        .expect("control");
    let first = path("first");
    let second = path("second");
    cache.insert(
        first.clone(),
        vec![0_u8; 6],
        MediaType::Image,
        Some("png".to_owned()),
    );
    cache.insert(
        second.clone(),
        vec![0_u8; 6],
        MediaType::Image,
        Some("png".to_owned()),
    );
    assert_eq!(cache.get(&first), None);
    assert_eq!(cache.get(&second), Some(vec![0_u8; 6]));
}

#[test]
fn type_wide_control_aggregates_subtypes() {
    let mut cache = MediaCache::default();
    cache
        .register(control(None, Some(1_u64), None))
        .expect("control");
    let png = path("png");
    let jpeg = path("jpeg");
    cache.insert(
        png.clone(),
        vec![0_u8; 1],
        MediaType::Image,
        Some("png".to_owned()),
    );
    cache.insert(
        jpeg.clone(),
        vec![0_u8; 1],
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
    let large = path("large");
    cache.insert(
        large.clone(),
        vec![0_u8; 11],
        MediaType::Image,
        Some("png".to_owned()),
    );
    assert_eq!(cache.get(&large), None);
    assert_eq!(cache.len(), 0_usize);
}
