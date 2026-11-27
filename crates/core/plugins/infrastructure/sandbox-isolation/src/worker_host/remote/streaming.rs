//! 解析同一 Worker 调用的有界响应流。

use super::{MAX_TEXT_BYTES, PeerResult, RemoteError, status_category, wire};
use futures_util::{Stream, StreamExt};
use tonic::{Code, Status};

const MAX_STREAM_CHUNK_BYTES: usize = 16 * 1024;
const MAX_STREAM_FRAMES: i64 = 1024;

pub(super) async fn receive<S>(request_id: &str, mut stream: S) -> PeerResult<String>
where
    S: Stream<Item = Result<wire::InvokeChunk, Status>> + Unpin,
{
    let mut expected_sequence = 1;
    let mut output = Vec::new();
    let mut terminal = None;
    while let Some(frame) = stream.next().await {
        let frame = match frame {
            Ok(frame) => frame,
            Err(status) => return interrupted(status),
        };
        if terminal.is_some()
            || request_id.is_empty()
            || frame.request_id != request_id
            || frame.stream_sequence != expected_sequence
            || !frame.resume_token.is_empty()
        {
            return PeerResult::RejectPeer(RemoteError::InvalidReply);
        }
        if expected_sequence > MAX_STREAM_FRAMES
            || frame.chunk.len() > MAX_STREAM_CHUNK_BYTES
            || output.len() + frame.chunk.len() > MAX_TEXT_BYTES
        {
            return PeerResult::RejectPeer(RemoteError::ResourceExhausted);
        }
        match frame.terminal_status.as_str() {
            "" if !frame.chunk.is_empty() => {}
            "completed" => terminal = Some(Ok(())),
            "cancelled" if frame.chunk.is_empty() => terminal = Some(Err(RemoteError::Cancelled)),
            "failed" if frame.chunk.is_empty() => terminal = Some(Err(RemoteError::Unavailable)),
            _ => return PeerResult::RejectPeer(RemoteError::InvalidReply),
        }
        expected_sequence += 1;
        output.extend(frame.chunk);
    }
    // 终止帧后必须收到正常 EOF。截断、额外帧和非法 UTF-8 都不能形成成功输出。
    match terminal {
        Some(Ok(())) => match String::from_utf8(output) {
            Ok(text) => PeerResult::Terminal(Ok(text)),
            Err(_) => PeerResult::RejectPeer(RemoteError::InvalidReply),
        },
        Some(Err(error)) => PeerResult::Terminal(Err(error)),
        None => PeerResult::RejectPeer(RemoteError::InvalidReply),
    }
}

pub(super) fn interrupted(status: Status) -> PeerResult<String> {
    let code = status.code();
    let category = status_category(status);
    match code {
        Code::Cancelled | Code::DeadlineExceeded | Code::Unimplemented => {
            PeerResult::NeedsCancellation(category)
        }
        _ => PeerResult::RejectPeer(category),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/worker_host/remote/streaming/tests.rs"]
mod tests;
