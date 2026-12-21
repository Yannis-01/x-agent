//! `server.reload` 在扩展 sidecar 上的行为：只回应 `extensions` 类型，重新扫描
//! 旧扩展，登记新增的入口并注销消失的入口，期间不拉起单元。

use codeagent_compatibility_plugin_host_manager::{
    SidecarBridge, SidecarError, SidecarPolicy, SidecarReader, SidecarTransport, SidecarWriter,
};
use codeagent_plugin_ecosystem_compatibility::{
    COMPONENT_ID, DiscoverySources, ExtensionSidecarConfig, ExtensionSidecarPlugin,
};
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_sdk_integration::sse_event_bus::{SseEventBusConfig, SseEventBusPlugin};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_plugin_sdk::{DispatchMode, EventRouting, PreparedPlugin, Runtime};
use core_runtime_services::server_lifecycle::{
    ReloadPartResult, ReloadRequested, ReloadScope, ReloadType,
};
use external_wire::boundary as wire;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;
use tokio::runtime::Handle;
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tool_execution_contracts::ToolAuthority;

/// 永远离线、记录连接次数的传输层：重载不应拉起单元。
struct OfflineTransport {
    connects: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl SidecarTransport for OfflineTransport {
    async fn connect(
        &self,
    ) -> Result<(Box<dyn SidecarReader>, Box<dyn SidecarWriter>), SidecarError> {
        self.connects
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (_sender, receiver) = unbounded_channel();
        Ok((
            Box::new(OfflineReader {
                receiver: AsyncMutex::new(receiver),
            }),
            Box::new(OfflineWriter),
        ))
    }

    async fn shutdown(&self) -> Result<(), SidecarError> {
        Ok(())
    }
}

struct OfflineReader {
    receiver: AsyncMutex<UnboundedReceiver<String>>,
}

#[async_trait::async_trait]
impl SidecarReader for OfflineReader {
    async fn recv(&mut self) -> Result<Option<wire::ReadFrame>, SidecarError> {
        Ok(self
            .receiver
            .lock()
            .await
            .recv()
            .await
            .map(|line| wire::ReadFrame::Line(line.into_bytes())))
    }
}

struct OfflineWriter;

#[async_trait::async_trait]
impl SidecarWriter for OfflineWriter {
    async fn send(&mut self, _: &str) -> Result<(), SidecarError> {
        Ok(())
    }
}

/// 在线、可按开关拒绝 `plugin/unload` 的传输层：单元就绪时卸载要先经它确认。
struct OnlineTransport {
    incoming: Arc<AsyncMutex<Option<tokio::sync::mpsc::UnboundedSender<String>>>>,
    fail_unload: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait::async_trait]
impl SidecarTransport for OnlineTransport {
    async fn connect(
        &self,
    ) -> Result<(Box<dyn SidecarReader>, Box<dyn SidecarWriter>), SidecarError> {
        let (sender, receiver) = unbounded_channel();
        *self.incoming.lock().await = Some(sender.clone());
        Ok((
            Box::new(OfflineReader {
                receiver: AsyncMutex::new(receiver),
            }),
            Box::new(OnlineWriter {
                sender,
                fail_unload: Arc::clone(&self.fail_unload),
            }),
        ))
    }

    async fn shutdown(&self) -> Result<(), SidecarError> {
        self.incoming.lock().await.take();
        Ok(())
    }
}

struct OnlineWriter {
    sender: tokio::sync::mpsc::UnboundedSender<String>,
    fail_unload: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait::async_trait]
impl SidecarWriter for OnlineWriter {
    async fn send(&mut self, frame: &str) -> Result<(), SidecarError> {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(frame) else {
            return Ok(());
        };
        let Some(id) = value["id"].as_u64() else {
            return Ok(());
        };
        let reply = match value["method"].as_str() {
            Some("unit/initialize") => serde_json::json!({
                "jsonrpc": "2.0", "id": id,
                "result": {
                    "protocolVersion": wire::PROTOCOL_VERSION,
                    "adapters": [{"ecosystem": "codeagent", "status": "ok"}],
                    "methods": wire::METHODS.iter().map(|spec| spec.name).collect::<Vec<_>>(),
                    "isolation": {"envFiltered": true, "channel": "application-port"}
                }
            })
            .to_string(),
            Some("plugin/load") => {
                let plugin_id = &value["params"]["pluginId"];
                let manifest = serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "manifest/report",
                    "params": {
                        "pluginId": plugin_id,
                        "hooks": [], "tools": [], "commands": [], "subscriptions": []
                    }
                })
                .to_string();
                let _ = self.sender.send(manifest);
                serde_json::json!({
                    "jsonrpc": "2.0", "id": id,
                    "result": {"pluginId": plugin_id, "loadSeq": 1}
                })
                .to_string()
            }
            Some("plugin/unload") if self.fail_unload.load(std::sync::atomic::Ordering::SeqCst) => {
                serde_json::json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32000, "message": "plugin/unload rejected"}
                })
                .to_string()
            }
            Some("plugin/unload") | Some("unit/shutdown") => serde_json::json!({
                "jsonrpc": "2.0", "id": id, "result": {}
            })
            .to_string(),
            _ => return Ok(()),
        };
        let _ = self.sender.send(reply);
        Ok(())
    }
}

fn bridge(connects: Arc<std::sync::atomic::AtomicUsize>) -> SidecarBridge {
    let mut policy = SidecarPolicy::new("node", "entry.mjs", "workspace");
    policy.init_timeout = std::time::Duration::from_secs(1);
    policy.request_timeout = std::time::Duration::from_millis(200);
    SidecarBridge::new(policy, Arc::new(OfflineTransport { connects }))
}

async fn mount(data_dir: &Path) -> (Runtime, SidecarBridge, Arc<std::sync::atomic::AtomicUsize>) {
    let connects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sidecar = bridge(Arc::clone(&connects));
    let runtime = mount_with(data_dir, sidecar.clone()).await;
    (runtime, sidecar, connects)
}

async fn mount_with(data_dir: &Path, sidecar: SidecarBridge) -> Runtime {
    let authority = Arc::new(ToolAuthority::new());
    let recorder = OperationRecordsHost::new(OperationRecordLimits {
        max_operations: NonZeroUsize::new(16).unwrap(),
        max_active: NonZeroUsize::new(8).unwrap(),
        max_marks: NonZeroUsize::new(4).unwrap(),
        max_query: NonZeroUsize::new(16).unwrap(),
        max_storage_bytes: NonZeroUsize::new(1024 * 1024).unwrap(),
    })
    .unwrap()
    .recorder();
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            ToolRuntimeLimits::default(),
            Handle::current(),
            recorder,
        )
        .unwrap(),
    );
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    context
        .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    context
        .spawn(PreparedPlugin::prepare(SseEventBusPlugin, SseEventBusConfig::default()).unwrap())
        .await
        .unwrap();
    let config = ExtensionSidecarConfig {
        bridge: sidecar.clone(),
        scope: authority.root_scope(),
        workspace: Arc::from(data_dir.to_string_lossy().as_ref()),
        discovery: DiscoverySources::new(data_dir, None),
        legacy_grants: None,
    };
    context
        .spawn(PreparedPlugin::prepare(ExtensionSidecarPlugin, config).unwrap())
        .await
        .unwrap();
    runtime
}

fn write(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join("extensions").join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "export {}\n").unwrap();
    path
}

/// 像 Bootstrap 一样派发一次重载，返回订阅者的结果。
async fn reload(runtime: &Runtime, target: ReloadType) -> Vec<ReloadPartResult> {
    runtime
        .context()
        .with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<ReloadRequested>(
            DispatchMode::Parallel,
            ReloadRequested {
                reload_id: "reload-test".to_owned(),
                scope: ReloadScope::All,
                target,
                directory: None,
                workspace: None,
            },
        )
        .unwrap()
        .collect()
        .await
        .unwrap()
}

#[tokio::test]
async fn extensions_reload_registers_new_and_unregisters_missing_entries() {
    let data = TempDir::new().unwrap();
    let first = write(data.path(), "first.ts");
    let second = write(data.path(), "second.ts");
    let (runtime, sidecar, connects) = mount(data.path()).await;
    // 挂载只建桥，不登记：按宿主的做法先登记两个旧扩展。
    for (id, entry) in [("first@local", &first), ("second@local", &second)] {
        sidecar
            .register_plugin(
                codeagent_plugin_ecosystem_compatibility::discovery::load_request(
                    entry,
                    data.path().to_str().unwrap(),
                    id.to_owned(),
                ),
            )
            .await
            .unwrap();
    }
    assert_eq!(sidecar.registered_plugin_ids().await.len(), 2);

    // 一个扩展消失。
    std::fs::remove_file(&second).unwrap();

    let results = reload(&runtime, ReloadType::Extensions).await;
    assert_eq!(
        results.len(),
        1,
        "exactly one participant answers extensions"
    );
    let result = &results[0];
    assert_eq!(result.success, 1, "{result:?}");
    assert_eq!(result.failed, 0, "{result:?}");
    assert!(result.errors.is_empty(), "{:?}", result.errors);

    let ids = sidecar.registered_plugin_ids().await;
    assert_eq!(ids, ["first@local"], "the missing entry is unregistered");
    assert_eq!(
        connects.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "reload must not start the unit"
    );
}

#[tokio::test]
async fn extensions_reload_reports_an_unload_that_the_unit_rejects() {
    let data = TempDir::new().unwrap();
    let first = write(data.path(), "first.ts");
    let second = write(data.path(), "second.ts");
    let fail_unload = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut policy = SidecarPolicy::new("node", "entry.mjs", "workspace");
    policy.init_timeout = std::time::Duration::from_secs(1);
    policy.request_timeout = std::time::Duration::from_millis(200);
    policy.idle_exit = None;
    let sidecar = SidecarBridge::new(
        policy,
        Arc::new(OnlineTransport {
            incoming: Arc::new(AsyncMutex::new(None)),
            fail_unload: Arc::clone(&fail_unload),
        }),
    );
    let runtime = mount_with(data.path(), sidecar.clone()).await;
    for (id, entry) in [("first@local", &first), ("second@local", &second)] {
        sidecar
            .register_plugin(
                codeagent_plugin_ecosystem_compatibility::discovery::load_request(
                    entry,
                    data.path().to_str().unwrap(),
                    id.to_owned(),
                ),
            )
            .await
            .unwrap();
    }
    // 单元就绪并装载两个插件，卸载才会经单元确认。
    sidecar.ensure_ready().await.unwrap();
    for id in ["first@local", "second@local"] {
        sidecar
            .load_plugin(
                codeagent_plugin_ecosystem_compatibility::discovery::load_request(
                    &first,
                    data.path().to_str().unwrap(),
                    id.to_owned(),
                ),
            )
            .await
            .unwrap();
    }
    std::fs::remove_file(&second).unwrap();
    fail_unload.store(true, std::sync::atomic::Ordering::SeqCst);

    let results = reload(&runtime, ReloadType::Extensions).await;
    let result = &results[0];
    assert_eq!(result.success, 0, "{result:?}");
    assert_eq!(result.failed, 1, "{result:?}");
    assert_eq!(result.errors.len(), 1, "{result:?}");
    assert!(
        result.errors[0].contains("second@local"),
        "the error names the entry that could not be unregistered: {:?}",
        result.errors
    );
    // 卸载失败时保留登记，下一次重载或单元重启再试。
    let mut ids = sidecar.registered_plugin_ids().await;
    ids.sort();
    assert_eq!(ids, ["first@local", "second@local"]);
}

#[tokio::test]
async fn extensions_reload_registers_an_entry_added_after_mount() {
    let data = TempDir::new().unwrap();
    let first = write(data.path(), "first.ts");
    let (runtime, sidecar, _connects) = mount(data.path()).await;
    // 挂载时宿主已登记 first；late 是挂载之后才出现的扩展。
    sidecar
        .register_plugin(
            codeagent_plugin_ecosystem_compatibility::discovery::load_request(
                &first,
                data.path().to_str().unwrap(),
                "first@local".to_owned(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(sidecar.registered_plugin_ids().await, ["first@local"]);

    // 挂载之后才出现的扩展。
    write(data.path(), "late.ts");

    let results = reload(&runtime, ReloadType::Extensions).await;
    let result = &results[0];
    assert_eq!(result.success, 1, "{result:?}");
    assert_eq!(result.failed, 0, "{result:?}");
    assert_eq!(
        sidecar.registered_plugin_ids().await,
        ["first@local", "late@local"]
    );
}

#[tokio::test]
async fn the_listener_only_answers_the_extensions_type() {
    let data = TempDir::new().unwrap();
    write(data.path(), "first.ts");
    let (runtime, sidecar, _connects) = mount(data.path()).await;
    write(data.path(), "late.ts");

    for target in [
        ReloadType::Skills,
        ReloadType::Commands,
        ReloadType::Plugins,
    ] {
        let results = reload(&runtime, target).await;
        assert!(
            results.is_empty(),
            "{target:?} must not be answered by the extension sidecar: {results:?}"
        );
    }
    assert!(
        sidecar.registered_plugin_ids().await.is_empty(),
        "other reload types must not touch the registry"
    );

    let results = reload(&runtime, ReloadType::Extensions).await;
    assert_eq!(results.len(), 1);
    assert_eq!(sidecar.registered_plugin_ids().await.len(), 2);
}

#[test]
fn descriptor_stays_the_same() {
    assert_eq!(COMPONENT_ID, "codeagent-extension-sidecar");
}
