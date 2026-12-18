//! 从受控运行状态构建诊断白名单。用户字符串只作为摘要输入，正文和路径不参与采集。

use super::{Context, metrics};
use crate::service::worker_health::WorkerHealthView;
use codeagent_plugin_extension_management::{
    HostCompatibility, InstallReceipt, InstalledPluginList, RuntimeKind,
};
use codeagent_plugin_session_management::storage::{SqliteStore, StorageError};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

const MAX_PLUGIN_VERSIONS: usize = 32;

#[derive(Serialize)]
pub(super) struct Snapshot {
    server_version: &'static str,
    host_api: String,
    profile: ProfileView,
    storage: StorageView,
    recovery: RecoveryView,
    plugins: PluginsView,
    metrics: metrics::Report,
}

#[derive(Serialize)]
struct ProfileView {
    name: &'static str,
    revision: Option<u64>,
    schema_version: Option<u32>,
    source_summary_sha256: String,
}

#[derive(Serialize)]
struct StorageView {
    engine: &'static str,
    migration_version: u64,
    schema_version: u64,
}

#[derive(Serialize)]
struct RecoveryView {
    service_state: &'static str,
    startup_scan: Option<crate::persistence::RecoverySummary>,
    last_successful_full_backup_unix_seconds: Option<u64>,
    last_verified_incremental_unix_seconds: Option<u64>,
}

#[derive(Serialize)]
struct PluginsView {
    versions: Vec<PluginView>,
    rejected_count: usize,
    incomplete: bool,
}

#[derive(Serialize)]
struct PluginView {
    plugin_id_sha256: String,
    version_core: Option<[u64; 3]>,
    runtime_kind: RuntimeKind,
    installation: &'static str,
    runtime_state: &'static str,
    runtime_health: Option<WorkerHealthView>,
}

pub(super) fn capture(context: &Context, store: &SqliteStore) -> Result<Snapshot, StorageError> {
    let (full, incremental) = context.backup.diagnostic_times();
    let published = context
        .profile
        .as_ref()
        .map(|publication| publication.current());
    let mut sources = Sha256::new();
    if let Some(snapshot) = &published {
        for source in &snapshot.sources {
            let mut digest = [0_u8; 32];
            if hex::decode_to_slice(&source.sha256, &mut digest).is_ok() {
                sources.update(digest);
            }
        }
    }
    let (listed, incomplete) = match context.inventory.as_ref() {
        Some(inventory) => inventory
            .diagnostic_list(MAX_PLUGIN_VERSIONS)
            .unwrap_or((InstalledPluginList::default(), true)),
        None => (InstalledPluginList::default(), false),
    };
    let observer = tokio::runtime::Handle::current();
    let deadline = Instant::now() + Duration::from_secs(2);
    let versions = listed
        .verified
        .into_iter()
        .map(|item| {
            let (runtime_state, runtime_health) =
                plugin_runtime(context, &observer, deadline, &item.receipt);
            PluginView {
                plugin_id_sha256: hex::encode(Sha256::digest(item.receipt.plugin_id.as_bytes())),
                version_core: numeric_version(&item.receipt.version),
                runtime_kind: item.receipt.runtime_kind,
                installation: "verified",
                runtime_state,
                runtime_health,
            }
        })
        .collect();

    let (schema_version, migration_version) = store.diagnostic_storage_versions()?;
    Ok(Snapshot {
        server_version: crate::build_info::PRODUCT_VERSION,
        host_api: HostCompatibility::default().api_version().to_string(),
        profile: ProfileView {
            name: if published.as_ref().is_some_and(|snapshot| {
                snapshot.profile
                    != codeagent_plugin_configuration_and_feature_flags::Profile::default()
            }) {
                "deployment"
            } else {
                "default"
            },
            revision: published.as_ref().map(|snapshot| snapshot.revision),
            schema_version: published.as_ref().map(|snapshot| snapshot.schema_version),
            source_summary_sha256: hex::encode(sources.finalize()),
        },
        storage: StorageView {
            engine: "sqlite",
            migration_version,
            schema_version,
        },
        recovery: RecoveryView {
            service_state: "ready",
            startup_scan: context.recovery_summary,
            last_successful_full_backup_unix_seconds: full,
            last_verified_incremental_unix_seconds: incremental,
        },
        plugins: PluginsView {
            versions,
            rejected_count: listed.rejected.len(),
            incomplete,
        },
        metrics: context.metrics.snapshot(),
    })
}

fn plugin_runtime(
    context: &Context,
    observer: &tokio::runtime::Handle,
    deadline: Instant,
    receipt: &InstallReceipt,
) -> (&'static str, Option<WorkerHealthView>) {
    if let Some(admin) = context.plugin_admins.get(&receipt.plugin_id) {
        // 状态读取与插件切换共享已有的协调锁。诊断采集只等待统一的小窗口。
        return match observer.block_on(async {
            timeout_at(deadline, admin.observe_runtime(&receipt.plugin_id)).await
        }) {
            Ok(Ok((status, health)))
                if status.active_version.as_deref() == Some(receipt.version.as_str())
                    && status.active_package_sha256.as_deref()
                        == Some(receipt.package_sha256.as_str()) =>
            {
                ("active", health)
            }
            Ok(Ok(_)) => ("not_active", None),
            _ => ("unavailable", None),
        };
    }
    match context
        .fixed_worker
        .as_ref()
        .and_then(|worker| worker.observe(&receipt.plugin_id))
    {
        Some((pin, health))
            if pin.version == receipt.version && pin.package_sha256 == receipt.package_sha256 =>
        {
            ("selected", Some(health))
        }
        Some(_) => ("not_active", None),
        None => ("unmanaged", None),
    }
}

fn numeric_version(version: &str) -> Option<[u64; 3]> {
    let mut numbers = version.split(['-', '+']).next()?.split('.');
    let value = [
        numbers.next()?.parse().ok()?,
        numbers.next()?.parse().ok()?,
        numbers.next()?.parse().ok()?,
    ];
    numbers.next().is_none().then_some(value)
}
