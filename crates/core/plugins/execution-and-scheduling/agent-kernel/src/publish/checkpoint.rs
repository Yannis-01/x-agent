//! 发布检查点、缺口与 reset 的持久化（contract_freeze.md 3.8/3.9）。
//!
//! 连续前缀区分**公开前缀**与**已处理前缀**：Suppress 是已处理项可越过；Published
//! 只有 journal 保存确认才成立；Pending／未知回执同时阻止两个前缀；永久缺口只有在
//! 缺口与受影响视图的 reset_required_through 都持久登记后，才以 GapResetRecorded
//! 允许已处理前缀越过，公开前缀仍不得越过该缺口。

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use core_contracts::TurnId;
use core_contracts::agent_kernel::{
    FactId, KernelError, KernelErrorCode, PublicationGap, PublicationGapReason, Timestamp,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::projector::PROJECTION_VERSION;

/// 一个 Turn 的连续发布前缀（持久化）。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PublishCheckpoint {
    /// 写域 Turn。
    pub turn_id: TurnId,
    /// 固定投影版本。
    pub projection_version: String,
    /// 公开前缀：已发布或 Suppress 的连续 commit_seq；遇缺口永久停在其前。
    pub public_prefix: u64,
    /// 已处理前缀：Published／Suppressed／GapResetRecorded 的连续 commit_seq。
    pub processed_prefix: u64,
    /// 受影响视图需要 reset 重建到的 commit_seq（缺口登记时写入）。
    pub reset_required_through: Option<u64>,
}

/// 固定投影版本下的 Suppressed 证据（已处理项，不是缺口）。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SuppressedEvidence {
    /// 被 Suppress 的源事实。
    pub fact_id: FactId,
    /// 源事实 commit_seq。
    pub commit_seq: u64,
    /// 固定投影版本。
    pub projection_version: String,
}

/// 缺口 reset 登记：缺口与受影响视图基线均持久化后才允许已处理前缀越过。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GapResetRecorded {
    /// 缺口的确定性 publish_key。
    pub publish_key: String,
    /// 受影响视图需要重建到的 commit_seq。
    pub reset_required_through: u64,
}

/// 一个 Turn 的完整发布状态（检查点＋缺口＋reset＋Suppressed 证据）。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PublishState {
    /// 连续前缀检查点。
    pub checkpoint: PublishCheckpoint,
    /// 已登记的发布缺口（内部诊断，不是公开业务事实）。
    pub gaps: Vec<PublicationGap>,
    /// 已持久登记的缺口 reset。
    pub reset_records: Vec<GapResetRecorded>,
    /// Suppressed 证据。
    pub suppressed: Vec<SuppressedEvidence>,
}

impl PublishState {
    /// 空状态：两个前缀都在 0，固定投影版本。
    pub fn new(turn_id: TurnId) -> Self {
        Self {
            checkpoint: PublishCheckpoint {
                turn_id,
                projection_version: PROJECTION_VERSION.to_string(),
                public_prefix: 0,
                processed_prefix: 0,
                reset_required_through: None,
            },
            gaps: Vec::new(),
            reset_records: Vec::new(),
            suppressed: Vec::new(),
        }
    }

    fn earliest_gap_seq(&self) -> Option<u64> {
        self.gaps.iter().map(|gap| gap.commit_seq.0).min()
    }

    fn recompute_public(&mut self, seq: u64) {
        let cap = self
            .earliest_gap_seq()
            .map(|gap| gap.saturating_sub(1))
            .unwrap_or(u64::MAX);
        self.checkpoint.public_prefix = seq.min(cap);
    }

    /// 推进已处理前缀（Published 或 Suppressed）；公开前缀受缺口永久封顶。
    pub fn advance_processed(&mut self, seq: u64) {
        if seq > self.checkpoint.processed_prefix {
            self.checkpoint.processed_prefix = seq;
        }
        self.recompute_public(self.checkpoint.processed_prefix);
    }

    /// 记录 Suppressed 证据并推进已处理前缀。
    pub fn record_suppressed(&mut self, fact_id: FactId, seq: u64) {
        if !self.suppressed.iter().any(|item| item.fact_id == fact_id) {
            self.suppressed.push(SuppressedEvidence {
                fact_id,
                commit_seq: seq,
                projection_version: PROJECTION_VERSION.to_string(),
            });
        }
        self.advance_processed(seq);
    }

    /// 登记永久缺口：两个前缀都停在缺口前，写入 reset_required_through。
    pub fn register_gap(&mut self, gap: PublicationGap) {
        let seq = gap.commit_seq.0;
        if !self
            .gaps
            .iter()
            .any(|item| item.publish_key == gap.publish_key)
        {
            self.gaps.push(gap);
        }
        self.checkpoint.reset_required_through = Some(seq);
        self.recompute_public(self.checkpoint.processed_prefix);
    }

    /// 登记缺口 reset：缺口与视图基线持久化后，已处理前缀才可越过该缺口。
    /// 公开前缀永不越过缺口。
    pub fn record_reset(&mut self, publish_key: &str) -> Result<(), KernelError> {
        let gap = self
            .gaps
            .iter()
            .find(|gap| gap.publish_key == publish_key)
            .ok_or_else(|| {
                KernelError::new(
                    KernelErrorCode::InvalidInput,
                    "reset targets an unregistered gap",
                )
            })?;
        let seq = gap.commit_seq.0;
        if !self
            .reset_records
            .iter()
            .any(|item| item.publish_key == publish_key)
        {
            self.reset_records.push(GapResetRecorded {
                publish_key: publish_key.to_string(),
                reset_required_through: seq,
            });
        }
        // 只有缺口恰为下一个连续位置时，已处理前缀才越过它。
        if self.checkpoint.processed_prefix.checked_add(1) == Some(seq) {
            self.checkpoint.processed_prefix = seq;
        }
        self.recompute_public(self.checkpoint.processed_prefix);
        Ok(())
    }

    /// 该 publish_key 是否已登记 reset。
    pub fn is_reset_recorded(&self, publish_key: &str) -> bool {
        self.reset_records
            .iter()
            .any(|item| item.publish_key == publish_key)
    }
}

/// 发布状态持久化接缝。
pub trait PublishStateStore: Send + Sync {
    /// 读取一个 Turn 的发布状态；缺省返回空状态。
    fn load(&self, turn_id: &TurnId) -> Result<PublishState, KernelError>;
    /// 原子保存一个 Turn 的完整发布状态。
    fn save(&self, state: &PublishState) -> Result<(), KernelError>;
}

/// 持久 SQLite 发布状态存储（与 PR-4 RunStore 同一引擎约定）。
pub struct SqlitePublishStateStore {
    connection: Mutex<Connection>,
}

impl SqlitePublishStateStore {
    /// 打开（或创建）持久发布状态库。
    pub fn open(path: impl AsRef<Path>) -> Result<Self, KernelError> {
        let connection = Connection::open(path).map_err(map_sqlite)?;
        Self::initialize(connection)
    }

    /// 私有内存库（测试用）。
    pub fn open_in_memory() -> Result<Self, KernelError> {
        let connection = Connection::open_in_memory().map_err(map_sqlite)?;
        Self::initialize(connection)
    }

    fn initialize(connection: Connection) -> Result<Self, KernelError> {
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS publish_state (
                    turn_id TEXT PRIMARY KEY,
                    schema_version INTEGER NOT NULL,
                    state_json TEXT NOT NULL
                );",
            )
            .map_err(map_sqlite)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, KernelError> {
        self.connection.lock().map_err(|_| {
            KernelError::new(
                KernelErrorCode::Internal,
                "publish state connection lock is poisoned",
            )
        })
    }
}

fn map_sqlite(_cause: rusqlite::Error) -> KernelError {
    KernelError::new(KernelErrorCode::Unavailable, "publish state engine failed")
}

impl PublishStateStore for SqlitePublishStateStore {
    fn load(&self, turn_id: &TurnId) -> Result<PublishState, KernelError> {
        let guard = self.lock()?;
        let mut statement = guard
            .prepare("SELECT state_json FROM publish_state WHERE turn_id = ?1")
            .map_err(map_sqlite)?;
        let mut rows = statement.query([turn_id.as_str()]).map_err(map_sqlite)?;
        match rows.next().map_err(map_sqlite)? {
            Some(row) => {
                let json: String = row.get(0).map_err(map_sqlite)?;
                serde_json::from_str(&json).map_err(|_| {
                    KernelError::new(KernelErrorCode::Internal, "publish state record is corrupt")
                })
            }
            None => Ok(PublishState::new(turn_id.clone())),
        }
    }

    fn save(&self, state: &PublishState) -> Result<(), KernelError> {
        let json = serde_json::to_string(state).map_err(|_| {
            KernelError::new(
                KernelErrorCode::Internal,
                "publish state serialization failed",
            )
        })?;
        let guard = self.lock()?;
        guard
            .execute(
                "INSERT INTO publish_state (turn_id, schema_version, state_json)
                 VALUES (?1, 1, ?2)
                 ON CONFLICT(turn_id) DO UPDATE SET
                   schema_version = excluded.schema_version,
                   state_json = excluded.state_json",
                rusqlite::params![state.checkpoint.turn_id.as_str(), json],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }
}

/// 缺口原因分类：保留超窗／同键异文／拒绝的稳定语义。
pub fn gap_reason(code: KernelErrorCode) -> PublicationGapReason {
    match code {
        KernelErrorCode::PublishWindowExpired => PublicationGapReason::DedupWindowExpired,
        KernelErrorCode::PublishKeyConflict => PublicationGapReason::SameKeyDifferentPayload,
        _ => PublicationGapReason::PublicationRejected,
    }
}

/// 缺口检测时间戳（候选 RFC 3339 毫秒约定）。
pub fn now_timestamp() -> Timestamp {
    Timestamp(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}
