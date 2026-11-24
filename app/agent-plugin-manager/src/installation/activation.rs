//! 活动选择在签名安装目录之外单独发布，安装 ZIP 不会切换路由。

use super::filesystem::{
    ensure_directory, open_mutation_lock, open_published_file, publish_replace, sync_directory,
};
use super::{InstallationError, PluginInstallationStore, PluginRevocationMode};
use crate::{
    PluginManifest, ReplacePolicy, RuntimeKind, StateMigration, TrustedKeyRing,
    VerifiedPluginPackage, VerifiedStateSchema,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read, Write},
    path::PathBuf,
};
use thiserror::Error;

const MAX_RECORD_BYTES: u64 = 4 * 1024;
const RECORD_VERSION: u32 = 1;
const INITIAL_RECORD_VERSION: u32 = 2;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PluginPackagePin {
    pub version: String,
    pub package_sha256: String,
}

impl From<&VerifiedPluginPackage> for PluginPackagePin {
    fn from(package: &VerifiedPluginPackage) -> Self {
        Self {
            version: package.plugin().manifest.plugin_version.clone(),
            package_sha256: package.package_sha256().to_owned(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PluginActivation {
    pub revision: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub active: Option<PluginPackagePin>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub previous: Option<PluginPackagePin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_command: Option<PluginActivationProof>,
}

/// 证明管理命令曾在指定 revision 发布，即使 Worker 随后自动回退。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PluginActivationProof {
    pub command_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_sha256: Option<String>,
    pub revision: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub active: Option<PluginPackagePin>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub previous: Option<PluginPackagePin>,
}

/// 已暂存的迁移结果，必须和原管理命令一起写入活动选择。
pub struct PluginActivationMigration<'a> {
    pub command_digest: &'a str,
    pub state_sha256: &'a str,
}

struct ActivationCommand<'a> {
    digest: &'a str,
    state_sha256: Option<&'a str>,
    retained: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ActivationRecord {
    schema_version: u32,
    plugin_id: String,
    selection: PluginActivation,
}

#[derive(Debug, Error)]
pub enum ActivationError {
    #[error("plugin activation changed")]
    Conflict,
    #[error("invalid plugin activation record")]
    InvalidRecord,
    #[error("the installed plugin package digest does not match the pinned digest")]
    DigestMismatch,
    #[error("online replacement requires an allowlisted plugin and matching migration evidence")]
    NotReplaceable,
    #[error("plugin activation storage is unavailable")]
    Io(#[from] io::Error),
    #[error("plugin activation was published, but directory synchronization failed")]
    PublicationUncertain(#[source] io::Error),
    #[error(transparent)]
    Installation(#[from] InstallationError),
}

impl PluginInstallationStore {
    /// 没有记录时使用启动器固定值。记录中的空活动版本表示显式停用。
    pub fn activation(&self, plugin_id: &str) -> Result<Option<PluginActivation>, ActivationError> {
        ensure_directory(&self.root)?;
        let path = self.activation_path(plugin_id)?;
        let file = match open_published_file(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut encoded = Vec::new();
        file.take(MAX_RECORD_BYTES + 1).read_to_end(&mut encoded)?;
        if encoded.len() as u64 > MAX_RECORD_BYTES {
            return Err(ActivationError::InvalidRecord);
        }
        let record: ActivationRecord =
            serde_json::from_slice(&encoded).map_err(|_| ActivationError::InvalidRecord)?;
        let has_valid_revision = match record.schema_version {
            RECORD_VERSION => record.selection.revision > 0,
            INITIAL_RECORD_VERSION => {
                record.selection.revision == 0
                    && record.selection.active.is_some()
                    && record.selection.previous.is_none()
                    && record.selection.last_command.is_none()
            }
            _ => false,
        };
        if !has_valid_revision
            || record.plugin_id != plugin_id
            || record
                .selection
                .active
                .iter()
                .chain(&record.selection.previous)
                .any(|pin| !valid_pin(pin))
            || record.selection.last_command.as_ref().is_some_and(|proof| {
                !valid_digest(&proof.command_digest)
                    || proof
                        .state_sha256
                        .as_deref()
                        .is_some_and(|digest| !valid_digest(digest))
                    || proof.revision == 0
                    || proof.revision > record.selection.revision
                    || (proof.revision == record.selection.revision
                        && (proof.active != record.selection.active
                            || proof.previous != record.selection.previous))
                    || proof
                        .active
                        .iter()
                        .chain(&proof.previous)
                        .any(|pin| !valid_pin(pin))
            })
        {
            return Err(ActivationError::InvalidRecord);
        }
        Ok(Some(record.selection))
    }

    /// 首次管理命令接纳前，记录已在运行的签名 pin。此步骤不切换路由，也不推进 revision。
    pub fn initialize_activation(
        &self,
        plugin_id: &str,
        bootstrap: &PluginPackagePin,
        trust: &TrustedKeyRing,
    ) -> Result<PluginActivation, ActivationError> {
        self.initialize_activation_with(
            plugin_id,
            bootstrap,
            || self.load_pinned(plugin_id, bootstrap, trust).map(drop),
            || Some(()),
        )
    }

    /// 保留首次管理前已紧急撤销的受管 WASI 选版，供显式替换对账。
    pub fn initialize_wasi_activation(
        &self,
        plugin_id: &str,
        bootstrap: &PluginPackagePin,
        trust: &TrustedKeyRing,
    ) -> Result<PluginActivation, ActivationError> {
        self.initialize_wasi_activation_if(plugin_id, bootstrap, trust, || Some(()))
    }

    /// 在首次 WASI 选版落盘前复查应用的服务代次。
    pub fn initialize_wasi_activation_if<Permit>(
        &self,
        plugin_id: &str,
        bootstrap: &PluginPackagePin,
        trust: &TrustedKeyRing,
        allow: impl FnOnce() -> Option<Permit>,
    ) -> Result<PluginActivation, ActivationError> {
        self.initialize_activation_with(
            plugin_id,
            bootstrap,
            || match self.load_pinned(plugin_id, bootstrap, trust) {
                Ok(package) if replaceable_wasi_manifest(&package.plugin().manifest) => Ok(()),
                Ok(_) => Err(ActivationError::NotReplaceable),
                Err(ActivationError::Installation(InstallationError::Revoked)) => self
                    .emergency_wasi_baseline(plugin_id, &bootstrap.version, trust)?
                    .filter(|(pin, manifest)| {
                        pin == bootstrap && replaceable_wasi_manifest(manifest)
                    })
                    .map(drop)
                    .ok_or(ActivationError::NotReplaceable),
                Err(error) => Err(error),
            },
            allow,
        )
    }

    /// 首次管理时允许使用紧急撤销的 Worker 作为历史选版基准。
    pub fn initialize_worker_activation(
        &self,
        plugin_id: &str,
        bootstrap: &PluginPackagePin,
        trust: &TrustedKeyRing,
    ) -> Result<PluginActivation, ActivationError> {
        self.initialize_worker_activation_if(plugin_id, bootstrap, trust, || Some(()))
    }

    /// 在首次 Worker 选版落盘前复查应用的服务代次。
    pub fn initialize_worker_activation_if<Permit>(
        &self,
        plugin_id: &str,
        bootstrap: &PluginPackagePin,
        trust: &TrustedKeyRing,
        allow: impl FnOnce() -> Option<Permit>,
    ) -> Result<PluginActivation, ActivationError> {
        self.initialize_activation_with(
            plugin_id,
            bootstrap,
            || match self.load_pinned(plugin_id, bootstrap, trust) {
                Ok(_) => Ok(()),
                Err(ActivationError::Installation(InstallationError::Revoked)) => self
                    .emergency_worker_baseline(plugin_id, bootstrap, trust)?
                    .map(drop)
                    .ok_or(ActivationError::NotReplaceable),
                Err(error) => Err(error),
            },
            allow,
        )
    }

    fn initialize_activation_with<Permit>(
        &self,
        plugin_id: &str,
        bootstrap: &PluginPackagePin,
        verify: impl FnOnce() -> Result<(), ActivationError>,
        allow: impl FnOnce() -> Option<Permit>,
    ) -> Result<PluginActivation, ActivationError> {
        ensure_directory(&self.root)?;
        let path = self.activation_path(plugin_id)?;
        let _guard = open_mutation_lock(&self.root.join(".activation.lock"))?;
        verify()?;
        if let Some(current) = self.activation(plugin_id)? {
            if current.revision == 0 && current.active.as_ref() == Some(bootstrap) {
                let _permit = allow().ok_or(ActivationError::Conflict)?;
                sync_directory(&self.root)?;
                return Ok(current);
            }
            return Err(ActivationError::Conflict);
        }
        self.write_activation(
            path,
            ActivationRecord {
                schema_version: INITIAL_RECORD_VERSION,
                plugin_id: plugin_id.to_owned(),
                selection: PluginActivation {
                    revision: 0,
                    active: Some(bootstrap.clone()),
                    previous: None,
                    last_command: None,
                },
            },
            allow,
        )
    }

    /// 使用当前信任根重新验证整个 ZIP 及解包布局，再核对选择记录固定的包摘要。
    pub fn load_pinned(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        trust: &TrustedKeyRing,
    ) -> Result<VerifiedPluginPackage, ActivationError> {
        self.require_not_revoked(plugin_id, &pin.version)?;
        self.inspect_compatible_pin(plugin_id, pin, trust)
    }

    // 只在验证持久选版历史时允许读取已撤销包，不从此路径启动进程。
    fn inspect_historical_pin(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        trust: &TrustedKeyRing,
    ) -> Result<VerifiedPluginPackage, ActivationError> {
        if !valid_pin(pin) {
            return Err(ActivationError::InvalidRecord);
        }
        if let Some(package) = self.inspect_revoked_pin(plugin_id, pin, trust)? {
            return Ok(package);
        }
        self.inspect_compatible_pin(plugin_id, pin, trust)
    }

    fn inspect_compatible_pin(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        trust: &TrustedKeyRing,
    ) -> Result<VerifiedPluginPackage, ActivationError> {
        if !valid_pin(pin) {
            return Err(ActivationError::InvalidRecord);
        }
        let package = self.inspect_verified(plugin_id, &pin.version, trust)?;
        if package.package_sha256() != pin.package_sha256 {
            return Err(ActivationError::DigestMismatch);
        }
        Ok(package)
    }

    /// 管理端只可读紧急撤销包的签名清单和摘要，无法从此接口取得可执行工件。
    pub fn emergency_wasi_baseline(
        &self,
        plugin_id: &str,
        version: &str,
        trust: &TrustedKeyRing,
    ) -> Result<Option<(PluginPackagePin, PluginManifest)>, ActivationError> {
        self.emergency_baseline(plugin_id, version, RuntimeKind::Wasm, trust)
    }

    /// 历史清单可校验受管 Worker 的显式替换，调用方无法取得可执行工件。
    pub fn emergency_worker_baseline(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        trust: &TrustedKeyRing,
    ) -> Result<Option<PluginManifest>, ActivationError> {
        Ok(self
            .emergency_baseline(plugin_id, &pin.version, RuntimeKind::Worker, trust)?
            .filter(|(historical, manifest)| {
                historical == pin && manifest.replace_policy == ReplacePolicy::Allowlisted
            })
            .map(|(_, manifest)| manifest))
    }

    fn emergency_baseline(
        &self,
        plugin_id: &str,
        version: &str,
        runtime_kind: RuntimeKind,
        trust: &TrustedKeyRing,
    ) -> Result<Option<(PluginPackagePin, PluginManifest)>, ActivationError> {
        let Some(record) = self.revocation(plugin_id, version)?.filter(|record| {
            record.mode == PluginRevocationMode::Emergency
                && record.receipt.runtime_kind == runtime_kind
        }) else {
            return Ok(None);
        };
        let pin = PluginPackagePin {
            version: record.receipt.version,
            package_sha256: record.receipt.package_sha256,
        };
        let package = self.inspect_historical_pin(plugin_id, &pin, trust)?;
        Ok(Some((pin, package.plugin().manifest.clone())))
    }

    /// 可以核对已撤销版本的历史声明，但不返回可启动工件。
    pub fn historical_state_migration(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        trust: &TrustedKeyRing,
    ) -> Result<StateMigration, ActivationError> {
        let package = self.inspect_historical_pin(plugin_id, pin, trust)?;
        Ok(package.plugin().manifest.state_migration.clone())
    }

    /// 用原签名包的 Schema 核对已提交状态或回执，不能用来恢复该版本路由。
    pub fn historical_state_schema(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        trust: &TrustedKeyRing,
    ) -> Result<VerifiedStateSchema, ActivationError> {
        let package = self.inspect_historical_pin(plugin_id, pin, trust)?;
        VerifiedStateSchema::from_package(&package).map_err(|_| ActivationError::InvalidRecord)
    }

    /// 应用层完成候选健康检查后，以已读选择为前置条件发布新选择。
    pub fn publish_activation(
        &self,
        plugin_id: &str,
        expected: Option<&PluginActivation>,
        bootstrap: Option<&PluginPackagePin>,
        next: Option<&PluginPackagePin>,
        trust: &TrustedKeyRing,
    ) -> Result<PluginActivation, ActivationError> {
        self.publish_activation_if(plugin_id, expected, bootstrap, next, trust, || Some(()))
    }

    /// 自动恢复在持久选版锁内、原子改名前重新核对运行时授权。
    #[allow(clippy::too_many_arguments)]
    pub fn publish_activation_if<Permit>(
        &self,
        plugin_id: &str,
        expected: Option<&PluginActivation>,
        bootstrap: Option<&PluginPackagePin>,
        next: Option<&PluginPackagePin>,
        trust: &TrustedKeyRing,
        allow: impl FnOnce() -> Option<Permit>,
    ) -> Result<PluginActivation, ActivationError> {
        self.publish(plugin_id, expected, bootstrap, next, trust, None, allow)
    }

    /// 把命令摘要、结果选版和新 revision 一次发布到同一记录。
    pub fn publish_activation_with_command(
        &self,
        plugin_id: &str,
        expected: Option<&PluginActivation>,
        bootstrap: Option<&PluginPackagePin>,
        next: Option<&PluginPackagePin>,
        trust: &TrustedKeyRing,
        command_digest: &str,
    ) -> Result<PluginActivation, ActivationError> {
        self.publish_activation_with_command_if(
            plugin_id,
            expected,
            bootstrap,
            next,
            trust,
            command_digest,
            || Some(()),
        )
    }

    /// 在持久选版锁内原子替换前复核候选，命令摘要与新选版一起发布。
    #[allow(clippy::too_many_arguments)]
    pub fn publish_activation_with_command_if<Permit>(
        &self,
        plugin_id: &str,
        expected: Option<&PluginActivation>,
        bootstrap: Option<&PluginPackagePin>,
        next: Option<&PluginPackagePin>,
        trust: &TrustedKeyRing,
        command_digest: &str,
        allow: impl FnOnce() -> Option<Permit>,
    ) -> Result<PluginActivation, ActivationError> {
        if !valid_digest(command_digest) {
            return Err(ActivationError::InvalidRecord);
        }
        self.publish(
            plugin_id,
            expected,
            bootstrap,
            next,
            trust,
            Some(ActivationCommand {
                digest: command_digest,
                state_sha256: None,
                retained: false,
            }),
            allow,
        )
    }

    /// 仅用于应用层已经校验并暂存状态的显式选版。摘要和新选择跨进程原子持久化。
    pub fn publish_activation_with_migration(
        &self,
        plugin_id: &str,
        expected: Option<&PluginActivation>,
        bootstrap: Option<&PluginPackagePin>,
        next: &PluginPackagePin,
        trust: &TrustedKeyRing,
        migration: PluginActivationMigration<'_>,
    ) -> Result<PluginActivation, ActivationError> {
        self.publish_activation_with_migration_if(
            plugin_id,
            expected,
            bootstrap,
            next,
            trust,
            migration,
            || Some(()),
        )
    }

    /// 同时绑定迁移摘要，并在原子替换前复核调用方授权。
    #[allow(clippy::too_many_arguments)]
    pub fn publish_activation_with_migration_if<Permit>(
        &self,
        plugin_id: &str,
        expected: Option<&PluginActivation>,
        bootstrap: Option<&PluginPackagePin>,
        next: &PluginPackagePin,
        trust: &TrustedKeyRing,
        migration: PluginActivationMigration<'_>,
        allow: impl FnOnce() -> Option<Permit>,
    ) -> Result<PluginActivation, ActivationError> {
        if !valid_digest(migration.command_digest) || !valid_digest(migration.state_sha256) {
            return Err(ActivationError::InvalidRecord);
        }
        self.publish(
            plugin_id,
            expected,
            bootstrap,
            Some(next),
            trust,
            Some(ActivationCommand {
                digest: migration.command_digest,
                state_sha256: Some(migration.state_sha256),
                retained: false,
            }),
            allow,
        )
    }

    /// 仅回滚到持久上一个版本或冻结当前版本。摘要标识恢复或停用时固定的状态。
    pub fn publish_activation_with_retained_state(
        &self,
        plugin_id: &str,
        expected: &PluginActivation,
        next: Option<&PluginPackagePin>,
        trust: &TrustedKeyRing,
        evidence: PluginActivationMigration<'_>,
    ) -> Result<PluginActivation, ActivationError> {
        self.publish_activation_with_retained_state_if(
            plugin_id,
            expected,
            next,
            trust,
            evidence,
            || Some(()),
        )
    }

    /// 固定旧状态的回滚或停用沿用同一发布前复核。
    pub fn publish_activation_with_retained_state_if<Permit>(
        &self,
        plugin_id: &str,
        expected: &PluginActivation,
        next: Option<&PluginPackagePin>,
        trust: &TrustedKeyRing,
        evidence: PluginActivationMigration<'_>,
        allow: impl FnOnce() -> Option<Permit>,
    ) -> Result<PluginActivation, ActivationError> {
        if !valid_digest(evidence.command_digest) || !valid_digest(evidence.state_sha256) {
            return Err(ActivationError::InvalidRecord);
        }
        if next.is_some_and(|next| expected.previous.as_ref() != Some(next))
            || (next.is_none() && expected.active.is_none())
        {
            return Err(ActivationError::Conflict);
        }
        self.publish(
            plugin_id,
            Some(expected),
            None,
            next,
            trust,
            Some(ActivationCommand {
                digest: evidence.command_digest,
                state_sha256: Some(evidence.state_sha256),
                retained: true,
            }),
            allow,
        )
    }

    /// 在跨进程发布锁内复验活动与历史管理命令的签名包，锁覆盖调用方的对账事务。
    pub fn with_verified_activation<T>(
        &self,
        plugin_id: &str,
        trust: &TrustedKeyRing,
        inspect: impl FnOnce(Option<&PluginActivation>) -> T,
    ) -> Result<T, ActivationError> {
        ensure_directory(&self.root)?;
        let _guard = open_mutation_lock(&self.root.join(".activation.lock"))?;
        let selection = self.activation(plugin_id)?;
        if let Some(selection) = &selection {
            let mut verified = Vec::new();
            let mut history_uses_migration = false;
            for pin in selection.active.iter().chain(&selection.previous).chain(
                selection
                    .last_command
                    .iter()
                    .flat_map(|proof| proof.active.iter().chain(&proof.previous)),
            ) {
                if !verified.contains(&pin) {
                    let package = self.inspect_historical_pin(plugin_id, pin, trust)?;
                    if let Some(proof) = &selection.last_command
                        && (proof.active.as_ref() == Some(pin)
                            || proof.previous.as_ref() == Some(pin))
                    {
                        history_uses_migration |=
                            package.plugin().manifest.state_migration != StateMigration::None;
                        if proof.state_sha256.is_some() {
                            VerifiedStateSchema::from_package(&package)
                                .map_err(|_| ActivationError::InvalidRecord)?;
                        }
                    }
                    verified.push(pin);
                }
            }
            // 已验签包的迁移声明也约束历史证据，不能省略暂存状态摘要。
            if let Some(proof) = &selection.last_command
                && history_uses_migration != proof.state_sha256.is_some()
            {
                return Err(ActivationError::InvalidRecord);
            }
            // 记录内容已在改名前同步。Unix 再次同步目录后才可确认上次可见的改名。
            sync_directory(&self.root)?;
        }
        Ok(inspect(selection.as_ref()))
    }

    #[allow(clippy::too_many_arguments)]
    fn publish<Permit>(
        &self,
        plugin_id: &str,
        expected: Option<&PluginActivation>,
        bootstrap: Option<&PluginPackagePin>,
        next: Option<&PluginPackagePin>,
        trust: &TrustedKeyRing,
        command: Option<ActivationCommand<'_>>,
        allow: impl FnOnce() -> Option<Permit>,
    ) -> Result<PluginActivation, ActivationError> {
        ensure_directory(&self.root)?;
        let path = self.activation_path(plugin_id)?;
        let _guard = open_mutation_lock(&self.root.join(".activation.lock"))?;
        let current = self.activation(plugin_id)?;
        if current.as_ref() != expected {
            return Err(ActivationError::Conflict);
        }
        let next_package = next
            .map(|pin| self.load_pinned(plugin_id, pin, trust))
            .transpose()?;
        if let Some(current) = &current
            && current.active.as_ref() == next
        {
            return match command {
                None if allow().is_some() => Ok(current.clone()),
                None => Err(ActivationError::Conflict),
                Some(_) => Err(ActivationError::Conflict),
            };
        }
        // 已持久停用时没有当前版本。启动默认值只用于尚未发布过选择的插件。
        let before = match &current {
            Some(current) => current.active.as_ref(),
            None => bootstrap,
        };
        if command.is_some() && before == next {
            return Err(ActivationError::Conflict);
        }
        let mut migration_required = false;
        let has_migration_proof = command
            .as_ref()
            .and_then(|command| command.state_sha256)
            .is_some();
        let retained = command.as_ref().is_some_and(|command| command.retained);
        let previous_package = before
            .map(|pin| self.inspect_historical_pin(plugin_id, pin, trust))
            .transpose()?;
        for package in previous_package.into_iter().chain(next_package) {
            let manifest = &package.plugin().manifest;
            if manifest.replace_policy != ReplacePolicy::Allowlisted {
                return Err(ActivationError::NotReplaceable);
            }
            migration_required |= manifest.state_migration != StateMigration::None;
            if has_migration_proof {
                VerifiedStateSchema::from_package(&package)
                    .map_err(|_| ActivationError::NotReplaceable)?;
            }
        }
        if migration_required != has_migration_proof
            || (migration_required && !retained && (before.is_none() || next.is_none()))
        {
            return Err(ActivationError::NotReplaceable);
        }
        let mut selection = PluginActivation {
            revision: current
                .as_ref()
                .map_or(0, |record| record.revision)
                .checked_add(1)
                .ok_or(ActivationError::InvalidRecord)?,
            active: next.cloned(),
            previous: before.filter(|pin| Some(*pin) != next).cloned(),
            last_command: current
                .as_ref()
                .and_then(|selection| selection.last_command.clone()),
        };
        if let Some(command) = command {
            selection.last_command = Some(PluginActivationProof {
                command_digest: command.digest.into(),
                state_sha256: command.state_sha256.map(str::to_owned),
                revision: selection.revision,
                active: selection.active.clone(),
                previous: selection.previous.clone(),
            });
        }
        let record = ActivationRecord {
            schema_version: RECORD_VERSION,
            plugin_id: plugin_id.to_owned(),
            selection,
        };
        self.write_activation(path, record, allow)
    }

    fn write_activation<Permit>(
        &self,
        path: PathBuf,
        record: ActivationRecord,
        allow: impl FnOnce() -> Option<Permit>,
    ) -> Result<PluginActivation, ActivationError> {
        let encoded = serde_json::to_vec(&record).map_err(|_| ActivationError::InvalidRecord)?;
        let mut staging = tempfile::Builder::new()
            .prefix(".activation-")
            .tempfile_in(&self.root)?;
        staging.write_all(&encoded)?;
        staging.as_file().sync_all()?;
        let staging = staging.into_temp_path();
        let permit = allow().ok_or(ActivationError::Conflict)?;
        publish_replace(&staging, &path)?;
        drop(permit);
        sync_directory(&self.root).map_err(ActivationError::PublicationUncertain)?;
        Ok(record.selection)
    }

    fn activation_path(&self, plugin_id: &str) -> Result<PathBuf, ActivationError> {
        if plugin_id.is_empty() || plugin_id.len() > 128 {
            return Err(ActivationError::InvalidRecord);
        }
        // 插件标识始终作为键值处理，绝不解释为路径。
        let key = hex::encode(Sha256::digest(plugin_id));
        Ok(self.root.join(format!("active-{key}.json")))
    }
}

fn replaceable_wasi_manifest(manifest: &PluginManifest) -> bool {
    manifest.runtime_kind == RuntimeKind::Wasm
        && manifest.replace_policy == ReplacePolicy::Allowlisted
        && manifest.state_migration == StateMigration::None
}

fn valid_pin(pin: &PluginPackagePin) -> bool {
    pin.version.len() <= 128
        && semver::Version::parse(&pin.version).is_ok()
        && valid_digest(&pin.package_sha256)
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
