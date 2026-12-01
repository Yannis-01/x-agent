use super::installer::InstallerCandidate;
use super::{Build, invalid, now};
use serde::{Deserialize, Serialize};
use std::io;

#[cfg(test)]
#[path = "../../tests/unit/release_install/journal/tests.rs"]
mod tests;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Phase {
    #[default]
    Idle,
    Checking,
    Prechecking,
    Downloading,
    VerifyingArtifact,
    Extracting,
    VerifyingPayload,
    Staged,
    WaitingForExit,
    Installing,
    Switching,
    HealthChecking,
    Committed,
    Failed,
    RolledBack,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub state: Phase,
    pub candidate: Option<Build>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) candidate_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) manifest_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) installer: Option<InstallerCandidate>,
    pub confirmed: Option<Build>,
    pub previous: Option<Build>,
    #[serde(default)]
    pub(super) prior_rollback: Option<Build>,
    pub generation: u64,
    pub updated_at: u64,
    pub ready_at: Option<u64>,
    pub failure_count: u32,
    pub last_failure_reason: Option<String>,
    pub last_check_at: Option<u64>,
}

impl Status {
    pub(super) fn validate(&self) -> io::Result<()> {
        if let Some(installer) = &self.installer {
            installer.validate()?;
        }
        if let Some(candidate) = &self.candidate {
            if let Some(installer) = &self.installer {
                candidate.validate_installed()?;
                if !installer.target.matches(candidate) {
                    return Err(invalid(
                        "installed build does not match the installer target",
                    ));
                }
            } else {
                candidate.validate()?;
            }
        }
        for build in [&self.confirmed, &self.previous, &self.prior_rollback]
            .into_iter()
            .flatten()
        {
            build.validate_installed()?;
        }
        if matches!(
            self.state,
            Phase::Staged | Phase::WaitingForExit | Phase::Installing | Phase::Switching
        ) && self.candidate.is_none()
            && self.installer.is_none()
            || matches!(self.state, Phase::HealthChecking | Phase::Committed)
                && self.candidate.is_none()
        {
            return Err(invalid("release state is missing its candidate"));
        }
        Ok(())
    }

    pub(crate) fn staged_version(&self) -> Option<&str> {
        if self.state != Phase::Staged {
            return None;
        }
        self.candidate
            .as_ref()
            .map(|build| build.version.as_str())
            .or_else(|| {
                self.installer
                    .as_ref()
                    .map(|installer| installer.target.candidate_version.as_str())
            })
    }

    pub(crate) fn staged_commit_id(&self) -> Option<&str> {
        self.candidate
            .as_ref()
            .map(|build| build.commit_id.as_str())
            .or_else(|| {
                self.installer
                    .as_ref()
                    .and_then(|installer| installer.target.candidate_commit_id.as_deref())
            })
    }

    pub(crate) fn staged_sha256(&self) -> Option<String> {
        self.candidate_sha256.clone().or_else(|| {
            self.installer
                .as_ref()
                .map(|installer| installer.sha256.clone())
        })
    }

    pub(crate) fn staged_matches(
        &self,
        target: &super::ReleaseSelection,
        sha256: Option<&str>,
    ) -> bool {
        use crate::releases::same_commit;

        if self.staged_version() != Some(target.candidate_version.as_str()) {
            return false;
        }
        let commit = target.candidate_commit_id.as_deref();
        if let Some(build) = &self.candidate {
            let digest_matches = sha256.is_some_and(|expected| {
                self.candidate_sha256
                    .as_deref()
                    .is_some_and(|actual| actual.eq_ignore_ascii_case(expected))
            });
            if sha256.is_some() && !digest_matches {
                return false;
            }
            return commit.is_none_or(|commit| same_commit(commit, &build.commit_id));
        }
        let Some(installer) = &self.installer else {
            return false;
        };
        let commit_matches = commit
            .zip(installer.target.candidate_commit_id.as_deref())
            .is_some_and(|(expected, staged)| same_commit(expected, staged));
        let digest_matches =
            sha256.is_some_and(|expected| expected.eq_ignore_ascii_case(&installer.sha256));
        if commit.is_some() && installer.target.candidate_commit_id.is_some() {
            commit_matches && sha256.is_none_or(|_| digest_matches)
        } else {
            digest_matches
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) fn staged_installer_matches(&self, target: &super::ReleaseSelection) -> bool {
        self.state == Phase::Staged
            && self
                .installer
                .as_ref()
                .is_some_and(|installer| &installer.target == target)
    }

    pub(super) fn begin(&mut self, current: Option<Build>) -> io::Result<()> {
        self.transition(Phase::Checking)?;
        self.advance_generation()?;
        self.confirmed = current;
        self.candidate = None;
        self.candidate_sha256 = None;
        self.manifest_required = false;
        self.installer = None;
        self.previous = None;
        self.prior_rollback = None;
        self.ready_at = None;
        self.last_check_at = Some(self.updated_at);
        Ok(())
    }

    pub(super) fn supersede_preparation(
        &mut self,
    ) -> io::Result<(Option<Build>, Option<InstallerCandidate>)> {
        if !matches!(
            self.state,
            Phase::Idle
                | Phase::Checking
                | Phase::Prechecking
                | Phase::Downloading
                | Phase::VerifyingArtifact
                | Phase::Extracting
                | Phase::VerifyingPayload
                | Phase::Staged
                | Phase::Failed
        ) {
            return Err(invalid("only an unactivated preparation can be superseded"));
        }
        self.advance_generation()?;
        self.state = Phase::Idle;
        self.updated_at = now();
        self.ready_at = None;
        self.candidate_sha256 = None;
        self.manifest_required = false;
        Ok((self.candidate.take(), self.installer.take()))
    }

    pub(super) fn fail_stale_stage(&mut self, generation: u64) -> io::Result<bool> {
        if self.state == Phase::Staged && self.generation < generation {
            self.generation = generation;
            self.ready_at = None;
            self.fail("stale_staged_generation")?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn advance_generation(&mut self) -> io::Result<()> {
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| invalid("release generation exhausted"))?;
        Ok(())
    }

    pub(super) fn fail(&mut self, reason: &'static str) -> io::Result<()> {
        self.transition(Phase::Failed)?;
        self.record_failure(reason);
        Ok(())
    }

    pub(super) fn record_failure(&mut self, reason: &'static str) {
        self.failure_count = self.failure_count.saturating_add(1);
        self.last_failure_reason = Some(reason.to_owned());
    }

    pub(super) fn transition(&mut self, next: Phase) -> io::Result<()> {
        use Phase::*;
        let permitted = matches!(
            (self.state, next),
            (Idle | Failed | RolledBack | Committed, Checking)
                | (Checking, Prechecking)
                | (Prechecking, Idle | Downloading | VerifyingArtifact)
                | (Downloading, VerifyingArtifact)
                | (VerifyingArtifact, Idle | Extracting | VerifyingPayload)
                | (Extracting, VerifyingPayload)
                | (VerifyingPayload, Staged)
                | (Staged, WaitingForExit | Idle)
                | (WaitingForExit, Installing)
                | (Installing, Switching | RolledBack)
                | (Switching, HealthChecking | RolledBack)
                | (HealthChecking, Committed | RolledBack)
                | (
                    Checking
                        | Prechecking
                        | Downloading
                        | VerifyingArtifact
                        | Extracting
                        | VerifyingPayload
                        | Staged
                        | WaitingForExit
                        | Installing,
                    Failed
                )
        );
        if !permitted {
            return Err(invalid("illegal release state transition"));
        }
        self.state = next;
        self.updated_at = now();
        if next == Staged {
            self.ready_at = Some(self.updated_at);
        }
        Ok(())
    }
}
