use super::*;
use std::path::Path;

fn node() -> String {
    std::env::var("CODEAGENT_SIDECAR_NODE").unwrap_or_else(|_| "node".to_owned())
}

#[tokio::test]
async fn ut_process_transport_fails_for_missing_node() {
    let transport = UnitProcessTransport::new("not-a-node-executable", "missing-entry.mjs");
    let error = transport.connect().await.unwrap_err();
    assert_eq!(error.kind, SidecarErrorKind::NodeUnavailable);
}

#[tokio::test]
async fn ut_unit_channel_discards_oversized_frame_and_filters_environment() {
    let entry = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/transport-framing.mjs");
    // SAFETY: 测试进程内只在这里设置该变量，用来确认它不会进入单元。
    unsafe { std::env::set_var("CODEAGENT_TRANSPORT_TEST_SECRET", "1") };
    let transport = UnitProcessTransport::new(&node(), &entry.to_string_lossy())
        .with_env("CODEAGENT_TRANSPORT_TEST_EXTRA", "1")
        .with_env("CODEAGENT_SESSION_PROFILE_TEST", "fixture")
        .with_env("CodeAgent_Session_Profile_Test_Mixed", "fixture");
    transport.connect().await.unwrap();
    let frame = transport.recv().await.unwrap().unwrap();
    assert!(frame.contains("\"ready\":true"), "{frame}");
    let report = transport.recv().await.unwrap().unwrap();
    assert!(
        report.contains("CODEAGENT_TRANSPORT_TEST_EXTRA"),
        "{report}"
    );
    assert!(
        !report.contains("CODEAGENT_TRANSPORT_TEST_SECRET"),
        "{report}"
    );
    assert!(
        !report
            .to_ascii_uppercase()
            .contains("CODEAGENT_SESSION_PROFILE_"),
        "{report}"
    );
    transport.shutdown().await.unwrap();
    assert!(transport.recv().await.unwrap().is_none());
}
