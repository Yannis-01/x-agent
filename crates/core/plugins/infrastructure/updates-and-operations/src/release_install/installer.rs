//! Staging and transactional activation of legacy installers.

use super::{
    ActivationOutcome, ReleaseInstall, ReleaseLock, ReleaseSelection, Status, invalid,
    task::decode_hex,
};
use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf};

#[cfg(any(windows, target_os = "linux", test))]
use super::{Phase, VersionPointer, health_check};
#[cfg(any(windows, target_os = "linux", test))]
use std::path::Path;

#[cfg(all(test, unix))]
#[path = "../../tests/unit/release_install/installer/tests.rs"]
mod tests;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) enum InstallerKind {
    #[default]
    #[serde(rename = "windowsInstaller")]
    Windows,
    #[serde(rename = "linuxX64Installer")]
    LinuxX64,
    #[serde(rename = "linuxArm64Installer")]
    LinuxArm64,
}

impl InstallerKind {
    pub(crate) fn from_linux_package(package_type: &str) -> Option<Self> {
        if package_type.eq_ignore_ascii_case("Linux_x64") {
            Some(Self::LinuxX64)
        } else if package_type.eq_ignore_ascii_case("Linux_arm64") {
            Some(Self::LinuxArm64)
        } else {
            None
        }
    }

    pub(crate) fn supported(self) -> bool {
        match self {
            Self::Windows => cfg!(windows),
            Self::LinuxX64 => cfg!(all(target_os = "linux", target_arch = "x86_64")),
            Self::LinuxArm64 => cfg!(all(target_os = "linux", target_arch = "aarch64")),
        }
    }

    pub(crate) fn package_type(self) -> &'static str {
        match self {
            Self::Windows => "Windows",
            Self::LinuxX64 => "Linux_x64",
            Self::LinuxArm64 => "Linux_arm64",
        }
    }

    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Windows => "exe",
            Self::LinuxX64 | Self::LinuxArm64 => "run",
        }
    }

    fn is_windows(&self) -> bool {
        *self == Self::Windows
    }

    #[cfg(any(windows, target_os = "linux", test))]
    fn failure_reason(self) -> &'static str {
        match self {
            Self::Windows => "windows_installer_activation_failed",
            Self::LinuxX64 | Self::LinuxArm64 => "linux_installer_activation_failed",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct InstallerCandidate {
    pub(super) target: ReleaseSelection,
    pub(super) sha256: String,
    #[serde(default, skip_serializing_if = "InstallerKind::is_windows")]
    pub(super) kind: InstallerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) build_time: Option<String>,
}

impl InstallerCandidate {
    pub(super) fn validate(&self) -> io::Result<()> {
        self.target.validate()?;
        decode_hex::<32>(&self.sha256)?;
        if self.signature.is_none() {
            return Err(invalid("invalid legacy installer authentication"));
        }
        if let Some(signature) = &self.signature {
            decode_hex::<64>(signature)?;
        }
        Ok(())
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub(super) struct InstallerInput {
    pub kind: InstallerKind,
    pub target: ReleaseSelection,
    pub build_time: Option<String>,
    pub expected: Option<[u8; 32]>,
    pub signature: Option<[u8; 64]>,
}

impl ReleaseInstall {
    pub(super) fn installer_path(&self, kind: InstallerKind) -> PathBuf {
        self.updates
            .join("staged-installer")
            .with_extension(kind.extension())
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub(super) fn stage_installer(
        &self,
        state: &mut Status,
        input: InstallerInput,
        source: impl std::io::Read,
    ) -> io::Result<super::PrepareOutcome> {
        use super::{MAX_ARCHIVE, PrepareOutcome, sync_dir};

        input.target.validate()?;
        if !input.kind.supported() || input.signature.is_none() {
            return Err(invalid("unsupported legacy installer for this platform"));
        }
        let destination = self.installer_path(input.kind);
        #[cfg(windows)]
        let verify = {
            let key = self.legacy_release_key()?;
            let expected = input
                .expected
                .as_ref()
                .ok_or_else(|| invalid("Windows installer digest is missing"))?;
            let signature = input
                .signature
                .as_ref()
                .ok_or_else(|| invalid("Windows installer signature is missing"))?;
            move |path: &Path| super::windows_installer::verify(path, expected, signature, &key)
        };
        #[cfg(target_os = "linux")]
        let verify = {
            let key = self.legacy_release_key()?;
            let signature = input
                .signature
                .as_ref()
                .ok_or_else(|| invalid("Linux installer signature is missing"))?;
            move |path: &Path| {
                super::linux_installer::verify(
                    path,
                    input.kind,
                    input.expected.as_ref(),
                    signature,
                    &key,
                )
            }
        };
        let mut pending = tempfile::Builder::new()
            .prefix(".legacy-installer-")
            .suffix(if input.kind.is_windows() {
                ".exe"
            } else {
                ".run"
            })
            .tempfile_in(&self.updates)?;
        if io::copy(&mut source.take(MAX_ARCHIVE + 1), &mut pending)? > MAX_ARCHIVE {
            return Err(invalid("legacy installer is too large"));
        }
        pending.as_file().sync_all()?;
        let pending = pending.into_temp_path();
        let staged = state.state == Phase::Staged;
        if !staged {
            self.advance(state, Phase::VerifyingArtifact)?;
        }
        let digest = verify(&pending)?;
        let sha256 = hex::encode(digest);
        if staged {
            if state.installer.as_ref().is_none_or(|existing| {
                existing.kind != input.kind
                    || existing.target != input.target
                    || existing.sha256 != sha256
            }) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "a different update is already staged",
                ));
            }
            if verify(&destination)? != digest {
                return Err(invalid("staged installer digest changed"));
            }
            return Ok(PrepareOutcome::Staged);
        }
        if state.confirmed.as_ref().is_some_and(|current| {
            input.target.candidate_commit_id.is_some() && input.target.matches(current)
        }) {
            self.advance(state, Phase::Idle)?;
            return Ok(PrepareOutcome::NoUpdateNeeded);
        }
        self.advance(state, Phase::VerifyingPayload)?;
        pending.persist(destination).map_err(|error| error.error)?;
        sync_dir(&self.updates)?;
        state.installer = Some(InstallerCandidate {
            target: input.target,
            sha256,
            kind: input.kind,
            signature: input.signature.map(hex::encode),
            build_time: input
                .build_time
                .filter(|time| super::valid_build_time(time)),
        });
        state.candidate_sha256 = None;
        state.manifest_required = false;
        self.advance(state, Phase::Staged)?;
        Ok(PrepareOutcome::Staged)
    }

    pub(super) fn activate_installer(
        &self,
        state: &mut Status,
        installer: InstallerCandidate,
        _operation: &ReleaseLock,
    ) -> io::Result<ActivationOutcome> {
        if !installer.kind.supported() {
            state.fail("unsupported_staged_installer")?;
            self.save(state)?;
            return Ok(ActivationOutcome::RolledBack);
        }
        #[cfg(windows)]
        let outcome = self.activate_installer_with(state, |path, _, digest| {
            let signature = installer
                .signature
                .as_deref()
                .ok_or_else(|| invalid("staged Windows installer signature is missing"))?;
            super::windows_installer::run(
                self,
                path,
                digest,
                &decode_hex(signature)?,
                &self.legacy_release_key()?,
            )
        })?;
        #[cfg(target_os = "linux")]
        let outcome = self.activate_installer_with(state, |path, root, digest| {
            let signature = installer
                .signature
                .as_deref()
                .ok_or_else(|| invalid("staged Linux installer signature is missing"))?;
            super::linux_installer::run(
                path,
                root,
                digest,
                installer.kind,
                &decode_hex(signature)?,
                &self.legacy_release_key()?,
                _operation,
            )
        })?;
        #[cfg(any(windows, target_os = "linux"))]
        {
            self.cleanup_installer(installer.kind);
            Ok(outcome)
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        Err(invalid("legacy installer activation is unsupported"))
    }

    pub(super) fn cleanup_installer(&self, kind: InstallerKind) {
        if let Err(error) = std::fs::remove_file(self.installer_path(kind))
            && error.kind() != io::ErrorKind::NotFound
        {
            agent_telemetry::event!(Warn, "could not remove staged installer");
            tracing::warn!(target: "codeagent_updates", kind = ?error.kind(), "could not remove staged installer");
        }
    }

    #[cfg(any(windows, target_os = "linux", test))]
    fn activate_installer_with(
        &self,
        state: &mut Status,
        run: impl FnOnce(&Path, &Path, &[u8; 32]) -> io::Result<()>,
    ) -> io::Result<ActivationOutcome> {
        let installer = state
            .installer
            .clone()
            .ok_or_else(|| invalid("staged installer has no selection"))?;
        let digest = decode_hex(&installer.sha256)?;
        let (rollback, prior) = self.activation_pointers(state)?;
        self.advance(state, Phase::WaitingForExit)?;
        self.advance(state, Phase::Installing)?;
        self.record_activation(state, rollback.as_ref(), prior.as_ref())?;
        self.advance(state, Phase::Switching)?;

        let run = run(&self.installer_path(installer.kind), &self.root, &digest);
        #[cfg(windows)]
        if self.windows_elevation_pending()? {
            let error = run
                .err()
                .unwrap_or_else(|| io::Error::other("elevated installer is pending"));
            self.log_launcher(
                "windows_installer_elevation_pending",
                serde_json::json!({"detail": error.to_string(), "os_code": error.raw_os_error()}),
            );
            return Err(io::Error::new(io::ErrorKind::WouldBlock, error));
        }

        let installed = run.and_then(|()| {
            let next = self
                .version_pointer("current.json")?
                .filter(|next| installer.target.matches(&next.build))
                .filter(|next| {
                    rollback
                        .as_ref()
                        .is_none_or(|old| !old.build.same_directory(&next.build))
                })
                .ok_or_else(|| invalid("installer did not publish the selected build"))?;
            let executable = self.resolve(true).map_err(|error| {
                io::Error::other(format!(
                    "installer published a build that the managed launcher cannot start: {error}"
                ))
            })?;
            if self.version_executable(&next.build)?.as_ref() != Some(&executable) {
                return Err(invalid("installer did not finish the selected build"));
            }
            Ok((next, executable))
        });
        let result = match installed {
            Ok((installed, executable)) => {
                let next = VersionPointer::switching(
                    installed.build.clone(),
                    installed.build_time.or(installer.build_time),
                    rollback.as_ref(),
                    state.generation,
                );
                state.candidate = Some(installed.build);
                self.write_pointer("previous.json", rollback.as_ref())?;
                self.write_pointer("current.json", Some(&next))?;
                self.advance(state, Phase::HealthChecking)?;
                health_check(&executable).map(|()| next)
            }
            Err(error) => Err(error),
        };
        match result {
            Ok(next) => self.commit_activation(state, next),
            Err(error) => {
                let reason = installer.kind.failure_reason();
                #[cfg(windows)]
                let reason = super::windows_installer::failure_reason(&error).unwrap_or(reason);
                self.log_launcher(
                    reason,
                    serde_json::json!({"detail": error.to_string(), "os_code": error.raw_os_error()}),
                );
                self.rollback(state, reason, rollback.as_ref(), prior.as_ref())?;
                self.finish_activation(state.generation)?;
                Ok(ActivationOutcome::RolledBack)
            }
        }
    }
}
