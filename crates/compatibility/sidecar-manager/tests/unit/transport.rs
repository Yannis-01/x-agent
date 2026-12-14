use super::*;
use std::path::Path;

#[tokio::test]
async fn ut_process_transport_fails_for_missing_node() {
    let transport = NodeProcessTransport::new("not-a-node-executable", "missing-entry.mjs", &[]);
    let error = transport.connect().await.unwrap_err();
    assert_eq!(error.kind, SidecarErrorKind::NodeUnavailable);
}

#[tokio::test]
async fn ut_process_transport_discards_oversized_frame_and_reads_next() {
    let entry = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/transport-framing.mjs");
    let transport = NodeProcessTransport::new("node", &entry.to_string_lossy(), &[]);
    transport.connect().await.unwrap();
    let frame = transport.recv().await.unwrap().unwrap();
    assert!(frame.contains("\"ready\":true"));
    transport.shutdown().await.unwrap();
}
