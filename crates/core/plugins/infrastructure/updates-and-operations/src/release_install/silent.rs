use super::{ReleaseInstall, now, write_atomic};
use serde::{Deserialize, Serialize};
use std::io;

const MAX_FAILURES: u32 = 3;
const FAILURE_WINDOW: u64 = 24 * 60 * 60;
const JUST_STAGED: &str = "just-staged.json";

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FailureState {
    count: u32,
    timestamp: u64,
    last_time: u64,
    last_result: Option<Attempt>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Attempt {
    Success,
    Failed,
}

impl ReleaseInstall {
    pub(crate) fn silent_suppressed(&self) -> io::Result<bool> {
        Ok(self.silent_failures(now())?.count >= MAX_FAILURES)
    }

    /// Called under the same operation lock used for interactive preparation.
    pub(crate) fn record_silent_result(&self, success: bool) -> io::Result<()> {
        let stamp = now();
        let mut failures = self.silent_failures(stamp)?;
        if success || failures.count == 0 {
            failures.timestamp = stamp;
        }
        failures.last_time = stamp;
        failures.count = if success {
            0
        } else {
            failures.count.saturating_add(1)
        };
        failures.last_result = Some(if success {
            Attempt::Success
        } else {
            Attempt::Failed
        });
        write_atomic(
            &self.updates.join("silent-update-failures.json"),
            &serde_json::to_vec(&failures)?,
        )?;
        if success && let Some(version) = self.status()?.staged_version() {
            write_atomic(
                &self.updates.join(JUST_STAGED),
                &serde_json::to_vec(&serde_json::json!({
                    "timestamp": stamp, "candidate_version": version
                }))?,
            )?;
        }
        Ok(())
    }

    pub(super) fn clear_silent_stage(&self) {
        if let Err(error) = std::fs::remove_file(self.updates.join(JUST_STAGED))
            && error.kind() != io::ErrorKind::NotFound
        {
            agent_telemetry::event!(Warn, "could not remove obsolete silent update marker");
            tracing::warn!(target: "codeagent_updates", kind = ?error.kind(), "could not remove obsolete silent update marker");
        }
    }

    fn silent_failures(&self, stamp: u64) -> io::Result<FailureState> {
        let saved: FailureState = self
            .read_json(&self.updates.join("silent-update-failures.json"))?
            .unwrap_or_default();
        if stamp.saturating_sub(saved.timestamp) >= FAILURE_WINDOW {
            Ok(FailureState::default())
        } else {
            Ok(saved)
        }
    }
}
