//! 增量解析 SSE 行和事件边界，面对拆分的网络帧仍保留完整 JSON。

use crate::{ClientError, transport::MAX_EVENT_BYTES};
use bytes::{Buf, Bytes};
use http_body_util::BodyExt;
use hyper::body::Incoming;

pub(crate) struct SseMessage {
    pub(crate) event_type: Vec<u8>,
    pub(crate) data: Vec<u8>,
    pub(crate) id: Option<Vec<u8>>,
}

pub(crate) struct SseSubscription {
    incoming: Incoming,
    chunk: Bytes,
    line: Vec<u8>,
    data: Vec<u8>,
    id: Option<Vec<u8>>,
    skip_lf: bool,
    first_line: bool,
    event_type: Vec<u8>,
}

impl SseSubscription {
    pub(crate) fn new(incoming: Incoming) -> Self {
        Self {
            incoming,
            chunk: Bytes::new(),
            line: Vec::new(),
            data: Vec::new(),
            id: None,
            skip_lf: false,
            first_line: true,
            event_type: Vec::new(),
        }
    }

    pub(crate) async fn next_message(&mut self) -> Result<Option<SseMessage>, ClientError> {
        loop {
            if self.chunk.is_empty() {
                let Some(frame) = self.incoming.frame().await else {
                    return Ok(None);
                };
                let Ok(data) = frame.map_err(ClientError::Sse)?.into_data() else {
                    continue;
                };
                self.chunk = data;
                if self.chunk.is_empty() {
                    continue;
                }
            }
            if std::mem::take(&mut self.skip_lf) && self.chunk.first() == Some(&b'\n') {
                self.chunk.advance(1);
            }
            let boundary = self
                .chunk
                .iter()
                .position(|byte| matches!(byte, b'\r' | b'\n'));
            let bytes = self.chunk.split_to(boundary.unwrap_or(self.chunk.len()));
            if bytes.len().saturating_add(self.line.len()) > MAX_EVENT_BYTES {
                return Err(ClientError::ResponseTooLarge);
            }
            self.line.extend_from_slice(&bytes);
            if boundary.is_some() {
                self.skip_lf = self.chunk.get_u8() == b'\r';
                if let Some(message) = self.finish_line()? {
                    return Ok(Some(message));
                }
            }
        }
    }

    fn finish_line(&mut self) -> Result<Option<SseMessage>, ClientError> {
        let mut line = std::mem::take(&mut self.line);
        let start = if std::mem::take(&mut self.first_line) && line.starts_with(b"\xef\xbb\xbf") {
            3
        } else {
            0
        };
        let message = self.process_line(&line[start..])?;
        // 复用行缓冲区；多行 data 仍按 SSE 规范用换行连接。
        line.clear();
        self.line = line;
        Ok(message)
    }

    fn process_line(&mut self, line: &[u8]) -> Result<Option<SseMessage>, ClientError> {
        if line.is_empty() {
            let id = self.id.take();
            let event_type = std::mem::take(&mut self.event_type);
            if self.data.pop().is_some() {
                return Ok(Some(SseMessage {
                    data: std::mem::take(&mut self.data),
                    id,
                    event_type,
                }));
            }
            return Ok(None);
        }
        let field_end = line
            .iter()
            .position(|&byte| byte == b':')
            .unwrap_or(line.len());
        let field = &line[..field_end];
        let value = line.get(field_end + 1..).unwrap_or_default();
        let value = value.strip_prefix(b" ").unwrap_or(value);
        match field {
            b"data" => {
                if self
                    .data
                    .len()
                    .saturating_add(value.len())
                    .saturating_add(1)
                    > MAX_EVENT_BYTES
                {
                    return Err(ClientError::ResponseTooLarge);
                }
                self.data.extend_from_slice(value);
                self.data.push(b'\n');
            }
            b"id" if !value.contains(&0) => self.id = Some(value.to_vec()),
            b"event" => self.event_type = value.to_vec(),
            _ => {}
        }
        Ok(None)
    }
}
