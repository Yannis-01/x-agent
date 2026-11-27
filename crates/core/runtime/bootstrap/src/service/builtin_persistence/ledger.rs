//! 在主库不可用时仍保留可信内建持久化选版与确认回执。

pub(in crate::service) use codeagent_plugin_session_management::storage::OperatorMaintenanceProof as MaintenanceProof;
use files::LedgerFiles;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;

#[cfg(test)]
#[path = "../../../tests/unit/service/builtin_persistence/ledger/tests.rs"]
mod tests;

mod files;

const LEGACY_VERSION: u8 = 1;
const SHARED_VERSION: u8 = 2;
const CONFIRMATION_TTL_SECONDS: u64 = 60;
const MAX_UNIX_SECONDS: u64 = 253_402_300_799;
// 每次完整停用与恢复固定占三条记录。开始前预留完成恢复所需空间。
const MAX_ENTRIES: usize = 768;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Disable,
    Reattach,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    #[default]
    Sqlite,
    Policy,
    Kernel,
}

impl Target {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::Policy => "policy",
            Self::Kernel => "kernel",
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::service) struct Command<'a> {
    pub target: Target,
    pub action: Action,
    pub request_id: &'a str,
    pub expected_revision: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub(in crate::service) enum State {
    #[default]
    Enabled,
    Disabled {
        #[serde(with = "ProofRecord")]
        proof: MaintenanceProof,
    },
    ReattachPending {
        #[serde(with = "ProofRecord")]
        proof: MaintenanceProof,
    },
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub(in crate::service) struct Selection {
    pub target: Target,
    pub revision: u64,
    #[serde(flatten)]
    pub state: State,
}

#[derive(Serialize)]
pub struct Preview {
    pub token: String,
    pub expires_at_unix_seconds: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(remote = "MaintenanceProof", deny_unknown_fields)]
struct ProofRecord {
    revision: u64,
    digest: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Commitment {
    action: Action,
    request_id: String,
    expected_revision: u64,
    #[serde(with = "ProofRecord")]
    proof: MaintenanceProof,
    token_digest: String,
    // 旧条目原样序列化，保留 v1 文件和历史见证摘要。
    #[serde(
        default,
        deserialize_with = "explicit_target",
        skip_serializing_if = "Option::is_none"
    )]
    target: Option<Target>,
}

impl Commitment {
    fn target(&self) -> Target {
        self.target.unwrap_or_default()
    }

    fn matches(&self, command: Command<'_>, digest: &str) -> bool {
        self.target() == command.target && self.matches_request(command, digest)
    }

    fn matches_request(&self, command: Command<'_>, digest: &str) -> bool {
        self.action == command.action
            && self.request_id == command.request_id
            && self.expected_revision == command.expected_revision
            && equal_digest(&self.token_digest, digest)
    }

    fn is_valid(&self) -> bool {
        valid_request(&self.request_id)
            && valid_proof(&self.proof)
            && valid_digest(&self.token_digest)
    }

    fn selection(&self) -> Selection {
        Selection {
            target: self.target(),
            revision: self.expected_revision + 1,
            state: match self.action {
                Action::Disable => State::Disabled {
                    proof: self.proof.clone(),
                },
                Action::Reattach => State::ReattachPending {
                    proof: self.proof.clone(),
                },
            },
        }
    }

    fn may_follow(&self, previous: &Selection, target: Target) -> bool {
        self.expected_revision == previous.revision
            && match (&previous.state, self.action) {
                (State::Enabled, Action::Disable) => true,
                (State::Disabled { proof }, Action::Reattach) => {
                    previous.target == target && &self.proof == proof
                }
                _ => false,
            }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    commitment: Commitment,
    issued_at: u64,
    expires_at: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Entry {
    Confirmed {
        commitment: Commitment,
    },
    Reattached {
        expected_revision: u64,
        #[serde(with = "ProofRecord")]
        proof: MaintenanceProof,
    },
    ReattachedVerified {
        expected_revision: u64,
        #[serde(with = "ProofRecord")]
        proof: MaintenanceProof,
        #[serde(
            default,
            deserialize_with = "explicit_target",
            skip_serializing_if = "Option::is_none"
        )]
        target: Option<Target>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    version: u8,
    entries: Vec<Entry>,
    pending: Option<Pending>,
}

impl Payload {
    fn empty() -> Self {
        Self {
            version: LEGACY_VERSION,
            entries: Vec::new(),
            pending: None,
        }
    }

    fn validate(&self) -> io::Result<Selection> {
        if !matches!(self.version, LEGACY_VERSION | SHARED_VERSION)
            || self.entries.len() > MAX_ENTRIES
        {
            return Err(invalid_data());
        }
        let mut current = Selection::default();
        let mut requests = BTreeSet::new();
        let mut explicit_targets = false;
        for entry in &self.entries {
            current = match entry {
                Entry::Confirmed { commitment } => {
                    let valid_target = match commitment.target {
                        None => !explicit_targets,
                        Some(target) => {
                            self.version == SHARED_VERSION
                                && (explicit_targets || target != Target::Sqlite)
                        }
                    };
                    if !valid_target
                        || !commitment.is_valid()
                        || !commitment.may_follow(&current, commitment.target())
                        || !requests.insert(commitment.request_id.as_str())
                    {
                        return Err(invalid_data());
                    }
                    explicit_targets |= commitment.target.is_some();
                    commitment.selection()
                }
                Entry::Reattached {
                    expected_revision,
                    proof,
                } if !explicit_targets
                    && pending_matches(&current, Target::Sqlite, *expected_revision, proof) =>
                {
                    enabled(*expected_revision + 1)
                }
                Entry::ReattachedVerified {
                    expected_revision,
                    proof,
                    target,
                } if target.is_some() == explicit_targets
                    && pending_matches(
                        &current,
                        target.unwrap_or_default(),
                        *expected_revision,
                        proof,
                    ) =>
                {
                    enabled(*expected_revision + 1)
                }
                _ => return Err(invalid_data()),
            };
        }
        if (self.version == SHARED_VERSION) != explicit_targets
            || self.pending.as_ref().is_some_and(|pending| {
                pending.commitment.target.is_some() != explicit_targets
                    || !pending.commitment.is_valid()
                    || !pending
                        .commitment
                        .may_follow(&current, pending.commitment.target())
                    || requests.contains(pending.commitment.request_id.as_str())
                    || expiry(pending.issued_at) != Some(pending.expires_at)
            })
        {
            return Err(invalid_data());
        }
        Ok(current)
    }

    fn receipt(&self, request_id: &str) -> Option<&Commitment> {
        self.entries.iter().find_map(|entry| match entry {
            Entry::Confirmed { commitment } if commitment.request_id == request_id => {
                Some(commitment)
            }
            _ => None,
        })
    }

    fn reattachment_position(&self, witness: &str) -> io::Result<usize> {
        for (position, entry) in self.entries.iter().enumerate().rev() {
            if matches!(entry, Entry::ReattachedVerified { .. })
                && self.reattachment_digest(position)? == witness
            {
                return Ok(position);
            }
        }
        // 见证已发布但找不到对应历史，表示账本缺失或回退。拒绝跨越该断点。
        Err(invalid_data())
    }

    fn reattachment_digest(&self, position: usize) -> io::Result<String> {
        let previous = position
            .checked_sub(1)
            .and_then(|previous| self.entries.get(previous));
        let (
            Some(Entry::Confirmed { commitment }),
            Some(entry @ Entry::ReattachedVerified { target, .. }),
        ) = (previous, self.entries.get(position))
        else {
            return Err(invalid_data());
        };
        if commitment.action != Action::Reattach || commitment.target != *target {
            return Err(invalid_data());
        }
        // 绑定确认请求和随机令牌的摘要，区分从相同修订和维护证明分叉的记录。
        Ok(digest(&serde_json::to_vec(&(commitment, entry))?))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FileRecord {
    payload: Payload,
    sha256: String,
}

/// 所有写入及其调用前后的数据库证明核对共用数据目录实例锁。
pub(in crate::service) struct Ledger {
    files: LedgerFiles,
}

impl Ledger {
    pub(in crate::service) fn new(data_dir: &Path) -> Self {
        Self {
            files: LedgerFiles::new(data_dir),
        }
    }

    pub(in crate::service) fn read(&self) -> io::Result<Selection> {
        self.load().map(|(_, selection)| selection)
    }

    pub(in crate::service) fn confirmed_receipt(
        &self,
        target: Target,
        action: Action,
        request_id: &str,
    ) -> io::Result<Option<Selection>> {
        if !valid_request(request_id) {
            return Err(conflict());
        }
        let (payload, _) = self.load()?;
        let Some(receipt) = payload.receipt(request_id) else {
            return Ok(None);
        };
        if receipt.action != action || receipt.target() != target {
            return Err(conflict());
        }
        // 沿用确认重放的持久边界。这里只补目录同步，不会写回账本或查询主库。
        self.files.sync()?;
        Ok(Some(receipt.selection()))
    }

    pub(in crate::service) fn preview(
        &self,
        command: Command<'_>,
        proof: &MaintenanceProof,
    ) -> io::Result<Preview> {
        self.preview_at(command, proof, now()?)
    }

    fn preview_at(
        &self,
        command: Command<'_>,
        proof: &MaintenanceProof,
        timestamp: u64,
    ) -> io::Result<Preview> {
        let (mut payload, current) = self.load()?;
        let reserved = match command.action {
            Action::Disable => 3,
            Action::Reattach => 2,
        };
        if payload.entries.len() + reserved > MAX_ENTRIES
            || payload.receipt(command.request_id).is_some()
            || !valid_request(command.request_id)
            || !valid_proof(proof)
        {
            return Err(conflict());
        }
        let expires_at = expiry(timestamp).ok_or_else(conflict)?;
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(io::Error::other)?;
        let token = hex::encode(random);
        let commitment = Commitment {
            action: command.action,
            request_id: command.request_id.to_owned(),
            expected_revision: command.expected_revision,
            proof: proof.clone(),
            // v1 的未确认记录没有目标字段，非 SQLite 目标只绑定在摘要域中。
            token_digest: confirmation_digest(command.target, &token),
            target: (payload.version == SHARED_VERSION).then_some(command.target),
        };
        if !commitment.may_follow(&current, command.target) {
            return Err(conflict());
        }
        // 只保留当前修订的一条未确认命令。再次预览会轮换令牌。
        payload.pending = Some(Pending {
            commitment,
            issued_at: timestamp,
            expires_at,
        });
        self.save(payload)?;
        Ok(Preview {
            token,
            expires_at_unix_seconds: expires_at,
        })
    }

    /// 回放已确认命令无需再次打开主库，返回原始提交对应的选版。
    pub(in crate::service) fn replay(
        &self,
        command: Command<'_>,
        token: &str,
    ) -> io::Result<Option<Selection>> {
        let token_digest = digest_confirmation(command, token)?;
        let (payload, _) = self.load()?;
        self.receipt(&payload, command, &token_digest)
    }

    pub(in crate::service) fn confirm(
        &self,
        command: Command<'_>,
        proof: &MaintenanceProof,
        token: &str,
    ) -> io::Result<Selection> {
        self.confirm_at(command, proof, token, now()?)
    }

    fn confirm_at(
        &self,
        command: Command<'_>,
        proof: &MaintenanceProof,
        token: &str,
        timestamp: u64,
    ) -> io::Result<Selection> {
        let token_digest = digest_confirmation(command, token)?;
        let (mut payload, current) = self.load()?;
        if let Some(receipt) = self.receipt(&payload, command, &token_digest)? {
            return Ok(receipt);
        }
        let legacy = payload.version == LEGACY_VERSION;
        let pending = payload
            .pending
            .take()
            .filter(|pending| {
                pending.issued_at <= timestamp
                    && timestamp < pending.expires_at
                    && &pending.commitment.proof == proof
                    && (legacy || pending.commitment.target() == command.target)
                    && pending.commitment.matches_request(command, &token_digest)
                    && pending.commitment.may_follow(&current, command.target)
            })
            .ok_or_else(conflict)?;
        let mut commitment = pending.commitment;
        if command.target != Target::Sqlite {
            // 首次接受非 SQLite 确认时，同一次账本写入发布版本和目标。
            payload.version = SHARED_VERSION;
        }
        if payload.version == SHARED_VERSION {
            commitment.target = Some(command.target);
        }
        let selection = commitment.selection();
        if payload.entries.is_empty() {
            // 预览已持久化旧选版。首次切换前发布永久见证，任一阶段断电都能按旧选版恢复。
            self.files.ensure_witness()?;
        }
        payload.entries.push(Entry::Confirmed { commitment });
        self.save(payload)?;
        Ok(selection)
    }

    pub(in crate::service) fn complete_reattach(
        &self,
        target: Target,
        expected_revision: u64,
        proof: &MaintenanceProof,
    ) -> io::Result<Selection> {
        let (mut payload, current) = self.load()?;
        let completed = enabled(expected_revision.checked_add(1).ok_or_else(conflict)?);
        if matches!(payload.entries.last(), Some(Entry::ReattachedVerified {
            expected_revision: previous, proof: saved, target: saved_target
        }) if *previous == expected_revision && saved == proof && saved_target.unwrap_or_default() == target)
        {
            if current == completed {
                return Ok(current);
            }
            // 上次可能已替换账本但未完成同步。只有本次重新验证后才继续发布完成见证。
            let witness = payload.reattachment_digest(payload.entries.len() - 1)?;
            self.files.sync()?;
            self.files.publish_reattachment_witness(&witness)?;
            return Ok(completed);
        }
        if matches!(payload.entries.last(), Some(Entry::Reattached {
            expected_revision: previous, proof: saved
        }) if *previous == expected_revision && saved == proof && target == Target::Sqlite)
        {
            self.files.sync()?;
            return Ok(current);
        }
        if !pending_matches(&current, target, expected_revision, proof) {
            return Err(conflict());
        }
        let position = payload.entries.len();
        payload.entries.push(Entry::ReattachedVerified {
            expected_revision,
            proof: proof.clone(),
            target: (payload.version == SHARED_VERSION).then_some(target),
        });
        let witness = payload.reattachment_digest(position)?;
        self.save(payload)?;
        self.files.publish_reattachment_witness(&witness)?;
        Ok(completed)
    }

    fn receipt(
        &self,
        payload: &Payload,
        command: Command<'_>,
        token_digest: &str,
    ) -> io::Result<Option<Selection>> {
        let Some(receipt) = payload.receipt(command.request_id) else {
            return Ok(None);
        };
        if !receipt.matches(command, token_digest) {
            return Err(conflict());
        }
        // 上一次原子替换可见但目录同步失败时，同一命令重放补齐持久边界。
        self.files.sync()?;
        Ok(Some(receipt.selection()))
    }

    #[cfg(test)]
    fn path(&self) -> std::path::PathBuf {
        self.files.path()
    }

    fn load(&self) -> io::Result<(Payload, Selection)> {
        let (witnessed, bytes) = self.files.read()?;
        let completion_witness = self.files.read_reattachment_witness()?;
        let Some(bytes) = bytes else {
            return if witnessed || completion_witness.is_some() {
                Err(invalid_data())
            } else {
                Ok((Payload::empty(), Selection::default()))
            };
        };
        let record: FileRecord = serde_json::from_slice(&bytes).map_err(|_| invalid_data())?;
        let canonical = serde_json::to_vec(&record.payload).map_err(|_| invalid_data())?;
        if !equal_digest(&record.sha256, &digest(&canonical)) {
            return Err(invalid_data());
        }
        let mut selection = record.payload.validate()?;
        if (!witnessed && !record.payload.entries.is_empty())
            || (witnessed && record.payload.entries.is_empty() && record.payload.pending.is_none())
        {
            return Err(invalid_data());
        }
        let completion_position = completion_witness
            .map(|witness| record.payload.reattachment_position(&witness))
            .transpose()?;
        if let Some(Entry::ReattachedVerified {
            expected_revision,
            proof,
            target,
        }) = record.payload.entries.last()
        {
            if completion_position == Some(record.payload.entries.len() - 1) {
                // 见证可见表示账本先完成同步。开机补齐同一目录的同步后再提升选版。
                self.files.sync()?;
            } else {
                if record.payload.pending.is_some() {
                    return Err(invalid_data());
                }
                selection = Selection {
                    target: target.unwrap_or_default(),
                    revision: *expected_revision,
                    state: State::ReattachPending {
                        proof: proof.clone(),
                    },
                };
            }
        }
        Ok((record.payload, selection))
    }

    fn save(&self, payload: Payload) -> io::Result<()> {
        payload.validate()?;
        let sha256 = digest(&serde_json::to_vec(&payload)?);
        let contents = serde_json::to_vec(&FileRecord { payload, sha256 })?;
        self.files.write(&contents)
    }
}

fn enabled(revision: u64) -> Selection {
    Selection {
        revision,
        ..Selection::default()
    }
}

fn explicit_target<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Target>, D::Error> {
    Target::deserialize(deserializer).map(Some)
}

fn pending_matches(
    selection: &Selection,
    target: Target,
    revision: u64,
    proof: &MaintenanceProof,
) -> bool {
    selection.target == target
        && selection.revision == revision
        && matches!(&selection.state, State::ReattachPending { proof: saved } if saved == proof)
}

fn now() -> io::Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .map_err(io::Error::other)
}

fn expiry(timestamp: u64) -> Option<u64> {
    timestamp
        .checked_add(CONFIRMATION_TTL_SECONDS)
        .filter(|expires| timestamp > 0 && *expires <= MAX_UNIX_SECONDS)
}

fn valid_request(value: &str) -> bool {
    value.len() <= 256 && !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn valid_proof(value: &MaintenanceProof) -> bool {
    value.revision > 0 && i64::try_from(value.revision).is_ok() && valid_digest(&value.digest)
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn digest_confirmation(command: Command<'_>, token: &str) -> io::Result<String> {
    if !valid_request(command.request_id) || !valid_digest(token) {
        return Err(conflict());
    }
    Ok(confirmation_digest(command.target, token))
}

fn confirmation_digest(target: Target, token: &str) -> String {
    if target == Target::Sqlite {
        return digest(token.as_bytes());
    }
    let mut hasher = Sha256::new();
    hasher.update(b"codeagent.builtin-persistence.target.v2\0");
    hasher.update(target.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

fn equal_digest(expected: &str, supplied: &str) -> bool {
    bool::from(expected.as_bytes().ct_eq(supplied.as_bytes()))
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn conflict() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "builtin persistence maintenance command conflicts",
    )
}

fn invalid_data() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "builtin persistence ledger is invalid",
    )
}
