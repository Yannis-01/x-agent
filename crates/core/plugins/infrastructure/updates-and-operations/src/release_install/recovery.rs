//! Recovery runs under the update lock. Keep the pointer transaction independent of its status.

use super::{
    Build, Phase, ReleaseInstall, Status, VersionPointer, health_check, invalid, now,
    records::{Record, read_record},
    state_file::JournalFormat,
    write_atomic,
};
use serde::{Deserialize, Serialize};
use std::io;

pub(super) const CHECKPOINT: &str = "update-checkpoint.json";
const DAMAGED_STATE: &str = "update_state_corrupted";

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    generation: u64,
    activation: Option<Activation>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Activation {
    // A legacy installer publishes its build identity only after it runs.
    candidate: Option<Build>,
    previous: Option<Build>,
    prior_rollback: Option<Build>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pointers: Option<RollbackPointers>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RollbackPointers {
    previous: Option<VersionPointer>,
    prior_rollback: Option<VersionPointer>,
}

impl Activation {
    fn validate(&self) -> io::Result<()> {
        if let Some(candidate) = &self.candidate {
            candidate.validate()?;
            if self.previous.as_ref() == Some(candidate) {
                return Err(invalid("activation checkpoint has identical builds"));
            }
        } else if self.pointers.is_none() {
            return Err(invalid("installer checkpoint has no pointer snapshot"));
        }
        for build in [&self.previous, &self.prior_rollback].into_iter().flatten() {
            build.validate_installed()?;
        }
        if let Some(pointers) = &self.pointers
            && (pointers.previous.as_ref().map(|pointer| &pointer.build) != self.previous.as_ref()
                || pointers
                    .prior_rollback
                    .as_ref()
                    .map(|pointer| &pointer.build)
                    != self.prior_rollback.as_ref())
        {
            return Err(invalid(
                "activation checkpoint pointer identities do not match",
            ));
        }
        Ok(())
    }

    fn matches(&self, status: &Status, generation: u64) -> bool {
        status.generation == generation
            && match &self.candidate {
                Some(candidate) => {
                    status.installer.is_none() && status.candidate.as_ref() == Some(candidate)
                }
                None => status.installer.is_some(),
            }
            && status.previous == self.previous
            && status.prior_rollback == self.prior_rollback
    }
}

impl ReleaseInstall {
    pub fn status(&self) -> io::Result<Status> {
        self.status_from_journal(self.read_journal()?)
    }

    pub(super) fn status_from_journal(&self, journal: Record<JournalFormat>) -> io::Result<Status> {
        let mut status = match journal {
            Record::Valid(JournalFormat::Current(status, _)) => status,
            Record::Valid(JournalFormat::Legacy(legacy)) => legacy.status(),
            record @ (Record::Missing | Record::Damaged) => {
                let generation = self
                    .read_checkpoint()?
                    .into_valid()
                    .map_or(0, |checkpoint| checkpoint.generation);
                Status {
                    generation,
                    last_failure_reason: matches!(record, Record::Damaged)
                        .then(|| DAMAGED_STATE.into()),
                    ..Status::default()
                }
            }
        };
        if status.state == Phase::Staged
            && let Some(checkpoint) = self.read_checkpoint()?.into_valid()
        {
            let updated_at = status.updated_at;
            status.fail_stale_stage(checkpoint.generation)?;
            status.updated_at = updated_at;
        }
        self.apply_legacy_reset(&mut status);
        Ok(status)
    }

    pub(super) fn begin_attempt(&self, state: &mut Status) -> io::Result<()> {
        let current = self.bootable_pointer("current.json")?;
        let current = match current {
            Some(_) => current,
            None => self.bootable_pointer("previous.json")?,
        };
        state.begin(current)?;
        // Reserve the next generation before a worker can receive it. A damaged journal
        // must not let an old one-time task match a new download.
        self.finish_activation(state.generation)?;
        self.save(state)
    }

    pub(super) fn keeps_download(&self, generation: u64) -> io::Result<bool> {
        Ok(self
            .read_checkpoint()?
            .into_valid()
            .is_some_and(|checkpoint| {
                checkpoint.generation == generation && checkpoint.activation.is_none()
            }))
    }

    pub(super) fn record_activation(
        &self,
        status: &Status,
        previous: Option<&VersionPointer>,
        prior_rollback: Option<&VersionPointer>,
    ) -> io::Result<()> {
        let installer = status.installer.is_some();
        if !installer && status.candidate.is_none() {
            return Err(invalid("activation has no candidate"));
        }
        let activation = Activation {
            candidate: status.candidate.clone(),
            previous: status.previous.clone(),
            prior_rollback: status.prior_rollback.clone(),
            pointers: (installer || previous.is_some() || prior_rollback.is_some()).then(|| {
                RollbackPointers {
                    previous: previous.cloned(),
                    prior_rollback: prior_rollback.cloned(),
                }
            }),
        };
        activation.validate()?;
        self.write_checkpoint(&Checkpoint {
            generation: status.generation,
            activation: Some(activation),
        })
    }

    pub(super) fn finish_activation(&self, generation: u64) -> io::Result<()> {
        self.write_checkpoint(&Checkpoint {
            generation,
            activation: None,
        })
    }

    pub(super) fn activation_unresolved(&self) -> io::Result<bool> {
        #[cfg(windows)]
        if self.windows_elevation_pending()? {
            return Ok(true);
        }
        let checkpoint = self.read_checkpoint()?;
        let journal = self.read_journal()?;
        // A busy lock allows the old service to start during ordinary download. An
        // unresolved switch requires the lock holder to finish before selecting a binary.
        Ok(match checkpoint {
            Record::Damaged => true,
            Record::Valid(Checkpoint {
                activation: Some(_),
                ..
            }) => true,
            _ => match journal {
                Record::Damaged => true,
                Record::Valid(JournalFormat::Current(state, _)) => {
                    matches!(state.state, Phase::Switching | Phase::HealthChecking)
                }
                Record::Valid(JournalFormat::Legacy(state)) => state.was_switching(),
                Record::Missing => false,
            },
        })
    }

    pub(super) fn recover_state(&self) -> io::Result<(Status, bool)> {
        #[cfg(windows)]
        self.recover_windows_elevation()?;
        let (mut status, restored) = self.recover_install_state()?;
        if self.apply_legacy_reset(&mut status) {
            status.updated_at = now();
            self.save(&status)?;
        } else {
            // A primary write may have succeeded just before the process or config path was lost.
            self.refresh_legacy_state(&status);
        }
        Ok((status, restored))
    }

    fn recover_install_state(&self) -> io::Result<(Status, bool)> {
        let journal = self.read_journal()?;
        let checkpoint = self.read_checkpoint()?;
        let repair_checkpoint = matches!(&checkpoint, Record::Damaged);
        let checkpoint = checkpoint.into_valid();
        let generation = checkpoint.as_ref().map_or(0, |saved| saved.generation);
        if let Some(activation) = checkpoint.and_then(|saved| saved.activation) {
            return self.recover_activation(journal, generation, activation);
        }

        match journal {
            Record::Valid(JournalFormat::Current(mut status, _)) => {
                if status.fail_stale_stage(generation)? {
                    self.save(&status)?;
                    self.clear_silent_stage();
                    return Ok((status, false));
                }
                status.generation = status.generation.max(generation);
                let restored = self.recover(&mut status)?;
                if repair_checkpoint {
                    self.finish_activation(status.generation)?;
                }
                Ok((status, restored))
            }
            Record::Valid(JournalFormat::Legacy(legacy)) => {
                let restoring = legacy.was_switching();
                let mut status = legacy.status();
                status.generation = status.generation.max(generation);
                if restoring {
                    let previous = match status.previous.as_ref() {
                        Some(previous) if self.version_executable(previous)?.is_some() => {
                            Some(self.pointer_for_build(previous))
                        }
                        _ => self.bootable_version_pointer("previous.json")?,
                    };
                    self.write_pointer("current.json", previous.as_ref())?;
                    self.write_pointer("previous.json", None)?;
                    status.confirmed = previous.map(|pointer| pointer.build);
                }
                status.updated_at = now();
                self.save(&status)?;
                self.finish_activation(status.generation)?;
                Ok((status, restoring))
            }
            Record::Missing if !repair_checkpoint => {
                let confirmed = match self.bootable_pointer("current.json")? {
                    Some(current) => Some(current),
                    None => self.bootable_pointer("previous.json")?,
                };
                Ok((
                    Status {
                        confirmed,
                        generation,
                        ..Status::default()
                    },
                    false,
                ))
            }
            Record::Missing | Record::Damaged => {
                let current = self.bootable_pointer("current.json")?;
                let confirmed = if let Some(current) = &current
                    && let Some(executable) = self.version_executable(current)?
                    && health_check(&executable).is_ok()
                {
                    Some(current.clone())
                } else {
                    // Older builds had no separate activation checkpoint. Recheck the current
                    // binary before using it, and keep the complete previous build as the fallback.
                    let previous = self.bootable_version_pointer("previous.json")?;
                    self.write_pointer("current.json", previous.as_ref())?;
                    self.write_pointer("previous.json", None)?;
                    previous.map(|pointer| pointer.build)
                };
                let restored = current.is_some() && confirmed != current;
                let mut status = Status {
                    confirmed,
                    generation: if generation == 0 {
                        now().saturating_mul(1000)
                    } else {
                        generation
                    },
                    updated_at: now(),
                    ..Status::default()
                };
                status.record_failure(DAMAGED_STATE);
                self.save(&status)?;
                self.finish_activation(status.generation)?;
                Ok((status, restored))
            }
        }
    }

    fn recover_activation(
        &self,
        journal: Record<JournalFormat>,
        generation: u64,
        activation: Activation,
    ) -> io::Result<(Status, bool)> {
        let mut status = match journal {
            Record::Valid(JournalFormat::Current(status, _)) => status,
            Record::Valid(JournalFormat::Legacy(legacy)) => legacy.status(),
            Record::Missing | Record::Damaged => Status::default(),
        };
        let pointers = activation
            .pointers
            .clone()
            .unwrap_or_else(|| RollbackPointers {
                previous: activation
                    .previous
                    .as_ref()
                    .map(|build| self.pointer_for_build(build)),
                prior_rollback: activation
                    .prior_rollback
                    .as_ref()
                    .map(|build| self.pointer_for_build(build)),
            });
        if activation.matches(&status, generation) {
            match status.state {
                Phase::Committed
                    if let Some(candidate) = status.candidate.as_ref()
                        && status.confirmed.as_ref() == Some(candidate)
                        && if status.installer.is_some() {
                            self.version_executable(candidate)?.is_some()
                        } else {
                            self.native_executable(candidate)?.is_some()
                        } =>
                {
                    let build_time = self
                        .staged_build_time(&status)
                        .or_else(|| self.pointer_for_build(candidate).build_time);
                    let mut current = VersionPointer::switching(
                        candidate.clone(),
                        build_time,
                        pointers.previous.as_ref(),
                        generation,
                    );
                    current.confirm(status.updated_at)?;
                    self.write_pointer("previous.json", pointers.previous.as_ref())?;
                    self.write_pointer("current.json", Some(&current))?;
                    self.finish_activation(generation)?;
                    return Ok((status, false));
                }
                Phase::Switching | Phase::HealthChecking => {
                    self.rollback(
                        &mut status,
                        "activation_interrupted",
                        pointers.previous.as_ref(),
                        pointers.prior_rollback.as_ref(),
                    )?;
                    self.finish_activation(generation)?;
                    return Ok((status, true));
                }
                Phase::Installing if activation.candidate.is_none() => {
                    self.rollback(
                        &mut status,
                        "activation_interrupted",
                        pointers.previous.as_ref(),
                        pointers.prior_rollback.as_ref(),
                    )?;
                    self.finish_activation(generation)?;
                    return Ok((status, true));
                }
                Phase::Installing => {
                    status.fail("activation_interrupted")?;
                    self.save(&status)?;
                    self.finish_activation(generation)?;
                    return Ok((status, false));
                }
                _ => {}
            }
        }

        self.write_pointer("current.json", pointers.previous.as_ref())?;
        self.write_pointer("previous.json", pointers.prior_rollback.as_ref())?;
        if status.state != Phase::RolledBack || !activation.matches(&status, generation) {
            // Do not activate or remove a candidate when its progress journal was lost.
            status = Status {
                generation: status.generation.max(generation),
                confirmed: activation.previous.clone(),
                failure_count: status.failure_count,
                updated_at: now(),
                last_check_at: status.last_check_at,
                ..Status::default()
            };
            status.record_failure("activation_interrupted_after_state_loss");
            self.save(&status)?;
        }
        self.finish_activation(status.generation)?;
        Ok((status, true))
    }

    pub(super) fn native_checkpoint_generation(&self) -> io::Result<Option<u64>> {
        Ok(self
            .read_checkpoint()?
            .into_valid()
            .map(|checkpoint| checkpoint.generation))
    }

    fn read_checkpoint(&self) -> io::Result<Record<Checkpoint>> {
        let checkpoint = read_record(&self.updates.join(CHECKPOINT))?;
        if let Record::Valid(Checkpoint {
            activation: Some(activation),
            ..
        }) = &checkpoint
            && activation.validate().is_err()
        {
            return Ok(Record::Damaged);
        }
        Ok(checkpoint)
    }

    fn write_checkpoint(&self, checkpoint: &Checkpoint) -> io::Result<()> {
        self.remember_lock_generation(checkpoint.generation)?;
        write_atomic(
            &self.updates.join(CHECKPOINT),
            &serde_json::to_vec(checkpoint)?,
        )
    }
}
