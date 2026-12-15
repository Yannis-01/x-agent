//! 边界通道的分帧与编解码。

use external_wire::boundary::{
    FrameError, FrameReader, INVALID_REQUEST, JsonRpcFrame, MAX_FRAME_BYTES, OutcomeKind,
    PROTOCOL_VERSION, decode_frame, encode_frame, leading_reply_id,
};
use tokio::io::AsyncWriteExt;

fn frame(method: &str) -> JsonRpcFrame {
    JsonRpcFrame {
        jsonrpc: "2.0".into(),
        id: None,
        method: Some(method.into()),
        params: Some(serde_json::json!({"pluginId": "p"})),
        result: None,
        error: None,
    }
}

#[tokio::test]
async fn reader_splits_frames_trims_crlf_and_skips_blank_lines() {
    let (mut writer, reader) = tokio::io::duplex(64);
    tokio::spawn(async move {
        writer.write_all(b"{\"a\":1}\r\n\n{\"b\":").await.unwrap();
        writer.write_all(b"2}\n").await.unwrap();
    });
    let mut frames = FrameReader::new(reader);
    assert_eq!(
        frames.next_frame().await.unwrap().as_deref(),
        Some("{\"a\":1}")
    );
    assert_eq!(
        frames.next_frame().await.unwrap().as_deref(),
        Some("{\"b\":2}")
    );
    assert_eq!(frames.next_frame().await.unwrap(), None);
}

#[tokio::test]
async fn reader_drops_an_oversized_frame_and_keeps_the_next_one() {
    let (mut writer, reader) = tokio::io::duplex(1024);
    tokio::spawn(async move {
        writer.write_all(&[b'x'; 100]).await.unwrap();
        writer.write_all(b"\nok\n").await.unwrap();
    });
    let mut frames = FrameReader::with_limit(reader, 16);
    assert_eq!(frames.next_frame().await.unwrap().as_deref(), Some("ok"));
}

#[tokio::test]
async fn reader_turns_an_oversized_reply_into_an_error_with_its_id() {
    let (mut writer, reader) = tokio::io::duplex(1 << 16);
    tokio::spawn(async move {
        let big = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":42,\"result\":{{\"text\":\"{}\"}}}}\n",
            "x".repeat(4000)
        );
        for chunk in big.as_bytes().chunks(512) {
            writer.write_all(chunk).await.unwrap();
        }
        let request = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tool/execute\",\"params\":{{\"a\":\"{}\"}}}}\n",
            "y".repeat(4000)
        );
        writer.write_all(request.as_bytes()).await.unwrap();
        writer.write_all(b"ok\n").await.unwrap();
    });
    let mut frames = FrameReader::with_limit(reader, 1024);
    let reply = decode_frame(&frames.next_frame().await.unwrap().unwrap()).unwrap();
    assert_eq!(reply.id, Some(Some(42)));
    assert_eq!(reply.error.map(|error| error.code), Some(INVALID_REQUEST));
    // 带 method 的超限帧不是回复，只丢弃。
    assert_eq!(frames.next_frame().await.unwrap().as_deref(), Some("ok"));
}

#[test]
fn leading_reply_id_reads_only_the_top_level_id_of_a_reply() {
    assert_eq!(
        leading_reply_id(br#"{"jsonrpc":"2.0","id":12,"result":{"#),
        Some(12)
    );
    assert_eq!(leading_reply_id(br#"{"result":{"id":5,"x":"#), None);
    assert_eq!(
        leading_reply_id(br#"{"jsonrpc":"2.0","id":3,"method":"x","params":{"#),
        None
    );
    assert_eq!(
        leading_reply_id(br#"{"note":"\"id\":9","id":10,"result":"#),
        Some(10)
    );
}

#[tokio::test]
async fn reader_reports_a_partial_frame_at_close() {
    let (mut writer, reader) = tokio::io::duplex(64);
    writer.write_all(b"{\"half\":").await.unwrap();
    drop(writer);
    let mut frames = FrameReader::new(reader);
    assert!(matches!(
        frames.next_frame().await,
        Err(FrameError::PartialFrame)
    ));
}

#[test]
fn encode_respects_the_frame_limit_and_round_trips() {
    let line = encode_frame(&frame("manifest/report"), MAX_FRAME_BYTES).unwrap();
    assert!(!line.contains('\n'));
    let decoded = decode_frame(&line).unwrap();
    assert_eq!(decoded.method.as_deref(), Some("manifest/report"));
    assert!(matches!(
        encode_frame(&frame("manifest/report"), 8),
        Err(FrameError::TooLarge(_))
    ));
}

#[test]
fn contract_types_are_re_exported() {
    assert_eq!(PROTOCOL_VERSION, "0.2");
    assert_eq!(
        serde_json::to_value(OutcomeKind::NotRun).unwrap(),
        "not_run"
    );
}
