//! 边界通道的分帧与编解码。

use external_wire::boundary::{
    FrameError, FrameKind, FrameReader, JsonRpcFrame, MAX_FRAME_BYTES, MAX_FRAME_HEADER_BYTES,
    OutcomeKind, PROTOCOL_VERSION, ParsedFrame, ReadFrame, decode_frame, encode_frame,
};
use serde_json::Value;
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
        frames.next_frame().await.unwrap(),
        Some(ReadFrame::Line(br#"{"a":1}"#.to_vec()))
    );
    assert_eq!(
        frames.next_frame().await.unwrap(),
        Some(ReadFrame::Line(br#"{"b":2}"#.to_vec()))
    );
    assert_eq!(frames.next_frame().await.unwrap(), None);
}

#[tokio::test]
async fn reader_preserves_invalid_utf8_for_json_parser() {
    let fixtures: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/invalid_frames.json")).unwrap();
    let mut checked = 0;
    for case in fixtures.iter().filter(|case| case["hex"].is_string()) {
        let line = fixture_bytes(case);
        let (mut writer, reader) = tokio::io::duplex(1024);
        writer.write_all(&line).await.unwrap();
        writer.write_all(b"\nok\n").await.unwrap();
        let mut frames = FrameReader::new(reader);
        let Some(ReadFrame::Line(bytes)) = frames.next_frame().await.unwrap() else {
            panic!("缺少原始帧");
        };
        assert_eq!(bytes, line);
        let reply =
            serde_json::to_value(ParsedFrame::parse(&bytes).unwrap_err().error_reply()).unwrap();
        assert_eq!(reply["id"], case["id"]);
        assert!(reply.as_object().unwrap().contains_key("id"));
        assert_eq!(reply["error"]["code"], case["code"]);
        assert_eq!(reply["error"]["data"]["code"], case["reason"]);
        assert_eq!(
            frames.next_frame().await.unwrap(),
            Some(ReadFrame::Line(b"ok".to_vec()))
        );
        checked += 1;
    }
    assert!(checked > 0);
}

fn fixture_bytes(case: &Value) -> Vec<u8> {
    if let Some(hex) = case["hex"].as_str() {
        return (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
            .collect();
    }
    case["line"].as_str().unwrap().as_bytes().to_vec()
}

#[tokio::test]
async fn reader_classifies_shared_oversized_fixtures_and_counts_all_bytes() {
    let fixtures: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/oversized_frames.json")).unwrap();
    for case in fixtures {
        let prefix = fixture_bytes(&case);
        let mut line = vec![b' '; MAX_FRAME_HEADER_BYTES - prefix.len()];
        line.extend_from_slice(&prefix);
        line.resize(5000, b' ');
        line.push(b'\n');
        let expected = match case["kind"].as_str().unwrap() {
            "request" => FrameKind::Request,
            "reply" => FrameKind::Reply,
            "notification" => FrameKind::Notification,
            "unknown" => FrameKind::Unknown,
            kind => panic!("未识别的帧类别 {kind}"),
        };
        for capacity in [11, 8192] {
            let (mut writer, reader) = tokio::io::duplex(capacity);
            let bytes = line.clone();
            tokio::spawn(async move {
                writer.write_all(&bytes).await.unwrap();
                writer.write_all(b"ok\n").await.unwrap();
            });
            let mut frames = FrameReader::with_limit(reader, 16);
            assert_eq!(
                frames.next_frame().await.unwrap(),
                Some(ReadFrame::Oversized {
                    kind: expected,
                    id: case["id"].as_u64(),
                    limit_bytes: 16,
                    read_bytes: line.len() as u64,
                }),
                "{case}"
            );
            assert_eq!(
                frames.next_frame().await.unwrap(),
                Some(ReadFrame::Line(b"ok".to_vec()))
            );
        }
    }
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
    assert_eq!(PROTOCOL_VERSION, "1.2");
    assert_eq!(
        serde_json::to_value(OutcomeKind::NotRun).unwrap(),
        "not_run"
    );
}
