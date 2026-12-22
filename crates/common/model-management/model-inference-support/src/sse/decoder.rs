//! SSE 事件分帧。只在完整空行结束后交付 data，保留跨读取的 UTF-8 字节。

use bytes::{Buf, Bytes};
use core_contracts::ErrorCategory;

// Keep small allocations for subsequent fields and events.
const MAX_RETAINED_CAPACITY: usize = 64 * 1024;

fn reset_buffer(buffer: &mut Vec<u8>) {
    if buffer.capacity() > MAX_RETAINED_CAPACITY {
        *buffer = Vec::new();
    } else {
        buffer.clear();
    }
}

#[derive(Default)]
pub(super) struct Decoder {
    line: Vec<u8>,
    data: Vec<u8>,
    started: bool,
    skip_lf: bool,
    has_data: bool,
    event: Option<String>,
}

impl Decoder {
    pub(super) fn has_pending_event(&self) -> bool {
        self.has_data || self.event.is_some() || !self.line.is_empty()
    }

    #[cfg(test)]
    pub(super) fn next<T>(
        &mut self,
        bytes: &mut Bytes,
        receive: impl FnOnce(&[u8], bool) -> Result<T, ErrorCategory>,
    ) -> Result<Option<T>, ErrorCategory> {
        self.next_named(bytes, |data, event| receive(data, event == Some("error")))
    }

    pub(super) fn next_named<T>(
        &mut self,
        bytes: &mut Bytes,
        receive: impl FnOnce(&[u8], Option<&str>) -> Result<T, ErrorCategory>,
    ) -> Result<Option<T>, ErrorCategory> {
        for (index, &byte) in bytes.iter().enumerate() {
            if std::mem::take(&mut self.skip_lf) && byte == b'\n' {
                continue;
            }
            if matches!(byte, b'\r' | b'\n') {
                self.skip_lf = byte == b'\r';
                if self.finish_line() {
                    bytes.advance(index + 1);
                    let event = receive(&self.data, self.event.as_deref());
                    reset_buffer(&mut self.data);
                    self.has_data = false;
                    self.event = None;
                    return event.map(Some);
                }
            } else {
                self.line.push(byte);
            }
        }
        bytes.clear();
        Ok(None)
    }

    fn finish_line(&mut self) -> bool {
        let line = if std::mem::replace(&mut self.started, true) {
            self.line.as_slice()
        } else {
            self.line
                .strip_prefix(b"\xef\xbb\xbf")
                .unwrap_or(&self.line)
        };
        if line.is_empty() {
            reset_buffer(&mut self.line);
            let emit = self.has_data || self.event.as_deref() == Some("error");
            if !emit {
                self.event = None;
            }
            return emit;
        }
        let field_end = line
            .iter()
            .position(|byte| *byte == b':')
            .unwrap_or(line.len());
        let name = &line[..field_end];
        let value = line.get(field_end + 1..).unwrap_or_default();
        let value = value.strip_prefix(b" ").unwrap_or(value);
        match name {
            b"data" => {
                if self.has_data {
                    self.data.push(b'\n');
                }
                self.has_data = true;
                self.data.extend_from_slice(value);
            }
            b"event" => self.event = std::str::from_utf8(value).ok().map(str::to_owned),
            _ => {}
        }
        reset_buffer(&mut self.line);
        false
    }
}

#[cfg(test)]
#[path = "../../tests/unit/protocol/streaming/sse/tests.rs"]
mod tests;
