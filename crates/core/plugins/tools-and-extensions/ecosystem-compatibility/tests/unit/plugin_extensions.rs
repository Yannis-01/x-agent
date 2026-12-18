//! 插件扩展脚本的发现、索引、diff 与桥接帧。

use super::*;
use codeagent_compatibility_plugin_host_manager::{
    SidecarError, SidecarPolicy, SidecarReader, SidecarTransport, SidecarWriter,
};
use external_wire::boundary as wire;
use plugin_management_contracts::PluginScope;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// 记录发出的帧、可按需回复的假传输层。
struct RecordingTransport {
    incoming: AsyncMutex<Option<UnboundedSender<String>>>,
    sent: Arc<StdMutex<Vec<String>>>,
    online: bool,
    starts: AtomicUsize,
    fail_load: Arc<AtomicBool>,
    fail_unload: Arc<AtomicBool>,
    tools: bool,
}

impl RecordingTransport {
    fn offline() -> Arc<Self> {
        Arc::new(Self {
            incoming: AsyncMutex::new(None),
            sent: Arc::new(StdMutex::new(Vec::new())),
            online: false,
            starts: AtomicUsize::new(0),
            fail_load: Arc::new(AtomicBool::new(false)),
            fail_unload: Arc::new(AtomicBool::new(false)),
            tools: false,
        })
    }

    fn online() -> Arc<Self> {
        Arc::new(Self {
            incoming: AsyncMutex::new(None),
            sent: Arc::new(StdMutex::new(Vec::new())),
            online: true,
            starts: AtomicUsize::new(0),
            fail_load: Arc::new(AtomicBool::new(false)),
            fail_unload: Arc::new(AtomicBool::new(false)),
            tools: false,
        })
    }

    /// 在线且清单里声明一个 `lookup` 工具。
    fn online_with_tools() -> Arc<Self> {
        Arc::new(Self {
            incoming: AsyncMutex::new(None),
            sent: Arc::new(StdMutex::new(Vec::new())),
            online: true,
            starts: AtomicUsize::new(0),
            fail_load: Arc::new(AtomicBool::new(false)),
            fail_unload: Arc::new(AtomicBool::new(false)),
            tools: true,
        })
    }

    fn frames(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl SidecarTransport for RecordingTransport {
    async fn connect(
        &self,
    ) -> Result<(Box<dyn SidecarReader>, Box<dyn SidecarWriter>), SidecarError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = unbounded_channel();
        *self.incoming.lock().await = Some(sender.clone());
        Ok((
            Box::new(RecordingReader { receiver }),
            Box::new(RecordingWriter {
                sender,
                sent: Arc::clone(&self.sent),
                online: self.online,
                fail_load: Arc::clone(&self.fail_load),
                fail_unload: Arc::clone(&self.fail_unload),
                tools: self.tools,
            }),
        ))
    }

    async fn shutdown(&self) -> Result<(), SidecarError> {
        self.incoming.lock().await.take();
        Ok(())
    }
}

struct RecordingReader {
    receiver: UnboundedReceiver<String>,
}

#[async_trait::async_trait]
impl SidecarReader for RecordingReader {
    async fn recv(&mut self) -> Result<Option<wire::ReadFrame>, SidecarError> {
        Ok(self
            .receiver
            .recv()
            .await
            .map(|line| wire::ReadFrame::Line(line.into_bytes())))
    }
}

struct RecordingWriter {
    sender: UnboundedSender<String>,
    sent: Arc<StdMutex<Vec<String>>>,
    online: bool,
    fail_load: Arc<AtomicBool>,
    fail_unload: Arc<AtomicBool>,
    tools: bool,
}

#[async_trait::async_trait]
impl SidecarWriter for RecordingWriter {
    async fn send(&mut self, frame: &str) -> Result<(), SidecarError> {
        self.sent.lock().unwrap().push(frame.to_owned());
        for response in self.reply(frame) {
            let _ = self.sender.send(response);
        }
        Ok(())
    }
}

impl RecordingWriter {
    /// 在线时按最小握手应答：初始化、装载与卸载各回一帧，并上报空清单。
    fn reply(&self, frame: &str) -> Vec<String> {
        if !self.online {
            return Vec::new();
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(frame) else {
            return Vec::new();
        };
        let Some(id) = value["id"].as_u64() else {
            return Vec::new();
        };
        let reject = |message: &str| {
            vec![
                serde_json::json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32000, "message": message}
                })
                .to_string(),
            ]
        };
        match value["method"].as_str() {
            Some("unit/initialize") => {
                vec![serde_json::json!({
                "jsonrpc": "2.0", "id": id,
                "result": {
                    "protocolVersion": wire::PROTOCOL_VERSION,
                    "adapters": [{"ecosystem": "codeagent", "status": "ok"}],
                    "methods": wire::METHODS.iter().map(|spec| spec.name).collect::<Vec<_>>(),
                    "isolation": {"envFiltered": true, "channel": "application-port"}
                }
            })
            .to_string()]
            }
            Some("plugin/load") if self.fail_load.load(Ordering::SeqCst) => {
                reject("plugin/load rejected")
            }
            Some("plugin/unload") if self.fail_unload.load(Ordering::SeqCst) => {
                reject("plugin/unload rejected")
            }
            Some("plugin/load") => {
                let plugin_id = &value["params"]["pluginId"];
                vec![
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "method": "manifest/report",
                        "params": {
                            "pluginId": plugin_id,
                            "hooks": [],
                            "tools": if self.tools {
                                vec![serde_json::json!({
                                    "name": "lookup",
                                    "description": "Look up",
                                    "parameters": {"type": "object"}
                                })]
                            } else {
                                Vec::new()
                            },
                            "commands": [],
                            "subscriptions": []
                        }
                    })
                    .to_string(),
                    serde_json::json!({
                        "jsonrpc": "2.0", "id": id,
                        "result": {"pluginId": plugin_id, "loadSeq": 1}
                    })
                    .to_string(),
                ]
            }
            Some("plugin/unload") | Some("unit/shutdown") => vec![
                serde_json::json!({
                    "jsonrpc": "2.0", "id": id, "result": {}
                })
                .to_string(),
            ],
            _ => Vec::new(),
        }
    }
}

fn registry(transport: Arc<RecordingTransport>) -> ExtensionRegistry {
    let mut policy = SidecarPolicy::new("node", "entry.mjs", "workspace");
    policy.allowed_entries = Vec::new();
    policy.init_timeout = std::time::Duration::from_secs(1);
    policy.request_timeout = std::time::Duration::from_millis(200);
    ExtensionRegistry::new(SidecarBridge::new(policy, transport), None)
}

fn source(root: &Path, scope: PluginScope, project: Option<&Path>) -> PluginExtensionSource {
    PluginExtensionSource {
        plugin_id: "demo@team".to_owned(),
        plugin: "demo".to_owned(),
        version: "1.0.0".to_owned(),
        marketplace: "team".to_owned(),
        scope,
        project: project.map(Path::to_path_buf),
        root: root.to_path_buf(),
    }
}

fn plugin_root() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("demo");
    std::fs::create_dir_all(root.join("extensions")).unwrap();
    (directory, root)
}

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[tokio::test]
async fn enabled_plugin_extensions_are_registered() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    let registry = registry(RecordingTransport::offline());
    let report = registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;

    assert_eq!(report.registered, 1);
    assert_eq!(report.removed, 0);
    assert_eq!(report.skipped, 0);
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    let entries = registry.entries.lock().await;
    assert_eq!(entries.len(), 1);
    let entry = entries.values().next().unwrap();
    assert!(
        entry
            .plugin_id
            .starts_with("plugin-extension:demo@team:1.0.0:user:"),
        "{}",
        entry.plugin_id
    );
    assert!(entry.plugin_id.ends_with(":extensions/a.ts"));
    assert_eq!(entry.state, EntryState::Registered);
}

#[tokio::test]
async fn plugin_without_extensions_registers_nothing() {
    let (_directory, root) = plugin_root();
    let registry = registry(RecordingTransport::offline());
    let report = registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    assert_eq!(report.registered, 0);
    assert_eq!(report.removed, 0);
    assert_eq!(report.skipped, 0);
    assert!(report.failures.is_empty());
}

#[tokio::test]
async fn plugin_without_extensions_directory_registers_nothing() {
    // 完全不创建 `extensions/`：正常情况，不注册、不报告失败。
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("demo");
    std::fs::create_dir_all(&root).unwrap();
    let registry = registry(RecordingTransport::offline());
    let report = registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;

    assert_eq!(report.registered, 0);
    assert_eq!(report.removed, 0);
    assert_eq!(report.skipped, 0);
    assert!(report.failures.is_empty(), "{:?}", report.failures);
}

#[tokio::test]
async fn nested_scripts_use_relative_paths() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/nested/b.js", "export {}\n");
    let registry = registry(RecordingTransport::offline());
    registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    let entries = registry.entries.lock().await;
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries.keys().next().unwrap().file,
        "extensions/nested/b.js"
    );
}

#[tokio::test]
async fn same_file_name_in_two_plugins_does_not_collide() {
    let (_directory, first) = plugin_root();
    let directory = tempfile::tempdir().unwrap();
    let second = directory.path().join("other");
    std::fs::create_dir_all(second.join("extensions")).unwrap();
    write(&first, "extensions/index.ts", "export {}\n");
    write(&second, "extensions/index.ts", "export {}\n");
    let registry = registry(RecordingTransport::offline());
    let mut other = source(&second, PluginScope::User, None);
    other.plugin = "other".to_owned();
    other.plugin_id = "other@team".to_owned();
    let report = registry
        .reconcile(&[source(&first, PluginScope::User, None), other])
        .await;

    assert_eq!(report.registered, 2);
    let entries = registry.entries.lock().await;
    assert_eq!(entries.len(), 2);
    let ids: std::collections::HashSet<_> = entries.values().map(|e| e.plugin_id.clone()).collect();
    assert_eq!(ids.len(), 2);
}

#[tokio::test]
async fn per_plugin_limit_is_reported() {
    let (_directory, root) = plugin_root();
    for index in 0..257 {
        write(
            &root,
            &format!("extensions/file{index:03}.ts"),
            "export {}\n",
        );
    }
    let registry = registry(RecordingTransport::offline());
    let report = registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    assert_eq!(report.registered, 256);
    assert_eq!(report.skipped, 1);
    assert_eq!(registry.entries.lock().await.len(), 256);
}

#[tokio::test]
async fn depth_limit_is_reported() {
    let (_directory, root) = plugin_root();
    // 第 8 层允许，第 9 层跳过。
    let mut allowed = String::from("extensions");
    for _ in 0..7 {
        allowed.push_str("/d");
    }
    allowed.push_str("/ok.ts");
    write(&root, &allowed, "export {}\n");
    let mut relative = String::from("extensions");
    for _ in 0..9 {
        relative.push_str("/d");
    }
    relative.push_str("/deep.ts");
    write(&root, &relative, "export {}\n");
    let registry = registry(RecordingTransport::offline());
    let report = registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    assert_eq!(report.registered, 1);
    assert_eq!(report.skipped, 1);
}

#[tokio::test]
async fn hidden_and_dependency_directories_are_skipped() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/.hidden/a.ts", "export {}\n");
    write(&root, "extensions/node_modules/b.js", "export {}\n");
    let registry = registry(RecordingTransport::offline());
    let report = registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    assert_eq!(report.registered, 0);
    assert!(registry.entries.lock().await.is_empty());
}

#[tokio::test]
async fn disabled_plugin_extensions_are_removed() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    let registry = registry(RecordingTransport::offline());
    registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    let report = registry.reconcile(&[]).await;
    assert_eq!(report.removed, 1);
    assert!(registry.entries.lock().await.is_empty());
}

#[tokio::test]
async fn version_change_replaces_entries() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    let registry = registry(RecordingTransport::offline());
    registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    let mut next = source(&root, PluginScope::User, None);
    next.version = "1.1.0".to_owned();
    let report = registry.reconcile(&[next]).await;
    assert_eq!(report.removed, 1);
    assert_eq!(report.registered, 1);
}

#[tokio::test]
async fn plugin_id_uses_the_normalized_version() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    let registry = registry(RecordingTransport::offline());
    // 安装记录里的简写版本：ID 必须使用规范化后的 `1.0.0`。
    let mut short = source(&root, PluginScope::User, None);
    short.version = "1.0".to_owned();
    registry.reconcile(&[short]).await;
    let entries = registry.entries.lock().await;
    assert!(
        entries
            .keys()
            .next()
            .unwrap()
            .plugin_id()
            .contains(":1.0.0:"),
        "{}",
        entries.keys().next().unwrap().plugin_id()
    );
}

#[tokio::test]
async fn version_falls_back_for_invalid_versions() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    let registry = registry(RecordingTransport::offline());
    let mut invalid = source(&root, PluginScope::User, None);
    invalid.version = "not-a-version".to_owned();
    registry.reconcile(&[invalid]).await;
    let entries = registry.entries.lock().await;
    assert!(
        entries
            .keys()
            .next()
            .unwrap()
            .plugin_id()
            .contains(":0.0.0:"),
        "{}",
        entries.keys().next().unwrap().plugin_id()
    );
}

#[tokio::test]
async fn prerelease_and_build_versions_are_preserved() {
    for version in ["1.0.0-alpha.1", "1.0.0+build.5", "1.0.0-alpha.1+build.5"] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("demo");
        std::fs::create_dir_all(root.join("extensions")).unwrap();
        write(&root, "extensions/a.ts", "export {}\n");
        let registry = registry(RecordingTransport::offline());
        let mut source = source(&root, PluginScope::User, None);
        source.version = version.to_owned();
        registry.reconcile(&[source]).await;

        let entries = registry.entries.lock().await;
        let id = entries.keys().next().unwrap().plugin_id();
        assert!(
            id.contains(&format!(":{version}:")),
            "{version} must survive in {id}"
        );
    }
}

#[tokio::test]
async fn reconcile_is_idempotent() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    let registry = registry(RecordingTransport::offline());
    let sources = [source(&root, PluginScope::User, None)];
    registry.reconcile(&sources).await;
    let report = registry.reconcile(&sources).await;
    assert_eq!(report.registered, 0);
    assert_eq!(report.removed, 0);
    assert_eq!(report.skipped, 0);
    assert!(report.failures.is_empty());
}

#[tokio::test]
async fn same_plugin_in_two_projects_coexists() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let registry = registry(RecordingTransport::offline());
    let report = registry
        .reconcile(&[
            source(&root, PluginScope::Project, Some(first.path())),
            source(&root, PluginScope::Project, Some(second.path())),
        ])
        .await;
    assert_eq!(report.registered, 2);
    assert_eq!(registry.entries.lock().await.len(), 2);

    // 两个条目各自只对自己的项目会话可见。
    let ids: Vec<String> = registry
        .entries
        .lock()
        .await
        .values()
        .map(|entry| entry.plugin_id.clone())
        .collect();
    registry.bridge.record_session_cwd("in-first", first.path());
    registry
        .bridge
        .record_session_cwd("in-second", second.path());
    for id in &ids {
        let allowed_first = registry.bridge.allows_plugin_for_session(id, "in-first");
        let allowed_second = registry.bridge.allows_plugin_for_session(id, "in-second");
        assert_ne!(
            allowed_first, allowed_second,
            "{id} must be visible to exactly one project"
        );
    }
}

#[tokio::test]
async fn same_version_reinstall_replaces_entry() {
    let (_directory, first) = plugin_root();
    write(&first, "extensions/a.ts", "export {}\n");
    let second = tempfile::tempdir().unwrap();
    let moved = second.path().join("demo");
    std::fs::create_dir_all(moved.join("extensions")).unwrap();
    write(&moved, "extensions/a.ts", "export {}\n");
    let registry = registry(RecordingTransport::offline());
    registry
        .reconcile(&[source(&first, PluginScope::User, None)])
        .await;
    let report = registry
        .reconcile(&[source(&moved, PluginScope::User, None)])
        .await;
    assert_eq!(report.removed, 1);
    assert_eq!(report.registered, 1);
}

#[tokio::test]
async fn parent_traversal_is_rejected() {
    let (directory, root) = plugin_root();
    std::fs::write(directory.path().join("escape.ts"), "export {}\n").unwrap();
    let error = validate_entry(&root, "../escape.ts").unwrap_err();
    assert!(error.contains("escapes the plugin root"), "{error}");
}

#[cfg(unix)]
#[tokio::test]
async fn directory_symlink_is_not_followed() {
    let (_directory, root) = plugin_root();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("outside.ts"), "export {}\n").unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("extensions/link")).unwrap();
    let registry = registry(RecordingTransport::offline());
    let report = registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    assert_eq!(report.registered, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn file_symlink_target_is_checked() {
    let (_directory, root) = plugin_root();
    write(&root, "inside.ts", "export {}\n");
    std::os::unix::fs::symlink(root.join("inside.ts"), root.join("extensions/inside.ts")).unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("outside.ts"), "export {}\n").unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("outside.ts"),
        root.join("extensions/outside.ts"),
    )
    .unwrap();
    let registry = registry(RecordingTransport::offline());
    let report = registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    assert_eq!(report.registered, 1);
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].file, "extensions/outside.ts");
    assert_eq!(report.failures[0].stage, PluginExtensionStage::Scan);
}

#[tokio::test]
async fn one_failure_does_not_abort_other_extensions() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/ok.ts", "export {}\n");
    write(&root, "extensions/huge.ts", &"x".repeat(65 * 1024));
    let registry = registry(RecordingTransport::offline());
    let report = registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    assert_eq!(report.registered, 1);
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].file, "extensions/huge.ts");
}

#[tokio::test]
async fn reenable_cancels_pending_remove() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    let transport = RecordingTransport::offline();
    let registry = registry(Arc::clone(&transport));
    let sources = [source(&root, PluginScope::User, None)];
    registry.reconcile(&sources).await;
    let key = registry.entries.lock().await.keys().next().unwrap().clone();
    registry.entries.lock().await.get_mut(&key).unwrap().state = EntryState::PendingRemove;

    let report = registry.reconcile(&sources).await;
    assert_eq!(report.registered, 0);
    assert_eq!(report.removed, 0);
    assert_eq!(
        registry.entries.lock().await.get(&key).unwrap().state,
        EntryState::Registered
    );
    assert!(transport.frames().is_empty());
}

#[tokio::test]
async fn disable_deletes_pending_register() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    let transport = RecordingTransport::offline();
    let registry = registry(Arc::clone(&transport));
    let sources = [source(&root, PluginScope::User, None)];
    registry.reconcile(&sources).await;
    let key = registry.entries.lock().await.keys().next().unwrap().clone();
    registry.entries.lock().await.get_mut(&key).unwrap().state = EntryState::PendingRegister;

    let report = registry.reconcile(&[]).await;
    // 从未注册成功，删除不算一次清理。
    assert_eq!(report.removed, 0);
    assert!(registry.entries.lock().await.is_empty());
    assert!(transport.frames().is_empty());
}

#[tokio::test]
async fn plugin_load_and_unload_frames_are_ordered() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    write(&root, "extensions/b.ts", "export {}\n");
    let transport = RecordingTransport::online();
    let registry = registry(Arc::clone(&transport));
    let report = registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    assert_eq!(report.registered, 2);
    registry.bridge.ensure_ready().await.unwrap();
    let loads: Vec<_> = transport
        .frames()
        .into_iter()
        .filter(|frame| frame.contains("\"method\":\"plugin/load\""))
        .collect();
    assert_eq!(loads.len(), 2);
    assert!(loads[0].contains("extensions/a.ts"));
    assert!(loads[1].contains("extensions/b.ts"));

    let report = registry.reconcile(&[]).await;
    assert_eq!(report.removed, 2);
    let unloads: Vec<_> = transport
        .frames()
        .into_iter()
        .filter(|frame| frame.contains("\"method\":\"plugin/unload\""))
        .collect();
    assert_eq!(unloads.len(), 2);
    assert!(unloads[0].contains("extensions/a.ts"));
    assert!(unloads[1].contains("extensions/b.ts"));
}

#[tokio::test]
async fn reconcile_retries_pending_register() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    let transport = RecordingTransport::online();
    transport.fail_load.store(true, Ordering::SeqCst);
    let registry = registry(Arc::clone(&transport));
    registry.bridge.ensure_ready().await.unwrap();
    let sources = [source(&root, PluginScope::User, None)];

    let report = registry.reconcile(&sources).await;
    assert_eq!(report.registered, 0);
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].stage, PluginExtensionStage::Load);
    let key = registry.entries.lock().await.keys().next().unwrap().clone();
    assert_eq!(
        registry.entries.lock().await.get(&key).unwrap().state,
        EntryState::PendingRegister
    );

    transport.fail_load.store(false, Ordering::SeqCst);
    let report = registry.reconcile(&sources).await;
    assert_eq!(report.registered, 1);
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(
        registry.entries.lock().await.get(&key).unwrap().state,
        EntryState::Registered
    );
}

#[tokio::test]
async fn cold_start_load_failure_is_retried() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    let transport = RecordingTransport::online();
    let registry = registry(Arc::clone(&transport));
    let sources = [source(&root, PluginScope::User, None)];
    registry.reconcile(&sources).await;
    let key = registry.entries.lock().await.keys().next().unwrap().clone();
    let plugin_id = registry
        .entries
        .lock()
        .await
        .get(&key)
        .unwrap()
        .plugin_id
        .clone();

    // 单元冷启动时 plugin/load 失败：桥接层不会回传逐插件结果，registry 必须自己
    // 发现插件未装载并回到待注册。
    transport.fail_load.store(true, Ordering::SeqCst);
    registry.bridge.ensure_ready().await.unwrap();
    assert!(registry.bridge.snapshot().await.plugins.is_empty());

    let report = registry.reconcile(&sources).await;
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].plugin_id, plugin_id);
    assert_eq!(
        registry.entries.lock().await.get(&key).unwrap().state,
        EntryState::PendingRegister
    );

    transport.fail_load.store(false, Ordering::SeqCst);
    let report = registry.reconcile(&sources).await;
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(
        registry.entries.lock().await.get(&key).unwrap().state,
        EntryState::Registered
    );
    assert!(
        registry
            .bridge
            .snapshot()
            .await
            .plugins
            .contains(&plugin_id)
    );
}

#[tokio::test]
async fn cold_start_retry_refreshes_tools() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    let transport = RecordingTransport::online_with_tools();
    transport.fail_load.store(true, Ordering::SeqCst);
    let registry = registry(Arc::clone(&transport));
    let sources = [source(&root, PluginScope::User, None)];
    registry.reconcile(&sources).await;
    let key = registry.entries.lock().await.keys().next().unwrap().clone();

    // 冷启动装载失败：工具不在目录里。
    registry.bridge.ensure_ready().await.unwrap();
    assert!(registry.bridge.registered_tools().await.is_empty());

    let failed = registry.reconcile(&sources).await;
    assert_eq!(failed.failures.len(), 1);
    assert_eq!(
        registry.entries.lock().await.get(&key).unwrap().state,
        EntryState::PendingRegister
    );

    // 重试装载成功：工具必须立刻进入进程级目录。
    transport.fail_load.store(false, Ordering::SeqCst);
    let retried = registry.reconcile(&sources).await;
    assert!(retried.failures.is_empty(), "{:?}", retried.failures);
    let tools = registry.bridge.registered_tools().await;
    assert_eq!(tools.len(), 1, "{tools:?}");
    assert_eq!(tools[0].tool.name, "lookup");
}

#[tokio::test]
async fn reconcile_retries_pending_remove() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    let transport = RecordingTransport::online();
    let registry = registry(Arc::clone(&transport));
    registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    registry.bridge.ensure_ready().await.unwrap();
    let key = registry.entries.lock().await.keys().next().unwrap().clone();

    transport.fail_unload.store(true, Ordering::SeqCst);
    let report = registry.reconcile(&[]).await;
    assert_eq!(report.removed, 0);
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].stage, PluginExtensionStage::Unload);
    assert_eq!(
        registry.entries.lock().await.get(&key).unwrap().state,
        EntryState::PendingRemove
    );

    transport.fail_unload.store(false, Ordering::SeqCst);
    let report = registry.reconcile(&[]).await;
    assert_eq!(report.removed, 1);
    assert!(registry.entries.lock().await.is_empty());
}

#[tokio::test]
async fn pending_register_delete_is_not_counted_as_removed() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    let transport = RecordingTransport::offline();
    let registry = registry(Arc::clone(&transport));
    registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    let key = registry.entries.lock().await.keys().next().unwrap().clone();
    registry.entries.lock().await.get_mut(&key).unwrap().state = EntryState::PendingRegister;

    let report = registry.reconcile(&[]).await;
    assert_eq!(report.removed, 0);
    assert!(registry.entries.lock().await.is_empty());
}

#[tokio::test]
async fn removed_extensions_directory_clears_entries() {
    let (_directory, root) = plugin_root();
    write(&root, "extensions/a.ts", "export {}\n");
    let registry = registry(RecordingTransport::offline());
    registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    assert_eq!(registry.entries.lock().await.len(), 1);

    // 删除整个 `extensions/` 目录是正常情况：条目被清理，不报告扫描失败。
    std::fs::remove_dir_all(root.join("extensions")).unwrap();
    let report = registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    assert_eq!(report.removed, 1);
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert!(registry.entries.lock().await.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn extensions_root_symlink_is_skipped() {
    let (_directory, root) = plugin_root();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("a.ts"), "export {}\n").unwrap();
    std::fs::remove_dir(root.join("extensions")).unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("extensions")).unwrap();
    let registry = registry(RecordingTransport::offline());
    let report = registry
        .reconcile(&[source(&root, PluginScope::User, None)])
        .await;
    assert_eq!(report.registered, 0);
    assert_eq!(report.failures.len(), 1);
    assert!(registry.entries.lock().await.is_empty());
}
