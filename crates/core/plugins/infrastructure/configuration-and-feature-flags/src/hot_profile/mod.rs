//! Profile 启动选版、持久提交与热更新运行时。
//!
//! 组合根通过 [`ProfileSnapshotStore`] 注入持久化实现；本模块不依赖
//! bootstrap，也不持有实例锁或 HTTP 边界。

use crate::{
    ConfigManager, ConfigSnapshot, ConfigSource, FieldChange, Profile, ProfileExt,
    PublishedProfile, SCHEMA_VERSION,
};
use sha2::{Digest, Sha256};
use std::{io, sync::Arc, time::SystemTime};

mod runtime;
mod startup;

pub use runtime::{Action, Command, Failure, HotProfile};
pub use startup::{StartupCommit, StartupProfile};

#[cfg(test)]
#[path = "../../tests/unit/hot_profile/tests.rs"]
mod tests;

/// 已持久化的 Profile 修订记录。字段与存储层记录一一对应，由宿主适配器转换。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProfileSnapshotRecord {
    pub snapshot_id: String,
    pub revision: u64,
    pub previous_id: Option<String>,
    pub effective_json: String,
    pub source_digest: String,
    pub schema_version: u32,
    pub created_at: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProfileSnapshotOperation<'a> {
    Initialize,
    Apply,
    Rollback { snapshot_id: &'a str },
    Rebase,
}

#[derive(Clone, Copy)]
pub struct ProfileSnapshotWrite<'a> {
    pub expected_revision: u64,
    pub operation: ProfileSnapshotOperation<'a>,
    /// 由可信应用完成严格 Schema、插件目录和权限校验后提交，不接收 YAML 或密钥材料。
    pub profile: &'a Profile,
    pub source_digest: &'a str,
    pub command_digest: &'a str,
    pub request_id: &'a str,
    pub idempotency_key: &'a str,
    pub subject_id: &'a str,
    pub device_id: Option<&'a str>,
    pub fields: &'a [FieldChange],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProfileSnapshotCommit {
    pub snapshot: ProfileSnapshotRecord,
    /// 已提交的历史回执可重复读取，但不得再向当前运行时发布。
    pub replayed: bool,
}

/// Profile 快照持久化端口。组合根提供实现，插件不依赖具体存储。
pub trait ProfileSnapshotStore {
    type Error: std::error::Error + Send + Sync + 'static;
    type Queue;

    fn active_profile_snapshot(&self) -> Result<Option<ProfileSnapshotRecord>, Self::Error>;

    fn profile_snapshot(&self, id: &str) -> Result<Option<ProfileSnapshotRecord>, Self::Error>;

    /// 启动重读 YAML 时，仅沿用由操作员显式管理的热更新字段。
    fn profile_hot_override_paths(&self) -> Result<Vec<String>, Self::Error>;

    fn replay_profile_snapshot(
        &self,
        idempotency_key: &str,
        command_digest: &str,
        subject_id: &str,
        device_id: Option<&str>,
    ) -> Result<Option<ProfileSnapshotRecord>, Self::Error>;

    fn commit_profile_snapshot(
        &self,
        write: ProfileSnapshotWrite<'_>,
    ) -> Result<ProfileSnapshotCommit, Self::Error>;

    fn commit_startup_profile_snapshot(
        &self,
        write: ProfileSnapshotWrite<'_>,
    ) -> Result<(ProfileSnapshotCommit, Self::Queue), Self::Error>;

    fn read_restored_turn_queue(&self) -> Result<Self::Queue, Self::Error>;

    fn restore_turn_queue(&self) -> Result<Self::Queue, Self::Error>;

    fn is_conflict(error: &Self::Error) -> bool;
}

/// 把持久记录解码为配置快照。时间戳或 JSON 无效时拒绝，不猜测修订内容。
pub fn decode_snapshot(snapshot: &ProfileSnapshotRecord) -> io::Result<ConfigSnapshot> {
    let created_at = time::OffsetDateTime::parse(
        &snapshot.created_at,
        &time::format_description::well_known::Rfc3339,
    )
    .map(SystemTime::from)
    .map_err(io::Error::other)?;
    Ok(ConfigSnapshot {
        revision: snapshot.revision,
        schema_version: snapshot.schema_version,
        created_at,
        profile: serde_json::from_str(&snapshot.effective_json).map_err(io::Error::other)?,
        sources: vec![ConfigSource {
            path: "published-profile".into(),
            sha256: snapshot.source_digest.clone(),
        }],
    })
}

fn manager<S: ProfileSnapshotStore>(
    store: &S,
    current: &ProfileSnapshotRecord,
) -> io::Result<ConfigManager> {
    let previous = if let Some(previous) = current.previous_id.as_deref() {
        Some(
            store
                .profile_snapshot(previous)
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("last Profile snapshot is missing"))?,
        )
    } else {
        None
    };
    ConfigManager::restore(
        decode_snapshot(current)?,
        previous.as_ref().map(decode_snapshot).transpose()?,
    )
    .map_err(io::Error::other)
}

fn recover_commit<S: ProfileSnapshotStore>(
    store: &S,
    key: &str,
    digest: &str,
    subject: &str,
    device_id: Option<&str>,
    original: S::Error,
) -> Result<ProfileSnapshotCommit, S::Error> {
    // COMMIT 后恢复连接设置仍可能失败。只有已核验的精确回执与活动选版一致才发布。
    if let Ok(Some(snapshot)) = store.replay_profile_snapshot(key, digest, subject, device_id)
        && store
            .active_profile_snapshot()
            .is_ok_and(|active| active.as_ref() == Some(&snapshot))
    {
        return Ok(ProfileSnapshotCommit {
            snapshot,
            replayed: false,
        });
    }
    Err(original)
}

fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
