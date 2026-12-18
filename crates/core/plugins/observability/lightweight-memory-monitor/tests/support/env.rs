//! Test helper for the three configuration environment variables.
//! The environment plugin reads the live process environment, so tests set real variables.
//! Every test binary that sets them does it under one lock, because the tests of a binary run in parallel.

use std::sync::{Mutex, MutexGuard};

const NAMES: [&str; 3] = [
    "CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_SAMPLING_ENABLED",
    "CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_SAMPLING_INTERVAL_SECONDS",
    "CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_HOST_MEMORY_ENABLED",
];

static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Holds the environment lock and restores the three variables when dropped.
pub struct Guard {
    _lock: MutexGuard<'static, ()>,
    saved: [Option<std::ffi::OsString>; 3],
}

/// Sets one of the three variables to `value`; `None` unsets it.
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

/// Overrides the three variables for the rest of the guard's life.
/// # Panics
/// Panics when a variable value is not representable in the process environment.
pub fn with_variables(
    sampling_enabled: Option<&str>,
    interval_seconds: Option<&str>,
    host_memory_enabled: Option<&str>,
) -> Guard {
    let lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let saved = NAMES.map(std::env::var_os);
    for (name, value) in
        NAMES
            .into_iter()
            .zip([sampling_enabled, interval_seconds, host_memory_enabled])
    {
        set(name, value);
    }
    Guard { _lock: lock, saved }
}

/// Removes all three variables from the process environment.
/// # Panics
/// Panics when a variable value is not representable in the process environment.
pub fn clear() -> Guard {
    with_variables(None, None, None)
}

impl Drop for Guard {
    fn drop(&mut self) {
        for (name, saved) in NAMES.into_iter().zip(self.saved.iter()) {
            match saved {
                Some(value) => set(name, value.to_str()),
                None => set(name, None),
            }
        }
    }
}
