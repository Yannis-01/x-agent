//! 有界事件分帧。只在完整空行结束后交付 data，保留跨读取的 UTF-8 字节。

use agent_contracts::ErrorCategory;
use std::ops::ControlFlow;

const MAX_FIELD_BYTES: usize = 512 * 1024;
const MAX_EVENT_BYTES: usize = 512 * 1024;

#[derive(Default)]
pub(super) struct Decoder {
    line: Vec<u8>,
    data: Vec<u8>,
    started: bool,
    skip_lf: bool,
    has_data: bool,
    error_event: bool,
}

impl Decoder {
    pub(super) fn push(
        &mut self,
        bytes: &[u8],
        mut receive: impl FnMut(&[u8], bool) -> Result<ControlFlow<()>, ErrorCategory>,
    ) -> Result<ControlFlow<()>, ErrorCategory> {
        for &byte in bytes {
            if std::mem::take(&mut self.skip_lf) && byte == b'\n' {
                continue;
            }
            if matches!(byte, b'\r' | b'\n') {
                self.skip_lf = byte == b'\r';
                if self.finish_line(&mut receive)?.is_break() {
                    return Ok(ControlFlow::Break(()));
                }
            } else {
                if self.line.len() == MAX_FIELD_BYTES {
                    return Err(ErrorCategory::ResourceExhausted);
                }
                self.line.push(byte);
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    fn finish_line(
        &mut self,
        receive: &mut impl FnMut(&[u8], bool) -> Result<ControlFlow<()>, ErrorCategory>,
    ) -> Result<ControlFlow<()>, ErrorCategory> {
        let line = if std::mem::replace(&mut self.started, true) {
            self.line.as_slice()
        } else {
            self.line
                .strip_prefix(b"\xef\xbb\xbf")
                .unwrap_or(&self.line)
        };
        if line.is_empty() {
            let result = if self.has_data || self.error_event {
                receive(&self.data, self.error_event)?
            } else {
                ControlFlow::Continue(())
            };
            self.data.clear();
            self.has_data = false;
            self.error_event = false;
            self.line.clear();
            return Ok(result);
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
                if self.data.len() + value.len() + usize::from(self.has_data) > MAX_EVENT_BYTES {
                    return Err(ErrorCategory::ResourceExhausted);
                }
                if self.has_data {
                    self.data.push(b'\n');
                }
                self.has_data = true;
                self.data.extend_from_slice(value);
            }
            b"event" => self.error_event = value == b"error",
            _ => {}
        }
        self.line.clear();
        Ok(ControlFlow::Continue(()))
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/protocol/streaming/sse/tests.rs"]
mod tests;
