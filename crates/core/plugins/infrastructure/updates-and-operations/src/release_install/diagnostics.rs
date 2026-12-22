use super::{
    ReleaseInstall, Status, execution_lock::UPDATE_LOCK, native_target, now, recovery::CHECKPOINT,
    state_file::JOURNAL,
};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

const MAX_LOG: u64 = 1024 * 1024;
const TAIL_BYTES: u64 = 64 * 1024;
const TAIL_RECORDS: usize = 10;

impl ReleaseInstall {
    pub fn diagnose(&self) -> io::Result<Value> {
        let state_file = self.updates.join(JOURNAL);
        let update_lock = self.updates.join(UPDATE_LOCK);
        let install_log = self.updates.join("install-log.jsonl");
        let launcher_log = self.updates.join("launcher.log");
        Ok(json!({
            "target": native_target(),
            "release_root": self.root,
            "current": self.current()?,
            "previous": self.previous()?,
            "status": self.status_report()?,
            "paths": {
                "updates": self.updates,
                "state_file": state_file,
                "update_checkpoint": self.updates.join(CHECKPOINT),
                "update_lock": update_lock,
                "current_pointer": self.root.join("current.json"),
                "previous_pointer": self.root.join("previous.json"),
                "install_log": install_log,
                "launcher_log": launcher_log
            },
            "recent_install_events": read_tail(&install_log)?,
            "recent_launcher_events": read_tail(&launcher_log)?,
        }))
    }

    pub(super) fn log_transition(&self, state: &Status) {
        let phase = serde_json::to_value(state.state)
            .ok()
            .and_then(|encoded| encoded.as_str().map(str::to_ascii_lowercase));
        self.write_diagnostic(
            "install-log.jsonl",
            json!({
                "phase": phase,
                "timestamp": state.updated_at,
                "generation": state.generation,
                "candidate": state.candidate,
                "failure_code": state.last_failure_reason,
            }),
        );
    }

    pub(super) fn log_launcher(&self, event: &'static str, detail: Value) {
        self.write_diagnostic(
            "launcher.log",
            json!({
                "event": event,
                "timestamp": now(),
                "detail": detail,
            }),
        );
    }

    fn write_diagnostic(&self, file: &'static str, record: Value) {
        if let Err(error) = append(&self.updates.join(file), record) {
            agent_telemetry::event!(Debug, "could not append update diagnostics");
            tracing::debug!(target: "codeagent_updates", kind = ?error.kind(), "could not append update diagnostics");
        }
    }
}

fn append(path: &Path, record: Value) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "update log is not a regular file",
            ));
        }
        _ => {}
    }
    let mut line = serde_json::to_vec(&record)?;
    line.push(b'\n');
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    if file.metadata()?.len().saturating_add(line.len() as u64) > MAX_LOG {
        // Retain a bounded tail without changing ownership or replacing a file
        // that a diagnostic reader has open.
        let records = read_tail(path)?;
        file.set_len(0)?;
        for record in records {
            serde_json::to_writer(&mut file, &record)?;
            file.write_all(b"\n")?;
        }
    } else {
        file.seek(SeekFrom::End(0))?;
    }
    file.write_all(&line)
}

fn read_tail(path: &Path) -> io::Result<Vec<Value>> {
    let mut file = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => File::open(path)?,
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "update log is not a regular file",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))?;
    let mut bytes = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut bytes)?;
    let mut records: Vec<_> = bytes
        .rsplit(|&byte| byte == b'\n')
        .filter_map(|record| serde_json::from_slice(record).ok())
        .take(TAIL_RECORDS)
        .collect();
    records.reverse();
    Ok(records)
}
