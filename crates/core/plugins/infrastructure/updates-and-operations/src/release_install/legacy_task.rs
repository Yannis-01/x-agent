//! Compatibility with the historical fixed-name executor task.

#[cfg(any(windows, target_os = "linux"))]
use super::installer::InstallerInput;
use super::{
    ArchiveExpectation, Build, InstallerKind, Phase, PrepareOutcome, ReleaseInstall,
    ReleaseSelection, Status,
    installation::read_public_key,
    invalid, native_package_type,
    roots::{home_directory, legacy_config_directory},
    strict_read,
    task::{decode_hex, take_task},
};
use crate::releases::{
    DownloadedFormat, ReleaseBackend, ReleaseQueryConfig, RemoteRelease, legacy_installer_kind,
    matches_platform, same_commit, valid_url,
};
use core_contracts::updates::UpdateError;
use serde::Deserialize;
use std::{
    env,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};
use tempfile::TempPath;
use url::Url;

const TASK_FILE: &str = "update-task.json";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LegacyTask {
    current_version: String,
    current_commit_id: Option<String>,
    current_build_time: Option<String>,
    candidate_version: String,
    candidate_commit_id: Option<String>,
    candidate_build_time: Option<String>,
    package_type: String,
    download_url: String,
    signature_url: Option<String>,
    sha256: Option<String>,
    local_path: Option<PathBuf>,
}

struct Artifact {
    file: File,
    signature: [u8; 64],
    _download: Option<TempPath>,
}

impl ReleaseInstall {
    /// Consume the historical task, retaining the native release trust and activation checks.
    pub async fn prepare_legacy_task(&self) -> io::Result<PrepareOutcome> {
        let _operation = self.operation_lock()?;
        let _update = self.update_lock()?;
        let external = self.legacy_task_root()?;
        let _external_lock = external.as_ref().map(Self::update_lock).transpose()?;
        if let Some(config) = &external {
            self.check_legacy_state_destination(config)?;
        }
        let source = external.as_ref().unwrap_or(self);
        let bytes = take_task(&source.updates.join(TASK_FILE))?;
        let task = serde_json::from_slice::<LegacyTask>(&bytes).map_err(io::Error::from);

        self.initialize_task_journal()?;
        let (mut state, _) = self.recover_state()?;
        let current = match self.bootable_pointer("current.json")? {
            Some(build) => Some(build),
            None => self.bootable_pointer("previous.json")?,
        };
        if let (Ok(task), Some(current)) = (&task, &current)
            && (task.current_version != current.version
                || task
                    .current_commit_id
                    .as_deref()
                    .is_some_and(|commit| !same_commit(commit, &current.commit_id)))
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "update task is for a different current release",
            ));
        }

        if let Some(config) = &external {
            self.bind_legacy_state(config, &state)?;
        }
        let result = if state.state == Phase::Staged {
            self.run_legacy_task(&mut state, task?, current.as_ref())
                .await
        } else {
            self.begin_attempt(&mut state)?;
            self.advance(&mut state, Phase::Prechecking)?;
            let result = match task {
                Ok(task) => {
                    self.run_legacy_task(&mut state, task, current.as_ref())
                        .await
                }
                Err(error) => Err(error),
            };
            self.finish_prepare(&mut state, result)
        };
        if result.is_ok() && external.is_some() {
            self.publish_legacy_state(&state)?;
        }
        result
    }

    fn legacy_task_root(&self) -> io::Result<Option<Self>> {
        let root = if let Some(configured) = legacy_config_directory()? {
            configured
        } else {
            match fs::symlink_metadata(self.updates.join(TASK_FILE)) {
                Ok(_) => return Ok(None),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    match self.legacy_state_root()? {
                        Some(root) => root,
                        None => home_directory()?.join(".cac"),
                    }
                }
                Err(error) => return Err(error),
            }
        };
        let config = Self::open_existing(&root)?;
        Ok((config.updates != self.updates).then_some(config))
    }

    async fn run_legacy_task(
        &self,
        state: &mut Status,
        task: LegacyTask,
        current: Option<&Build>,
    ) -> io::Result<PrepareOutcome> {
        ReleaseSelection::new(task.current_version.clone(), task.current_commit_id.clone())?;
        let selection = ReleaseSelection::new(
            task.candidate_version.clone(),
            task.candidate_commit_id.clone(),
        )?;
        let package_type =
            env::var("CODEAGENT_UPDATE_PACKAGE_TYPE").unwrap_or_else(|_| native_package_type());
        if !matches_platform(&task.package_type, &package_type) {
            return Err(invalid(
                "update task package type does not match this installation",
            ));
        }
        let staged = state.state == Phase::Staged;
        if current.is_some_and(|current| {
            current.version == selection.candidate_version
                && selection
                    .candidate_commit_id
                    .as_deref()
                    .is_some_and(|commit| same_commit(commit, &current.commit_id))
        }) {
            if !staged {
                self.advance(state, Phase::Idle)?;
            }
            return Ok(PrepareOutcome::NoUpdateNeeded);
        }
        let archive = parse_asset_url(&task.download_url)?;
        let digest = task.sha256.as_deref().map(decode_hex::<32>).transpose()?;
        let installer = legacy_installer_kind(archive.path(), &task.package_type);
        if installer == Some(InstallerKind::Windows) {
            #[cfg(windows)]
            return task
                .prepare_windows_installer(self, state, archive, digest, selection)
                .await;
            #[cfg(not(windows))]
            return Err(invalid("the legacy task requires a Windows installer"));
        }
        if staged
            && installer.is_none()
            && state
                .candidate
                .as_ref()
                .is_none_or(|build| !selection.matches(build))
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "a different update is already staged",
            ));
        }

        if archive.path().to_ascii_lowercase().ends_with(".exe") {
            return Err(invalid(
                "the legacy task does not identify a supported installer",
            ));
        }
        let public_key = self.legacy_release_key()?;
        if !staged {
            self.advance(state, Phase::Downloading)?;
        }
        #[allow(unused_mut)]
        let mut artifact = task
            .artifact(self, archive, digest, &selection, &public_key, installer)
            .await?;
        #[cfg(target_os = "linux")]
        if let Some(kind) = installer {
            use std::io::Seek;
            let executable = super::linux_installer::has_installer_header(&mut artifact.file)?;
            artifact.file.rewind()?;
            if executable {
                return self.stage_installer(
                    state,
                    InstallerInput {
                        kind,
                        target: selection,
                        build_time: task.candidate_build_time,
                        expected: digest,
                        signature: Some(artifact.signature),
                    },
                    artifact.file,
                );
            }
        }
        if staged {
            self.verify_staged_archive(
                state,
                artifact.file,
                &artifact.signature,
                &public_key,
                task.sha256.as_deref(),
                |build| selection.matches(build),
            )
        } else {
            self.prepare_locked(
                state,
                artifact.file,
                &artifact.signature,
                &public_key,
                ArchiveExpectation {
                    sha256: task.sha256.as_deref(),
                    legacy_build_time: task.candidate_build_time.as_deref(),
                },
                |build| selection.matches(build),
            )
        }
    }

    pub(super) fn legacy_release_key(&self) -> io::Result<[u8; 32]> {
        let configured = match read_public_key(&self.root)? {
            Some(key) => Some(key),
            None => match env::var("CODEAGENT_RELEASE_PUBLIC_KEY") {
                Ok(key) => Some(key),
                Err(env::VarError::NotPresent) => {
                    option_env!("CODEAGENT_RELEASE_PUBLIC_KEY").map(str::to_owned)
                }
                Err(env::VarError::NotUnicode(_)) => {
                    return Err(invalid("invalid release public key"));
                }
            },
        };
        let key = configured.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "trusted release public key is unavailable",
            )
        })?;
        decode_hex(&key)
    }
}

impl LegacyTask {
    async fn artifact(
        &self,
        install: &ReleaseInstall,
        archive: Url,
        digest: Option<[u8; 32]>,
        selection: &ReleaseSelection,
        public_key: &[u8; 32],
        installer: Option<InstallerKind>,
    ) -> io::Result<Artifact> {
        if let Some(path) = &self.local_path {
            if !path.is_absolute() {
                return Err(invalid("predownloaded release path must be absolute"));
            }
            let file = open_regular(path)?;
            let signature = match local_signature(path)? {
                Some(signature) => signature,
                None => {
                    let backend = ReleaseBackend::new()?;
                    self.remote(&backend, archive, digest, selection, installer)
                        .await?
                        .fetch_signature(&backend)
                        .await
                        .map_err(transfer_error)?
                }
            };
            return Ok(Artifact {
                file,
                signature,
                _download: None,
            });
        }

        let backend = ReleaseBackend::new()?;
        let directory = install.download_directory()?;
        let downloaded = self
            .remote(&backend, archive, digest, selection, installer)
            .await?
            .fetch(&backend, &directory, None, public_key, |_, _| {})
            .await
            .map_err(transfer_error)?;
        let signature = match downloaded.format {
            DownloadedFormat::Archive(_, signature) => signature,
            #[cfg(any(windows, target_os = "linux"))]
            DownloadedFormat::Installer { signature, .. } => signature
                .ok_or_else(|| invalid("legacy signed artifact has no detached signature"))?,
        };
        Ok(Artifact {
            file: open_regular(&downloaded.path)?,
            signature,
            _download: Some(downloaded.path),
        })
    }

    #[cfg(windows)]
    async fn prepare_windows_installer(
        self,
        install: &ReleaseInstall,
        state: &mut Status,
        url: Url,
        digest: Option<[u8; 32]>,
        selection: ReleaseSelection,
    ) -> io::Result<PrepareOutcome> {
        if state.state != Phase::Staged {
            install.advance(state, Phase::Downloading)?;
        }
        let build_time = self.candidate_build_time;
        if let Some(path) = self.local_path {
            if !path.is_absolute() {
                return Err(invalid("predownloaded installer path must be absolute"));
            }
            let source = open_regular(&path)?;
            return install.stage_installer(
                state,
                InstallerInput {
                    kind: InstallerKind::Windows,
                    target: selection,
                    build_time,
                    expected: digest,
                    signature: None,
                },
                source,
            );
        }

        let backend = ReleaseBackend::new()?;
        let directory = install.download_directory()?;
        let artifact = RemoteRelease::from_installer(
            url,
            InstallerKind::Windows,
            None,
            digest,
            selection,
            None,
        )
        .map_err(transfer_error)?
        .fetch(&backend, &directory, None, &[0; 32], |_, _| {})
        .await
        .map_err(transfer_error)?;
        let source = open_regular(&artifact.path)?;
        install.stage_installer(
            state,
            InstallerInput {
                kind: InstallerKind::Windows,
                target: artifact.selection,
                build_time,
                expected: Some(artifact.digest),
                signature: None,
            },
            source,
        )
    }

    async fn remote(
        &self,
        backend: &ReleaseBackend,
        archive: Url,
        digest: Option<[u8; 32]>,
        selection: &ReleaseSelection,
        installer: Option<InstallerKind>,
    ) -> io::Result<RemoteRelease> {
        let catalog_signature = if self.signature_url.is_none() && archive.query().is_some() {
            Some(self.catalog_signature(backend, &archive).await?)
        } else {
            None
        };
        let signature = self
            .signature_url
            .as_deref()
            .or(catalog_signature.as_deref());
        if let Some(kind) = installer.filter(|kind| kind.supported()) {
            RemoteRelease::from_installer(archive, kind, signature, digest, selection.clone(), None)
        } else {
            RemoteRelease::from_archive(archive, signature, digest, selection.clone())
        }
        .map_err(transfer_error)
    }

    async fn catalog_signature(
        &self,
        backend: &ReleaseBackend,
        archive: &Url,
    ) -> io::Result<String> {
        let config = ReleaseQueryConfig {
            version: self.current_version.clone(),
            commit_id: self.current_commit_id.clone(),
            build_time: self.current_build_time.clone(),
            package_type: self.package_type.clone(),
            client_type: env::var("CODEAGENT_UPDATE_CLIENT_TYPE")
                .unwrap_or_else(|_| "cli3.x".into()),
            disable_update: false,
            force_endpoint: configured_endpoint("ENTERPRISE_ENDPOINT_PACKAGE_CHECK_UPDATE")?,
            latest_endpoint: configured_endpoint("ENTERPRISE_ENDPOINT_PACKAGE_QUERY_LATEST")?,
            access_endpoint: None,
            online: None,
        };

        if let Ok(Some(rule)) = backend.force(&config, None).await
            && rule.code.is_none_or(|code| code == 200)
            && self.matches_offer(
                archive,
                rule.data.as_ref().and_then(Option::as_deref),
                rule.package_version.as_deref(),
                rule.package_type.as_deref(),
                rule.commit_id.as_deref(),
                rule.build_time.as_deref(),
            )
            && let Some(signature) = rule.signature_url
        {
            return Ok(signature);
        }
        if let Ok(Some(packages)) = backend.latest(&config, None).await {
            for package in packages {
                if self.matches_offer(
                    archive,
                    Some(&package.download_url),
                    Some(&package.version),
                    Some(&package.package_type),
                    package.commit_id.as_deref(),
                    package.build_time.as_deref(),
                ) && let Some(signature) = package.signature_url
                {
                    return Ok(signature);
                }
            }
        }
        Err(invalid(
            "no detached signature for the selected release in the configured catalog",
        ))
    }

    fn matches_offer(
        &self,
        archive: &Url,
        offered_url: Option<&str>,
        version: Option<&str>,
        package_type: Option<&str>,
        commit: Option<&str>,
        build_time: Option<&str>,
    ) -> bool {
        offered_url.and_then(|url| Url::parse(url).ok()).as_ref() == Some(archive)
            && version == Some(self.candidate_version.as_str())
            && package_type.is_none_or(|kind| self.package_type.eq_ignore_ascii_case(kind))
            && self
                .candidate_commit_id
                .as_deref()
                .zip(commit)
                .is_none_or(|(expected, offered)| same_commit(expected, offered))
            && self
                .candidate_build_time
                .as_deref()
                .zip(build_time)
                .is_none_or(|(expected, offered)| expected == offered)
    }
}

fn configured_endpoint(key: &str) -> io::Result<Option<Url>> {
    match env::var(key) {
        Ok(value) if !value.is_empty() => parse_asset_url(&value).map(Some),
        Ok(_) | Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(invalid("invalid release catalog endpoint")),
    }
}

fn parse_asset_url(value: &str) -> io::Result<Url> {
    Url::parse(value)
        .ok()
        .filter(valid_url)
        .ok_or_else(|| invalid("invalid release asset or catalog URL"))
}

fn open_regular(path: &Path) -> io::Result<File> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid("release artifact is not a regular file"));
    }
    File::open(path)
}

fn local_signature(path: &Path) -> io::Result<Option<[u8; 64]>> {
    let mut name = path.as_os_str().to_owned();
    name.push(".sig");
    let path = PathBuf::from(name);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => Ok(Some(
            strict_read(&path, 64)?
                .try_into()
                .map_err(|_| invalid("invalid release signature size"))?,
        )),
        Ok(_) => Err(invalid("release signature is not a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn transfer_error(error: UpdateError) -> io::Error {
    let kind = match error {
        UpdateError::InvalidRequest
        | UpdateError::UnsupportedPackage
        | UpdateError::VerifyFailed => io::ErrorKind::InvalidData,
        UpdateError::Timeout => io::ErrorKind::TimedOut,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, error.message())
}
