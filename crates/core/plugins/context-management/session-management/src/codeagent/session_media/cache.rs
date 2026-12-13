//! 按会话分桶的 `(type, subtype)` 级内存缓存。
//!
//! 每个 `(session_id, type, subtype)` 桶独立计算上限，一个会话的淘汰不影响其他会话。
//! `session/next/closed` 时通过 [`MediaCache::clear_session`] 清空该会话的全部条目。

use std::collections::HashMap;

use context_management_contracts::SessionId;
use context_management_contracts::session::session_media::{
    MediaCacheControl, MediaError, MediaPath, MediaType,
};

use super::path::normalize_media_subtype;

/// 默认缓存条数上限。
pub const DEFAULT_CACHE_ENTRIES: u64 = 32_u64;

/// 默认缓存字节上限：32 MiB。
pub const DEFAULT_CACHE_BYTES: u64 = 32_u64 * 1024_u64 * 1024_u64;

/// 缓存与策略状态。
#[derive(Default)]
pub struct MediaCache {
    entries: HashMap<MediaPath, CacheEntry>,
    controls: Vec<MediaCacheControl>,
    tick: u64,
}

struct CacheEntry {
    bytes: Vec<u8>,
    last_used: u64,
    session_id: SessionId,
    media_type: MediaType,
    subtype: Option<String>,
}

impl MediaCache {
    /// 注册或替换一个策略，并立即裁剪。
    pub fn register(&mut self, control: MediaCacheControl) -> Result<(), MediaError> {
        if control.max_entries.is_none() && control.max_bytes.is_none() {
            return Err(MediaError::Rejected(
                "media cache control must set max_entries or max_bytes".to_owned(),
            ));
        }
        let subtype = normalize_media_subtype(control.subtype.as_deref())?;
        let control = MediaCacheControl { subtype, ..control };
        self.controls.retain(|existing| {
            !(existing.media_type == control.media_type && existing.subtype == control.subtype)
        });
        self.controls.push(control);
        self.trim();
        Ok(())
    }

    /// 插入或更新一条缓存并裁剪。
    pub fn insert(
        &mut self,
        path: MediaPath,
        bytes: Vec<u8>,
        session_id: SessionId,
        media_type: MediaType,
        subtype: Option<String>,
    ) {
        self.tick = self.tick.saturating_add(1_u64);
        self.entries.insert(
            path,
            CacheEntry {
                bytes,
                last_used: self.tick,
                session_id,
                media_type,
                subtype,
            },
        );
        self.trim();
    }

    /// 只读缓存；命中时刷新最近使用时间。
    pub fn get(&mut self, path: &MediaPath) -> Option<Vec<u8>> {
        let entry = self.entries.get_mut(path)?;
        self.tick = self.tick.saturating_add(1_u64);
        entry.last_used = self.tick;
        Some(entry.bytes.clone())
    }

    /// 删除一条缓存。
    pub fn remove(&mut self, path: &MediaPath) {
        self.entries.remove(path);
    }

    /// 清空一个会话的全部缓存。
    pub fn clear_session(&mut self, session_id: &SessionId) {
        self.entries
            .retain(|_, entry| &entry.session_id != session_id);
    }

    /// 当前缓存条数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 当前缓存是否为空。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 按各会话的桶上限裁剪。
    pub fn trim(&mut self) {
        loop {
            let mut evicted = false;
            let exact: Vec<(MediaType, String, (u64, u64))> = self
                .controls
                .iter()
                .filter_map(|control| {
                    control
                        .subtype
                        .clone()
                        .map(|subtype| (control.media_type, subtype, caps_of(control)))
                })
                .collect();
            let sessions: Vec<SessionId> = {
                let mut sessions: Vec<SessionId> = self
                    .entries
                    .values()
                    .map(|entry| entry.session_id.clone())
                    .collect();
                sessions.sort();
                sessions.dedup();
                sessions
            };
            for session_id in &sessions {
                for (media_type, subtype, caps) in &exact {
                    evicted |= self.trim_where(
                        |entry| {
                            &entry.session_id == session_id
                                && entry.media_type == *media_type
                                && entry.subtype.as_deref() == Some(subtype.as_str())
                        },
                        *caps,
                    );
                }
                let wide: Vec<(MediaType, (u64, u64))> = self
                    .controls
                    .iter()
                    .filter(|control| control.subtype.is_none())
                    .map(|control| (control.media_type, caps_of(control)))
                    .collect();
                for (media_type, caps) in &wide {
                    let excluded: std::collections::HashSet<&str> = exact
                        .iter()
                        .filter(|(exact_type, _, _)| exact_type == media_type)
                        .map(|(_, subtype, _)| subtype.as_str())
                        .collect();
                    evicted |= self.trim_where(
                        |entry| {
                            &entry.session_id == session_id
                                && entry.media_type == *media_type
                                && entry
                                    .subtype
                                    .as_deref()
                                    .is_none_or(|subtype| !excluded.contains(subtype))
                        },
                        *caps,
                    );
                }
                let mut uncovered: Vec<(MediaType, Option<String>)> = self
                    .entries
                    .values()
                    .filter(|entry| &entry.session_id == session_id)
                    .filter(|entry| {
                        !exact.iter().any(|(media_type, subtype, _)| {
                            *media_type == entry.media_type
                                && entry.subtype.as_deref() == Some(subtype.as_str())
                        }) && !wide
                            .iter()
                            .any(|(media_type, _)| *media_type == entry.media_type)
                    })
                    .map(|entry| (entry.media_type, entry.subtype.clone()))
                    .collect();
                uncovered.sort_by(|left, right| {
                    super::path::media_type_name(left.0)
                        .cmp(super::path::media_type_name(right.0))
                        .then_with(|| left.1.cmp(&right.1))
                });
                uncovered.dedup();
                for (media_type, subtype) in uncovered {
                    evicted |= self.trim_where(
                        |entry| {
                            &entry.session_id == session_id
                                && entry.media_type == media_type
                                && entry.subtype == subtype
                        },
                        (DEFAULT_CACHE_ENTRIES, DEFAULT_CACHE_BYTES),
                    );
                }
            }
            if !evicted {
                break;
            }
        }
    }

    /// 反复移除匹配条目中最久未使用的一条，直到满足上限；返回是否发生过移除。
    fn trim_where<F>(&mut self, predicate: F, caps: (u64, u64)) -> bool
    where
        F: Fn(&CacheEntry) -> bool,
    {
        let (max_entries, max_bytes) = caps;
        let mut removed = false;
        loop {
            let bucket: Vec<(u64, usize, MediaPath)> = self
                .entries
                .iter()
                .filter(|(_, entry)| predicate(entry))
                .map(|(path, entry)| (entry.last_used, entry.bytes.len(), path.clone()))
                .collect();
            let count = u64::try_from(bucket.len()).unwrap_or(u64::MAX);
            let bytes = bucket.iter().fold(0_u64, |total, (_, size, _)| {
                total.saturating_add(u64::try_from(*size).unwrap_or(u64::MAX))
            });
            if count <= max_entries && bytes <= max_bytes {
                return removed;
            }
            let Some(oldest) = bucket
                .into_iter()
                .min_by(|left, right| left.0.cmp(&right.0).then_with(|| left.2.cmp(&right.2)))
                .map(|(_, _, path)| path)
            else {
                return removed;
            };
            self.entries.remove(&oldest);
            removed = true;
        }
    }
}

/// 策略给出的有效上限；未给出的维度取默认值。
fn caps_of(control: &MediaCacheControl) -> (u64, u64) {
    (
        control.max_entries.unwrap_or(DEFAULT_CACHE_ENTRIES),
        control.max_bytes.unwrap_or(DEFAULT_CACHE_BYTES),
    )
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_media/cache_tests.rs"]
mod cache_tests;
