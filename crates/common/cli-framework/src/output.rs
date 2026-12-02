use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
};

use cmdline_contracts::{CommandResult, ConsoleOutput};
use serde_json::{Value, json};

use crate::OutputFormat;

struct Streams {
    stdout: Box<dyn Write + Send>,
    stderr: Box<dyn Write + Send>,
}

/// A pair of writers for CLI results and diagnostics.
pub struct Output(Mutex<Streams>);

pub(crate) struct BeforeExecuteConsole {
    pub(crate) output: Arc<Output>,
    pub(crate) format: OutputFormat,
}

impl ConsoleOutput for BeforeExecuteConsole {
    fn write(&self, text: &str) -> io::Result<()> {
        let mut streams = self
            .output
            .0
            .lock()
            .map_err(|_| io::Error::other("CLI output lock poisoned"))?;
        let writer = match self.format {
            OutputFormat::Text => &mut streams.stdout,
            OutputFormat::Json => &mut streams.stderr,
        };
        writer.write_all(text.as_bytes())?;
        writer.flush()
    }
}

impl Output {
    /// Inject the writers. The application normally supplies stdout and stderr.
    pub fn new(stdout: impl Write + Send + 'static, stderr: impl Write + Send + 'static) -> Self {
        Self(Mutex::new(Streams {
            stdout: Box::new(stdout),
            stderr: Box::new(stderr),
        }))
    }

    pub(crate) fn write_result(
        &self,
        format: OutputFormat,
        id: &str,
        result: CommandResult,
    ) -> io::Result<()> {
        let mut streams = self
            .0
            .lock()
            .map_err(|_| io::Error::other("CLI output lock poisoned"))?;
        match format {
            OutputFormat::Text => {
                writeln!(streams.stdout, "{}", result.display.trim_end_matches('\n'))
            }
            OutputFormat::Json => write_json(
                &mut streams.stdout,
                &json!({"ok": true, "command_id": id, "data": result.data}),
            ),
        }
    }

    pub(crate) fn write_error(
        &self,
        format: OutputFormat,
        code: &str,
        message: &str,
    ) -> io::Result<()> {
        let mut streams = self
            .0
            .lock()
            .map_err(|_| io::Error::other("CLI output lock poisoned"))?;
        match format {
            OutputFormat::Text => writeln!(streams.stderr, "{}", message.trim_end_matches('\n')),
            OutputFormat::Json => write_json(
                &mut streams.stdout,
                &json!({"ok": false, "error": {"code": code, "message": message}}),
            ),
        }
    }

    pub(crate) fn flush(&self) -> io::Result<()> {
        let mut streams = self
            .0
            .lock()
            .map_err(|_| io::Error::other("CLI output lock poisoned"))?;
        let stdout = streams.stdout.flush();
        let stderr = streams.stderr.flush();
        stdout.and(stderr)
    }

    pub(crate) fn diagnose_output_failure(&self, error: &io::Error) -> io::Result<()> {
        let mut streams = self
            .0
            .lock()
            .map_err(|_| io::Error::other("CLI output lock poisoned"))?;
        writeln!(streams.stderr, "CLI output failed: {error}")?;
        streams.stderr.flush()
    }
}

fn write_json(writer: &mut dyn Write, value: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, value)?;
    writer.write_all(b"\n")
}
