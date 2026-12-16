use super::*;
use codeagent_compatibility_plugin_host_manager::{JsonRpcError, SidecarErrorKind};
use external_wire::boundary as wire;
use std::sync::Mutex;

struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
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
