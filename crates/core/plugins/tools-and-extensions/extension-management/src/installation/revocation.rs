//! 独立于主库备份的永久撤销证据。已撤销包仅能作为历史验签材料。

use super::filesystem::{
    check_mutation_stop, open_mutation_lock, open_mutation_lock_until, try_open_mutation_lock,
    try_open_shared_mutation_lock,
};
use super::*;
use crate::{PluginManifest, ReplacePolicy};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::sync::{Mutex, MutexGuard, atomic::Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

// 覆盖签名 ZIP 中最多 1 MiB 的 Manifest 及其 JSON 转义和定长审计字段。
const MAX_RECORD_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SQLITE_TIME: i64 = 253_402_300_799;

pub(super) type ObservedRevocations = Mutex<BTreeMap<String, ObservedRevocation>>;

struct RevocationWriteIntent<'a>(&'a AtomicUsize);

impl<'a> RevocationWriteIntent<'a> {
    fn announce(pending: &'a AtomicUsize) -> Self {
        pending.fetch_add(1, Ordering::SeqCst);
        Self(pending)
    }
}

impl Drop for RevocationWriteIntent<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct ObservedRevocation {
    package_sha256: String,
    record_sha256: [u8; 32],
}

impl ObservedRevocation {
    fn new(record: &RevokedPluginVersion, bytes: &[u8]) -> Self {
        Self {
            package_sha256: record.receipt.package_sha256.clone(),
            record_sha256: Sha256::digest(bytes).into(),
        }
    }

    fn is_exact(&self, pin: &PluginPackagePin) -> Result<bool, InstallationError> {
        if self.package_sha256 != pin.package_sha256 {
            return Err(InstallationError::RevocationConflict);
        }
        Ok(true)
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginRevocationMode {
    #[default]
    Standard,
    Emergency,
}

impl PluginRevocationMode {
    fn is_standard(&self) -> bool {
        *self == Self::Standard
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RevokedPluginVersion {
    pub format_version: u32,
    #[serde(default, skip_serializing_if = "PluginRevocationMode::is_standard")]
    pub mode: PluginRevocationMode,
    pub receipt: InstallReceipt,
    pub host_api_range: String,
    pub replace_policy: ReplacePolicy,
    pub state_schema_sha256: Option<String>,
    pub storage_reference: String,
    pub reason: String,
    pub revoked_at_unix_seconds: i64,
}

impl PluginInstallationStore {
    /// 调用方必须持有数据目录实例锁。标记先持久化，再由调用方投影数据库审计。
    pub fn revoke_installed(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        reason: &str,
        trust: &TrustedKeyRing,
    ) -> Result<RevokedPluginVersion, InstallationError> {
        self.revoke(
            plugin_id,
            pin,
            reason,
            trust,
            PluginRevocationMode::Standard,
            None,
        )
        .map(|(record, _)| record)
    }

    /// 由持有实例锁的可信服务协调器写入紧急撤销证据。返回记录及本次是否首次发布。
    pub fn revoke_installed_emergency(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        reason: &str,
        trust: &TrustedKeyRing,
    ) -> Result<(RevokedPluginVersion, bool), InstallationError> {
        self.revoke_installed_emergency_until(plugin_id, pin, reason, trust, || false)
    }

    /// 停机可取消锁等待或尚未原子发布的操作。发布证据后继续同步目录并收束。
    pub fn revoke_installed_emergency_until(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        reason: &str,
        trust: &TrustedKeyRing,
        stop: impl Fn() -> bool,
    ) -> Result<(RevokedPluginVersion, bool), InstallationError> {
        self.revoke(
            plugin_id,
            pin,
            reason,
            trust,
            PluginRevocationMode::Emergency,
            Some(&stop),
        )
    }

    fn revoke(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        reason: &str,
        trust: &TrustedKeyRing,
        mode: PluginRevocationMode,
        stop: Option<&dyn Fn() -> bool>,
    ) -> Result<(RevokedPluginVersion, bool), InstallationError> {
        if !valid_text(plugin_id, 128)
            || !valid_text(&pin.version, 128)
            || !digest_valid(&pin.package_sha256)
            || !valid_text(reason, 256)
        {
            return Err(InstallationError::RevocationConflict);
        }
        ensure_directory(&self.root)?;
        let lock = self.root.join(".activation.lock");
        // 暂停同一安装库的新共享派发，让已有读者退出后撤销获得独占锁。
        // 独占锁先释放，随后清除这次写意图。中断与失败也沿用此顺序。
        let _intent = RevocationWriteIntent::announce(&self.revocation_write_intents);
        let _guard = match stop {
            Some(stop) => open_mutation_lock_until(&lock, stop)?,
            None => open_mutation_lock(&lock)?,
        };
        if let Some(record) = self.revocation(plugin_id, &pin.version)? {
            if record.receipt.package_sha256 != pin.package_sha256
                || record.reason != reason
                || record.mode != mode
            {
                return Err(InstallationError::RevocationConflict);
            }
            sync_directory(&self.root)?;
            return Ok((record, false));
        }

        let path = self.version_path(plugin_id, &pin.version);
        // 撤销只要求旧包验签。当前宿主升级造成的不兼容不能阻止永久撤销。
        let (package, receipt) = self.inspect_signed_installation(&path, trust)?;
        if receipt.plugin_id != plugin_id
            || receipt.version != pin.version
            || receipt.package_sha256 != pin.package_sha256
        {
            return Err(InstallationError::RevocationConflict);
        }
        let manifest = &package.plugin().manifest;
        let revoked_at_unix_seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|time| i64::try_from(time.as_secs()).ok())
            .filter(|time| *time > 0 && *time <= MAX_SQLITE_TIME)
            .ok_or(InstallationError::InvalidRevocation)?;
        let record = RevokedPluginVersion {
            format_version: 1,
            mode,
            receipt,
            host_api_range: crate::version_range::parse_range(&manifest.host_api_range)
                .map_err(|_| InstallationError::InvalidRevocation)?
                .to_string(),
            replace_policy: manifest.replace_policy.clone(),
            state_schema_sha256: package
                .files()
                .find(|(name, _)| *name == manifest.state_schema)
                .map(|(_, bytes)| hex::encode(Sha256::digest(bytes))),
            storage_reference: self.archive_reference(plugin_id, &pin.version),
            reason: reason.to_owned(),
            revoked_at_unix_seconds,
        };
        let bytes = serde_json::to_vec(&record)?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(InstallationError::InvalidRevocation);
        }
        let mut staged = tempfile::Builder::new()
            .prefix(".revocation-")
            .tempfile_in(&self.root)?;
        staged.write_all(&bytes)?;
        staged.as_file().sync_all()?;
        let staged = staged.into_temp_path();
        {
            let observed = ObservedRevocation::new(&record, &bytes);
            let directory_key = self.version_key(plugin_id, &pin.version);
            let mut observations = self.observations()?;
            if let Some(stop) = stop {
                check_mutation_stop(stop)?;
            }
            let destination = self.revocation_path(plugin_id, &pin.version);
            publish_no_replace(&staged, &destination)?;
            // 原子发布已可见。即使目录同步失败，也必须阻止本实例重新装配。
            observations.insert(directory_key, observed);
        }
        sync_directory(&self.root)?;
        Ok((record, true))
    }

    pub fn is_revoked(&self, plugin_id: &str, version: &str) -> Result<bool, InstallationError> {
        self.revocation(plugin_id, version)
            .map(|record| record.is_some())
    }

    /// 仅返回已撤销包的历史签名清单，用于核对既有结果。不会授予装载权限。
    pub fn verified_revoked_manifest(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        trust: &TrustedKeyRing,
    ) -> Result<Option<PluginManifest>, InstallationError> {
        Ok(self
            .inspect_revoked_pin(plugin_id, pin, trust)?
            .map(|package| package.plugin().manifest.clone()))
    }

    pub(super) fn inspect_revoked_pin(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        trust: &TrustedKeyRing,
    ) -> Result<Option<VerifiedPluginPackage>, InstallationError> {
        let Some(record) = self.revocation(plugin_id, &pin.version)? else {
            return Ok(None);
        };
        if record.receipt.package_sha256 != pin.package_sha256 {
            return Err(InstallationError::RevocationConflict);
        }
        // 历史对账不受当前 Host API 版本影响，仍须验签并核对原收据和安装布局。
        let path = self.version_path(plugin_id, &pin.version);
        let (package, receipt) = self.inspect_signed_installation(&path, trust)?;
        if receipt != record.receipt {
            return Err(InstallationError::RevocationConflict);
        }
        Ok(Some(package))
    }

    /// 调用方持有已验签的包标识。账本摘要与装配摘要不一致时拒绝派发。
    pub fn is_dispatch_revoked(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
    ) -> Result<bool, InstallationError> {
        let key = self.version_key(plugin_id, &pin.version);
        if let Some(observed) = self.observations()?.get(&key) {
            return observed.is_exact(pin);
        }
        self.revocation(plugin_id, &pin.version)?
            .map_or(Ok(false), |record| {
                if record.receipt.package_sha256 != pin.package_sha256 {
                    return Err(InstallationError::RevocationConflict);
                }
                Ok(true)
            })
    }

    /// 在撤销账本写入锁内核对已验签的包。宿主应持有锁至本地发布完成。
    pub fn dispatch_publication_permit(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
    ) -> Result<std::fs::File, InstallationError> {
        self.dispatch_permit_with(plugin_id, pin, open_mutation_lock)
    }

    /// 已持有 SQLite 写锁的调用只能尝试安装库锁，避免与持相反锁序的对账互等。
    pub fn try_dispatch_publication_permit(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
    ) -> Result<std::fs::File, InstallationError> {
        self.dispatch_permit_with(plugin_id, pin, try_open_mutation_lock)
    }

    /// 只读派发不等待独占撤销或选版写入。宿主在自己的调用时限内持有共享许可。
    pub fn try_dispatch_read_permit(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
    ) -> Result<std::fs::File, InstallationError> {
        self.check_read_dispatch_priority()?;
        let guard = self.dispatch_permit_with(plugin_id, pin, try_open_shared_mutation_lock)?;
        // 关闭首次检查与取得共享锁之间的竞态。
        self.check_read_dispatch_priority()?;
        Ok(guard)
    }

    fn check_read_dispatch_priority(&self) -> io::Result<()> {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        if self.revocation_write_intents.load(Ordering::SeqCst) != 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(())
    }

    fn dispatch_permit_with(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        lock: impl FnOnce(&Path) -> io::Result<std::fs::File>,
    ) -> Result<std::fs::File, InstallationError> {
        ensure_directory(&self.root)?;
        let guard = lock(&self.root.join(".activation.lock"))?;
        if self.is_dispatch_revoked(plugin_id, pin)? {
            return Err(InstallationError::Revoked);
        }
        Ok(guard)
    }

    /// 启动协调器持有实例锁时读取全部持久证据，再投影可写主库。
    pub fn list_revocations(&self) -> Result<Vec<RevokedPluginVersion>, InstallationError> {
        ensure_directory(&self.root)?;
        let mut expected = self
            .observations()?
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>();
        let mut records = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let Ok(name) = entry?.file_name().into_string() else {
                continue;
            };
            if let Some(key) = name.strip_prefix(".revoked-") {
                let valid = key
                    .strip_prefix(VERSION_DIRECTORY_PREFIX)
                    .is_some_and(digest_valid);
                if !valid {
                    return Err(InstallationError::InvalidRevocation);
                }
                records.push(
                    self.revocation_for_key(key)?
                        .ok_or(InstallationError::InvalidRevocation)?,
                );
                expected.remove(key);
            }
        }
        if !expected.is_empty() {
            return Err(InstallationError::InvalidRevocation);
        }
        records.sort_unstable_by(|left, right| {
            (&left.receipt.plugin_id, &left.receipt.version)
                .cmp(&(&right.receipt.plugin_id, &right.receipt.version))
        });
        Ok(records)
    }

    pub(super) fn require_not_revoked(
        &self,
        plugin_id: &str,
        version: &str,
    ) -> Result<(), InstallationError> {
        let key = self.version_key(plugin_id, version);
        let already_observed = self.observations()?.contains_key(&key);
        if already_observed || self.is_revoked(plugin_id, version)? {
            return Err(InstallationError::Revoked);
        }
        Ok(())
    }

    pub(super) fn revocation(
        &self,
        plugin_id: &str,
        version: &str,
    ) -> Result<Option<RevokedPluginVersion>, InstallationError> {
        ensure_directory(&self.root)?;
        self.revocation_for_key(&self.version_key(plugin_id, version))
    }

    pub(super) fn revocation_for_key(
        &self,
        directory_key: &str,
    ) -> Result<Option<RevokedPluginVersion>, InstallationError> {
        let path = self.root.join(format!(".revoked-{directory_key}"));
        // 损坏、链接和读失败一律阻止装配。仅明确不存在时允许继续验签。
        if !path_exists(&path)? {
            if self.observations()?.contains_key(directory_key) {
                return Err(InstallationError::InvalidRevocation);
            }
            return Ok(None);
        }
        let mut raw = Vec::new();
        open_published_file(&path)?
            .take(MAX_RECORD_BYTES + 1)
            .read_to_end(&mut raw)?;
        if raw.len() as u64 > MAX_RECORD_BYTES {
            return Err(InstallationError::InvalidRevocation);
        }
        let record: RevokedPluginVersion =
            serde_json::from_slice(&raw).map_err(|_| InstallationError::InvalidRevocation)?;
        let id = &record.receipt.plugin_id;
        let version = &record.receipt.version;
        if record.format_version != 1
            || record.receipt.receipt_version != 1
            || !valid_text(id, 128)
            || !valid_text(version, 128)
            || crate::version_range::parse_range(&record.host_api_range).is_err()
            || self.version_key(id, version) != directory_key
            || !digest_valid(&record.receipt.package_sha256)
            || !digest_valid(&record.receipt.signature_sha256)
            || !digest_valid(&record.receipt.manifest_sha256)
            || record
                .state_schema_sha256
                .as_deref()
                .is_some_and(|digest| !digest_valid(digest))
            || record.storage_reference != self.archive_reference(id, version)
            || !valid_text(&record.reason, 256)
            || !(1..=MAX_SQLITE_TIME).contains(&record.revoked_at_unix_seconds)
        {
            return Err(InstallationError::InvalidRevocation);
        }
        // 磁盘回读保留证据校验。内存只维持拒绝，不能冒充丢失的原始收据。
        let observed = ObservedRevocation::new(&record, &raw);
        let mut observations = self.observations()?;
        match observations.entry(directory_key.to_owned()) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(observed);
            }
            std::collections::btree_map::Entry::Occupied(entry) if *entry.get() != observed => {
                return Err(InstallationError::InvalidRevocation);
            }
            std::collections::btree_map::Entry::Occupied(_) => {}
        }
        Ok(Some(record))
    }

    fn observations(
        &self,
    ) -> Result<MutexGuard<'_, BTreeMap<String, ObservedRevocation>>, InstallationError> {
        self.observed_revocations
            .lock()
            .map_err(|_| InstallationError::InvalidRevocation)
    }

    fn revocation_path(&self, plugin_id: &str, version: &str) -> PathBuf {
        self.root
            .join(format!(".revoked-{}", self.version_key(plugin_id, version)))
    }

    fn archive_reference(&self, plugin_id: &str, version: &str) -> String {
        format!(
            "plugins/{}/{ARCHIVE_NAME}",
            self.version_key(plugin_id, version)
        )
    }
}

fn valid_text(value: &str, maximum: usize) -> bool {
    !value.trim().is_empty() && value.len() <= maximum && !value.chars().any(char::is_control)
}

fn digest_valid(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
