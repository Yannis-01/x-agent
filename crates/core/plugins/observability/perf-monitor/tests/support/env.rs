//! Test helper for the five configuration environment variables.
//! The environment plugin reads the live process environment, so tests set real variables.
//! Every test binary that sets them does it under one lock, because the tests of a binary run in parallel.

use std::sync::{Mutex, MutexGuard};

const NAMES: [&str; 5] = [
    "CODEAGENT_PERF_MONITOR",
    "CODEAGENT_PERF_SAMPLE_INTERVAL_MS",
    "CODEAGENT_PERF_MAX_FILE_BYTES",
    "CODEAGENT_PERF_MAX_RING_EVENTS",
    "CODEAGENT_PERF_LOG_PATH",
];

static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Holds the environment lock and restores the five variables when dropped.
pub struct Guard {
    _lock: MutexGuard<'static, ()>,
    saved: [Option<std::ffi::OsString>; 5],
}

impl Drop for Guard {
    fn drop(&mut self) {
        for (name, value) in NAMES.into_iter().zip(self.saved.iter()) {
            // SAFETY: `self._lock` is still held, so no other test reads or writes the
            // environment concurrently.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }
}

/// Sets one of the five variables to `value`; `None` unsets it.
fn set(name: &str, value: Option<&str>) {
    // SAFETY: the caller holds `ENV_LOCK`, so no other test in this binary reads or writes the
    // environment concurrently; the environment plugin reads the variables only while the guard lives.
    unsafe {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
}

/// Overrides the five variables in the order monitor, interval, bytes, ring, log path.
/// # Panics
/// Panics when a variable value is not representable in the process environment.
pub fn with_variables(
    monitor: Option<&str>,
    interval_ms: Option<&str>,
    max_file_bytes: Option<&str>,
    max_ring_events: Option<&str>,
    log_path: Option<&str>,
) -> Guard {
    let lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let saved = NAMES.map(std::env::var_os);
    for (name, value) in
        NAMES
            .into_iter()
            .zip([monitor, interval_ms, max_file_bytes, max_ring_events, log_path])
    {
        set(name, value);
    }
    Guard { _lock: lock, saved }
}

/// Removes all five variables from the process environment.
/// # Panics
/// Panics when a variable value is not representable in the process environment.
pub fn clear() -> Guard {
    with_variables(None, None, None, None, None)
}
