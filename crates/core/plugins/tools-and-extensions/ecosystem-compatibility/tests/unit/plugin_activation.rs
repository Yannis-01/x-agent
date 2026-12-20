use super::*;
use codeagent_compatibility_plugin_host_manager::{
    ExtensionPolicy, GrantKind, HookGrant, PluginLoadRequest, SidecarPolicy, UnitProcessTransport,
};
use codeagent_compatibility_plugin_host_manager::{JsonRpcError, SidecarErrorKind};
use context_management_contracts::session::session::SessionRestoreSource;
use context_management_contracts::session::session_meta_cwd::{
    CwdChangeKind, SessionCwdChangePayload,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PreparedPlugin, Runtime};
use external_wire::boundary as wire;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// 与桥接层一致的规范化路径（去掉 Windows verbatim 前缀）。
fn canonical(path: &std::path::Path) -> PathBuf {
    let text = std::fs::canonicalize(path)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => PathBuf::from(text),
    }
}

struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn session_envelope<P>(session: &str, properties: P) -> EventEnvelope<P> {
    EventEnvelope::new(
        "00000000-0000-7000-8000-000000000000",
        "test",
        "1970-01-01T00:00:00.000Z",
        properties,
    )
    .with_session_id(session)
}

fn created(session: &str, cwd: &std::path::Path) -> EventEnvelope<SessionCreatedPayload> {
    session_envelope(
        session,
        SessionCreatedPayload {
            cwd: cwd.to_path_buf(),
            params: BTreeMap::new(),
            parent_session_id: None,
            parent_type: Default::default(),
        },
    )
}

fn restored(session: &str, cwd: &std::path::Path) -> EventEnvelope<SessionStateRestoredPayload> {
    session_envelope(
        session,
        SessionStateRestoredPayload {
            source: SessionRestoreSource::Open,
            cwd: cwd.to_path_buf(),
            created_at: None,
            parent_session_id: None,
            parent_type: None,
        },
    )
}

fn cwd_changed(
    session: &str,
    previous: &std::path::Path,
    directory: &std::path::Path,
) -> EventEnvelope<SessionCwdChangePayload> {
    session_envelope(
        session,
        SessionCwdChangePayload {
            kind: CwdChangeKind::SessionDirectory,
            previous_directory: previous.to_path_buf(),
            directory: directory.to_path_buf(),
            trusted: true,
        },
    )
}

/// 只安装会话 cwd 监听器的测试插件。
struct InstallSessionCwd;

impl Plugin for InstallSessionCwd {
    type Config = SidecarBridge;
    type Input = SidecarBridge;
    type PrepareError = std::convert::Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test-install-session-cwd"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        install_session_cwd(&context, config)
    }
}

#[tokio::test]
async fn session_events_record_cwd_before_session_opened() {
    let mut policy = SidecarPolicy::new("node", "unit", "workspace");
    policy.idle_exit = None;
    // 旧版 session requirement 拒绝全部会话：session_opened 只能靠插件扩展的策略
    // 接纳，从而证明 cwd 在它之前写入。
    let bridge = SidecarBridge::new_scoped(
        policy,
        Arc::new(UnitProcessTransport::new("node", "unit")),
        Some(Arc::new(|_: &str, _: &str| false)),
    );
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project");
    std::fs::create_dir_all(project.join("extensions")).unwrap();
    let entry = project.join("extensions/a.ts");
    std::fs::write(&entry, "export {}\n").unwrap();
    let plugin_id = "plugin-extension:demo@team:1.0.0:project:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            PluginLoadRequest {
                plugin_id: plugin_id.to_owned(),
                ecosystem: "codeagent".to_owned(),
                entry: entry.to_string_lossy().into_owned(),
                directory: project.to_string_lossy().into_owned(),
                worktree: project.to_string_lossy().into_owned(),
                scope: "project".to_owned(),
                source_digest: None,
                init: Default::default(),
                grants: vec![HookGrant {
                    grant_id: "plugin-extension-sdk".to_owned(),
                    kind: GrantKind::Sdk,
                    session_ids: vec!["*".to_owned()],
                    capabilities: Vec::new(),
                }],
            },
            ExtensionPolicy {
                project: Some(project.clone()),
                root: project.clone(),
            },
        )
        .await
        .unwrap();

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    runtime
        .context()
        .spawn(PreparedPlugin::prepare(InstallSessionCwd, bridge.clone()).unwrap())
        .await
        .unwrap();
    let context = runtime.context();

    // 创建：cwd 先写入，session_opened 才能用项目策略接纳会话。
    context
        .emit::<SessionCreatedEvent>(created("s-1", &project))
        .unwrap();
    assert_eq!(bridge.session_cwd("s-1"), Some(canonical(&project)));
    assert!(
        bridge.is_session_open("s-1").await,
        "项目内会话必须在创建事件后被接纳"
    );

    // 恢复：记录 cwd。
    let restored_dir = directory.path().join("restored");
    std::fs::create_dir_all(&restored_dir).unwrap();
    context
        .emit::<SessionStateRestoredEvent>(restored("s-2", &restored_dir))
        .unwrap();
    assert_eq!(bridge.session_cwd("s-2"), Some(canonical(&restored_dir)));
    assert!(!bridge.is_session_open("s-2").await);

    // cwd 变更：更新记录。
    let moved = directory.path().join("moved");
    std::fs::create_dir_all(&moved).unwrap();
    context
        .emit::<SessionCwdChangeEvent>(cwd_changed("s-2", &restored_dir, &moved))
        .unwrap();
    assert_eq!(bridge.session_cwd("s-2"), Some(canonical(&moved)));
}

#[test]
fn ut_failure_logs_only_controlled_attributes() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer({
            let captured = captured.clone();
            move || LogBuffer(captured.clone())
        })
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let error = SidecarError {
            kind: SidecarErrorKind::ProtocolMismatch,
            detail: Some("stderr 尾部 /private/foreign/startup.ts".to_owned()),
            json_rpc: Some(Box::new(JsonRpcError {
                code: wire::PROTOCOL_MISMATCH,
                message: "远端错误正文 C:\\private\\extension.ts".to_owned(),
                data: wire::JsonRpcErrorData {
                    code: wire::REASON_UNIT_PROTOCOL_MISMATCH.to_owned(),
                    limit_bytes: None,
                    read_bytes: None,
                    extra: Default::default(),
                },
            })),
        };
        warn_sidecar_failure(&error, "CodeAgent extension unit unavailable", None);
        let mut error = error;
        let rpc = error.json_rpc.as_mut().unwrap();
        rpc.code = wire::PLUGIN_FAILED;
        rpc.data.code = "/private/foreign/unchecked-reason".to_owned();
        error.kind = SidecarErrorKind::Internal;
        warn_sidecar_failure(&error, "extension sidecar shutdown failed", None);
    });
    let logs = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    let mut lines = logs.lines();
    let startup = lines.next().unwrap();
    assert!(startup.contains("CodeAgent extension unit unavailable"));
    assert!(startup.contains("error.type=ProtocolMismatch"));
    assert!(startup.contains("rpc.error_code=-32001"));
    assert!(startup.contains("rpc.reason_code=\"unit.protocol_mismatch\""));
    assert!(!startup.contains("plugin.id"));
    let shutdown = lines.next().unwrap();
    assert!(shutdown.contains("extension sidecar shutdown failed"));
    assert!(shutdown.contains("error.type=Internal"));
    assert!(shutdown.contains("rpc.error_code=-32000"));
    assert!(!shutdown.contains("rpc.reason_code"));
    assert!(lines.next().is_none());
    for forbidden in ["stderr 尾部", "远端错误正文", "/private/", "extension.ts"] {
        assert!(!logs.contains(forbidden), "{logs}");
    }
}
