//! Cross-process consolidation lock with PID body and mtime timestamp.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tracing::warn;

const LOCK_FILE: &str = ".consolidate-lock";

/// Process liveness probe port.
pub trait ProcessProbe: Send + Sync {
    /// Whether the PID is currently alive.
    fn is_alive(&self, pid: u32) -> bool;
}

/// Default process probe.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultProcessProbe;

impl ProcessProbe for DefaultProcessProbe {
    fn is_alive(&self, pid: u32) -> bool {
        if pid == 0_u32 {
            return false;
        }
        #[cfg(unix)]
        {
            Path::new("/proc").join(pid.to_string()).exists()
        }
        #[cfg(windows)]
        {
            let output = std::process::Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/NH"])
                .output();
            match output {
                Ok(output) => {
                    let text = String::from_utf8_lossy(&output.stdout);
                    text.contains(&pid.to_string())
                }
                Err(_) => false,
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            false
        }
    }
}

/// Default process probe instance.
pub fn default_process_probe() -> DefaultProcessProbe {
    DefaultProcessProbe
}

/// File modification time in Unix milliseconds.
pub fn file_mtime_ms(path: &Path) -> Option<i64> {
    let metadata = fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(duration.as_millis()).ok()
}

fn lock_path(memory_dir: &str) -> PathBuf {
    Path::new(memory_dir).join(LOCK_FILE)
}

/// Read last consolidated timestamp from lock mtime (single stat).
pub fn read_last_consolidated_at(memory_dir: &str) -> i64 {
    file_mtime_ms(&lock_path(memory_dir)).unwrap_or(0_i64)
}

fn parse_lock_pid(content: &str) -> Option<u32> {
    let text = content.trim();
    if text.is_empty() {
        return None;
    }
    text.parse::<u32>().ok().filter(|pid| *pid != 0_u32)
}

/// Snapshot of the consolidation lock holder and age.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsolidationLockInspection {
    /// Whether the lock file exists.
    pub exists: bool,
    /// Lock mtime in Unix milliseconds.
    pub mtime_ms: i64,
    /// Parsed holder PID, when the body is a valid non-zero PID.
    pub pid: Option<u32>,
    /// Whether the parsed holder PID is currently alive.
    pub holder_alive: bool,
    /// Whether the lock is older than the stale threshold.
    pub stale: bool,
}

impl ConsolidationLockInspection {
    /// A lock is reclaimable when its holder is dead/invalid or it is stale.
    pub fn is_reclaimable(&self) -> bool {
        self.exists && (!self.holder_alive || self.stale)
    }
}

/// Inspect the lock without modifying it.
pub fn inspect_consolidation_lock(
    memory_dir: &str,
    now_ms: i64,
    stale_ms: i64,
    probe: &dyn ProcessProbe,
) -> ConsolidationLockInspection {
    let path = lock_path(memory_dir);
    let Some(mtime_ms) = file_mtime_ms(&path) else {
        return ConsolidationLockInspection {
            exists: false,
            mtime_ms: 0_i64,
            pid: None,
            holder_alive: false,
            stale: false,
        };
    };
    let pid = fs::read_to_string(&path)
        .ok()
        .and_then(|content| parse_lock_pid(&content));
    let holder_alive = pid.is_some_and(|holder| probe.is_alive(holder));
    let stale = age_ms(now_ms, mtime_ms) >= stale_ms;
    ConsolidationLockInspection {
        exists: true,
        mtime_ms,
        pid,
        holder_alive,
        stale,
    }
}

fn age_ms(now_ms: i64, timestamp_ms: i64) -> i64 {
    if timestamp_ms <= 0_i64 {
        return i64::MAX;
    }
    now_ms.saturating_sub(timestamp_ms).max(0_i64)
}

/// Last-consolidated timestamp used by the schedule gate.
///
/// A reclaimable lock (dead/invalid PID or stale) must not hold the 24h time
/// gate; only a live, fresh lock contributes its mtime as the last run time.
pub fn schedule_last_consolidated_at(
    memory_dir: &str,
    now_ms: i64,
    stale_ms: i64,
    probe: &dyn ProcessProbe,
) -> i64 {
    let lock = inspect_consolidation_lock(memory_dir, now_ms, stale_ms, probe);
    if lock.is_reclaimable() {
        0_i64
    } else {
        lock.mtime_ms
    }
}

/// Try to acquire the lock using a specific PID (tests / production).
pub fn try_acquire_consolidation_lock_as(
    memory_dir: &str,
    pid: u32,
    now_ms: i64,
    stale_ms: i64,
    probe: &dyn ProcessProbe,
) -> Option<i64> {
    let path = lock_path(memory_dir);
    if let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return None;
    }
    let prior_mtime = file_mtime_ms(&path).unwrap_or(0_i64);
    if prior_mtime > 0_i64 && age_ms(now_ms, prior_mtime) < stale_ms {
        let holder_alive = fs::read_to_string(&path)
            .ok()
            .and_then(|content| parse_lock_pid(&content))
            .is_some_and(|holder| probe.is_alive(holder));
        if holder_alive {
            return None;
        }
    }
    let token = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_nanos())
        .unwrap_or(0_u128);
    let temp = path.with_file_name(format!(".consolidate-lock.tmp-{pid}-{token}"));
    let body = pid.to_string();
    if fs::write(&temp, body.as_bytes()).is_err() {
        return None;
    }
    if fs::rename(&temp, &path).is_err() {
        let _ = fs::remove_file(&temp);
        return None;
    }
    // Give concurrent reclaimers a chance to overwrite the lock so read-back
    // verification makes the last writer win deterministically.
    std::thread::sleep(Duration::from_millis(2_u64));
    let confirmed = fs::read_to_string(&path)
        .map(|content| content.trim() == body)
        .unwrap_or(false);
    if confirmed { Some(prior_mtime) } else { None }
}

/// Try to acquire the lock as the current process.
pub fn try_acquire_consolidation_lock(
    memory_dir: &str,
    now_ms: i64,
    stale_ms: i64,
    probe: &dyn ProcessProbe,
) -> Option<i64> {
    try_acquire_consolidation_lock_as(memory_dir, std::process::id(), now_ms, stale_ms, probe)
}

/// Roll back the lock: clear PID body + restore prior mtime, or delete when prior=0.
pub fn rollback_consolidation_lock(memory_dir: &str, prior_mtime_ms: i64) {
    let path = lock_path(memory_dir);
    if prior_mtime_ms <= 0_i64 {
        if let Err(error) = fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            agent_telemetry::event!(Warn, "memory_dream_lock_rollback_failed");
            warn!(
                target: "codeagent_memory_dream",
                error_kind = ?error.kind(),
                "memory_dream_lock_rollback_failed"
            );
        }
        return;
    }
    let result = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .and_then(|mut file| {
            file.write_all(b"")?;
            let target = UNIX_EPOCH + Duration::from_millis(prior_mtime_ms.max(0_i64) as u64);
            file.set_modified(target)
        });
    if let Err(error) = result {
        agent_telemetry::event!(Warn, "memory_dream_lock_rollback_failed");
        warn!(
            target: "codeagent_memory_dream",
            error_kind = ?error.kind(),
            "memory_dream_lock_rollback_failed"
        );
    }
}
