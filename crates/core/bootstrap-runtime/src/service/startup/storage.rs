//! 在启动期取得实例资源，并选择可写主库或已验证的只读备份。

use crate::{
    InstalledPluginInventory,
    service::{
        ReasonCode, StatusFile, backup_recovery,
        backup_status::BackupStatus,
        builtin_persistence::{self, PendingReattachment},
        lock_data_dir, report_status,
    },
};
use codeagent_plugin_configuration_and_feature_flags::Storage;
use codeagent_plugin_extension_management::TrustedKeyRing;
use codeagent_plugin_session_management::storage::{SessionDeletionFence, SqliteStore};
use std::{
    fs::{self, File},
    io,
    net::SocketAddr,
    path::Path,
    sync::Arc,
    time::Instant,
};

/// 这些资源要一起交付给启动装配，防止在释放实例锁后继续操作主库。
pub(super) struct StartupStorage {
    pub(super) store: SqliteStore,
    pub(super) verified_backup_recovery_started: Option<Instant>,
    pub(super) instance_lock: File,
    pub(super) status_file: StatusFile,
    pub(super) plugin_inventory: Option<InstalledPluginInventory>,
    pub(super) http_plugin: codeagent_plugin_http_server::HttpServerPlugin,
    pub(super) deletion_fence: SessionDeletionFence,
    pub(super) builtin_reattachment: Option<PendingReattachment>,
}

impl StartupStorage {
    /// 调用方在阻塞池执行此阶段。端口占用会在迁移或恢复写入之前中止。
    pub(super) fn open(
        data_dir: &Path,
        addr: SocketAddr,
        package_trust: Option<TrustedKeyRing>,
        storage: Storage,
        queue_limit: usize,
        snapshot_wake: Arc<tokio::sync::Notify>,
        backup_status: BackupStatus,
    ) -> io::Result<Self> {
        let instance_lock = lock_data_dir(data_dir)?;
        // Stop may commit while an unmanaged launcher is still initializing.
        // Read after the owner lock without taking the lifecycle lock in reverse order.
        if !codeagent_plugin_updates_and_operations::shared_host::status(data_dir)?
            .control
            .desired_running
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "shared host explicitly stopped; use host start",
            ));
        }
        let status_file = StatusFile::new(data_dir);
        let db_dir = data_dir.join("db");
        let database_path = db_dir.join("codeagent.sqlite");
        let backup_directory = data_dir.join("backups");

        // 先检查独立停用记录，避免在本应停用时打开监听或访问插件库与数据库。
        let builtin_reattachment = builtin_persistence::check_startup(data_dir, &database_path)
            .inspect_err(|_| {
                report_status(&status_file, ReasonCode::BuiltinPersistenceUnavailable)
            })?;
        let http_plugin = codeagent_plugin_http_server::HttpServerPlugin::bind(addr)
            .inspect_err(|_| report_status(&status_file, ReasonCode::ListenerUnavailable))?;
        let plugin_inventory = package_trust
            .map(|trust| InstalledPluginInventory::open(data_dir, trust))
            .transpose()
            .map_err(|_| {
                report_status(&status_file, ReasonCode::InvalidConfiguration);
                io::Error::other("could not open installed plugin inventory")
            })?;
        fs::create_dir_all(&db_dir)?;
        let deletion_fence = backup_recovery::open_deletion_fence(&db_dir)
            .inspect_err(|_| report_status(&status_file, ReasonCode::StorageUnavailable))?;

        let read_connections = usize::from(storage.sqlite_read_connections);
        let pending = backup_recovery::pending_backup(&backup_directory)
            .inspect_err(|_| report_status(&status_file, ReasonCode::RecoveryRequiresAttention))?;
        let opened = if pending.is_some() {
            Err(io::Error::other(
                "startup after migration was not confirmed",
            ))
        } else if builtin_reattachment.is_some() {
            // 重挂接的目标必须是已验证的原主库。
            backup_recovery::open_present_primary(
                &database_path,
                read_connections,
                &backup_directory,
            )
        } else {
            backup_recovery::open_startup_primary(
                &database_path,
                read_connections,
                &backup_directory,
                &deletion_fence,
            )
        }
        .and_then(|store| {
            store
                .with_snapshot_thresholds(
                    storage.snapshot_fact_threshold,
                    storage.snapshot_size_threshold_bytes,
                )
                .map_err(io::Error::other)
        })
        .and_then(|store| {
            store
                .with_queue_limit(queue_limit)
                .map_err(io::Error::other)
        })
        .and_then(|store| {
            store
                .with_snapshot_commit_notifier(move || snapshot_wake.notify_one())
                .map_err(io::Error::other)
        });
        let (store, verified_backup_recovery_started) = match opened {
            Ok(store) => {
                deletion_fence
                    .backfill_from_primary(&store)
                    .map_err(io::Error::other)
                    .inspect_err(|_| report_status(&status_file, ReasonCode::StorageUnavailable))?;
                (store, None)
            }
            Err(error) => {
                let reason = if builtin_reattachment.is_some() {
                    ReasonCode::BuiltinPersistenceUnavailable
                } else {
                    ReasonCode::StorageUnavailable
                };
                let started = Instant::now();
                let pending =
                    backup_recovery::pending_backup(&backup_directory).inspect_err(|_| {
                        report_status(&status_file, ReasonCode::RecoveryRequiresAttention)
                    })?;
                let recovered = if let Some(name) = pending {
                    Some(
                        backup_recovery::recover_pending(data_dir, &deletion_fence, &name)
                            .inspect_err(|_| {
                                report_status(&status_file, ReasonCode::RecoveryRequiresAttention)
                            })?,
                    )
                } else if builtin_reattachment.is_none()
                    && backup_recovery::is_recoverable_open_failure(&error)
                {
                    match backup_recovery::recover_with_deletion_fence(data_dir, &deletion_fence) {
                        Ok(recovered) => recovered,
                        Err(failure) => {
                            tracing::warn!(
                                { "error.type" = crate::service::io_error_type(&failure) },
                                "could not open maintenance backup"
                            );
                            None
                        }
                    }
                } else {
                    None
                };
                let Some(recovered) = recovered else {
                    report_status(&status_file, reason);
                    return Err(error);
                };
                // 备份以只读方式接入。原主库及其 WAL 和 SHM 留待检查。
                tracing::info!(
                    completed_at_unix_seconds = recovered.manifest.completed_at_unix_seconds,
                    "using verified backup for maintenance"
                );
                backup_status.record(recovered.manifest);
                (recovered.store, Some(started))
            }
        };
        Ok(Self {
            store,
            verified_backup_recovery_started,
            instance_lock,
            status_file,
            plugin_inventory,
            http_plugin,
            deletion_fence,
            builtin_reattachment,
        })
    }
}
