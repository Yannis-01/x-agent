//! 只接受属于原请求且完整终止的响应。

use super::*;
use futures_util::stream;

fn frame(id: &str, sequence: i64, bytes: &[u8], status: &str) -> wire::InvokeChunk {
    wire::InvokeChunk {
        request_id: id.into(),
        stream_sequence: sequence,
        chunk: bytes.into(),
        terminal_status: status.into(),
        resume_token: String::new(),
    }
}

async fn evaluate(frames: Vec<wire::InvokeChunk>) -> PeerResult<String> {
    receive("request", stream::iter(frames.into_iter().map(Ok))).await
}

#[tokio::test]
async fn requires_an_ordered_correlated_stream_and_terminal_eof() {
    let bytes = "中".as_bytes();
    assert!(matches!(evaluate(vec![
        frame("request", 1, &bytes[..1], ""),
        frame("request", 2, &bytes[1..], "completed"),
    ]).await, PeerResult::Terminal(Ok(value)) if value == "中"));
    for malformed in [
        vec![frame("other", 1, b"a", "completed")],
        vec![frame("request", 2, b"a", "completed")],
        vec![
            frame("request", 1, b"a", ""),
            frame("request", 1, b"", "completed"),
        ],
        vec![
            frame("request", 1, b"a", ""),
            frame("request", 3, b"", "completed"),
        ],
        vec![frame("request", 1, b"a", "")],
        vec![
            frame("request", 1, b"a", "completed"),
            frame("request", 2, b"b", ""),
        ],
        vec![frame("request", 1, b"partial", "failed")],
        vec![frame("request", 1, b"", "OutcomeUnknown")],
        vec![frame("request", 1, &[0xff], "completed")],
    ] {
        assert!(matches!(
            evaluate(malformed).await,
            PeerResult::RejectPeer(RemoteError::InvalidReply)
        ));
    }
}

#[tokio::test]
async fn enforces_chunk_total_frame_limits_and_rejects_unnegotiated_resume_tokens() {
    let oversized = frame(
        "request",
        1,
        &vec![b'a'; MAX_STREAM_CHUNK_BYTES + 1],
        "completed",
    );
    assert!(matches!(
        evaluate(vec![oversized]).await,
        PeerResult::RejectPeer(RemoteError::ResourceExhausted)
    ));

    let mut too_large: Vec<_> = (1..=4)
        .map(|number| frame("request", number, &vec![b'a'; MAX_STREAM_CHUNK_BYTES], ""))
        .collect();
    too_large.push(frame("request", 5, b"b", "completed"));
    assert!(matches!(
        evaluate(too_large).await,
        PeerResult::RejectPeer(RemoteError::ResourceExhausted)
    ));

    let too_many: Vec<_> = (1..=MAX_STREAM_FRAMES + 1)
        .map(|number| frame("request", number, b"a", ""))
        .collect();
    assert!(matches!(
        evaluate(too_many).await,
        PeerResult::RejectPeer(RemoteError::ResourceExhausted)
    ));
    assert!(matches!(
        evaluate(vec![frame("request", 1, b"", "")]).await,
        PeerResult::RejectPeer(RemoteError::InvalidReply)
    ));
    let mut resume = frame("request", 1, b"data", "completed");
    resume.resume_token = "unnegotiated".into();
    assert!(matches!(
        evaluate(vec![resume]).await,
        PeerResult::RejectPeer(RemoteError::InvalidReply)
    ));
}

#[tokio::test]
async fn terminal_cancel_or_failure_does_not_return_buffered_text() {
    for (status, error) in [
        ("cancelled", RemoteError::Cancelled),
        ("failed", RemoteError::Unavailable),
    ] {
        assert!(matches!(evaluate(vec![
            frame("request", 1, b"partial", ""),
            frame("request", 2, b"", status),
        ]).await, PeerResult::Terminal(Err(result)) if result == error));
    }
}
