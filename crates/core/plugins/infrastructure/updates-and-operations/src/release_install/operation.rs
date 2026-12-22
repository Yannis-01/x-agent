use super::{Phase, ReleaseInstall, ReleaseLock, ReleaseSelection, Status};
use std::io;

impl ReleaseInstall {
    /// A confirmed backend rule can supersede a staged candidate under both locks.
    pub(crate) fn reconcile_forced_stage(
        &self,
        _operation: &ReleaseLock,
        target: &ReleaseSelection,
        digest: Option<&str>,
    ) -> io::Result<Option<String>> {
        let _lock = self.update_lock()?;
        let (mut state, _) = self.recover_state()?;
        let Some(version) = state.staged_version() else {
            return Ok(None);
        };
        if state.staged_matches(target, digest) {
            return Ok(Some(version.to_owned()));
        }
        self.withdraw_preparation(&mut state)?;
        Ok(None)
    }

    /// Cancel the exact online generation while its parent still owns the operation lock.
    pub(crate) fn supersede_online_attempt(
        &self,
        _operation: &ReleaseLock,
        generation: u64,
    ) -> io::Result<()> {
        let _lock = self.update_lock()?;
        let mut state = self.status()?;
        if state.generation == generation {
            self.withdraw_preparation(&mut state)?;
        }
        Ok(())
    }

    fn withdraw_preparation(&self, state: &mut Status) -> io::Result<()> {
        let protected = [self.current()?, self.previous()?];
        let (build, installer) = state.supersede_preparation()?;
        // Reserve the new generation before replacing the journal. Even if this
        // process stops between the two writes, the old generation cannot activate.
        self.finish_activation(state.generation)?;
        self.save(state)?;
        agent_telemetry::event!(Info, "update preparation superseded by a forced target");
        tracing::info!(target: "codeagent_updates", generation = state.generation, "update preparation superseded by a forced target");
        self.clear_silent_stage();
        if let Some(installer) = installer {
            self.cleanup_installer(installer.kind);
        }
        if let Some(build) = build
            && protected
                .iter()
                .flatten()
                .all(|entry| !entry.same_directory(&build))
        {
            self.remove_version(&build);
        }
        Ok(())
    }

    pub(super) fn online_download_state(&self, generation: u64) -> io::Result<Status> {
        let state = self.status()?;
        if state.generation != generation
            || state.state != Phase::Downloading
            || !self.keeps_download(generation)?
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "stale update task",
            ));
        }
        Ok(state)
    }

    /// The parent holds operation.lock until the worker exits or the download has failed.
    pub(crate) fn begin_online_prepare(&self) -> io::Result<u64> {
        let _lock = self.update_lock()?;
        let (mut state, _) = self.recover_state()?;
        if state.state == Phase::Staged {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "an update is already staged",
            ));
        }
        self.begin_attempt(&mut state)?;
        self.advance(&mut state, Phase::Prechecking)?;
        self.advance(&mut state, Phase::Downloading)?;
        Ok(state.generation)
    }

    pub(crate) fn fail_online_prepare(
        &self,
        generation: u64,
        reason: &'static str,
    ) -> io::Result<()> {
        let _lock = self.update_lock()?;
        let mut state = self.status()?;
        if state.generation == generation
            && matches!(
                state.state,
                Phase::Checking
                    | Phase::Prechecking
                    | Phase::Downloading
                    | Phase::VerifyingArtifact
                    | Phase::Extracting
                    | Phase::VerifyingPayload
            )
        {
            state.fail(reason)?;
            self.save(&state)?;
        }
        Ok(())
    }
}
