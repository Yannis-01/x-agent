//! Bounded downloads from catalog-selected, separately signed release assets.

use super::backend::{ReleaseBackend, valid_url};
use crate::release_install::{
    ArchiveFormat, InstallerKind, MAX_ARCHIVE, ReleaseSelection, verify_signature,
};
use core_contracts::updates::{ReleasePackage, UpdateError};
use http_body_util::{BodyExt, Limited};
use hyper::{body::Body, header};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::{NamedTempFile, TempPath};
use tokio::io::AsyncWriteExt;
use url::Url;

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) struct RemoteRelease {
    archive: Url,
    signature: Option<Url>,
    expected_digest: Option<[u8; 32]>,
    selection: ReleaseSelection,
    installer: Option<InstallerKind>,
    build_time: Option<String>,
}

impl RemoteRelease {
    pub(super) fn new(
        package: ReleasePackage,
        requested_digest: Option<&str>,
    ) -> Result<Self, UpdateError> {
        let archive =
            Url::parse(&package.download_url).map_err(|_| UpdateError::UnsupportedPackage)?;
        let installer = legacy_installer_kind(archive.path(), &package.package_type);
        if installer.is_none() && !downloadable_archive(archive.path(), &package.package_type) {
            return Err(UpdateError::UnsupportedPackage);
        }
        let catalog_digest = package
            .sha256
            .as_deref()
            .map(parse_digest)
            .transpose()
            .map_err(|_| UpdateError::VerifyFailed)?;
        let supplied = requested_digest.map(parse_digest).transpose()?;
        if let (Some(catalog), Some(supplied)) = (catalog_digest, supplied)
            && catalog != supplied
        {
            return Err(UpdateError::InvalidRequest);
        }
        let selection = ReleaseSelection::new(package.version, package.commit_id)
            .map_err(|_| UpdateError::UnsupportedPackage)?;
        if let Some(kind) = installer {
            return Self::from_installer(
                archive,
                kind,
                package.signature_url.as_deref(),
                catalog_digest.or(supplied),
                selection,
                package.build_time,
            );
        }
        Self::from_archive(
            archive,
            package.signature_url.as_deref(),
            catalog_digest.or(supplied),
            selection,
        )
    }

    pub(crate) fn from_archive(
        archive: Url,
        signature: Option<&str>,
        expected_digest: Option<[u8; 32]>,
        selection: ReleaseSelection,
    ) -> Result<Self, UpdateError> {
        let signature = match signature {
            Some(url) => Url::parse(url),
            None if archive.query().is_none() => Url::parse(&format!("{archive}.sig")),
            None => return Err(UpdateError::UnsupportedPackage),
        }
        .map_err(|_| UpdateError::UnsupportedPackage)?;
        if !valid_url(&archive)
            || !valid_url(&signature)
            || (archive.scheme() == "https" && signature.scheme() != "https")
            || ArchiveFormat::from_name(archive.path()).is_some_and(|format| !format.supported())
        {
            return Err(UpdateError::UnsupportedPackage);
        }
        Ok(Self {
            archive,
            signature: Some(signature),
            expected_digest,
            selection,
            installer: None,
            build_time: None,
        })
    }

    pub(crate) fn from_installer(
        archive: Url,
        kind: InstallerKind,
        signature: Option<&str>,
        expected_digest: Option<[u8; 32]>,
        selection: ReleaseSelection,
        build_time: Option<String>,
    ) -> Result<Self, UpdateError> {
        if !kind.supported() || !valid_url(&archive) {
            return Err(UpdateError::UnsupportedPackage);
        }
        let mut release = if kind == InstallerKind::Windows {
            let signature = match signature {
                Some(url) => Url::parse(url),
                None if archive.query().is_none() => Url::parse(&format!("{archive}.sig")),
                None => return Err(UpdateError::UnsupportedPackage),
            }
            .map_err(|_| UpdateError::UnsupportedPackage)?;
            if !valid_url(&archive)
                || !valid_url(&signature)
                || (archive.scheme() == "https" && signature.scheme() != "https")
            {
                return Err(UpdateError::UnsupportedPackage);
            }
            Self {
                archive,
                signature: Some(signature),
                expected_digest,
                selection,
                installer: None,
                build_time: None,
            }
        } else {
            Self::from_archive(archive, signature, expected_digest, selection)?
        };
        release.installer = Some(kind);
        release.build_time = build_time;
        Ok(release)
    }

    pub(crate) async fn fetch(
        self,
        backend: &ReleaseBackend,
        directory: &Path,
        destination: Option<PathBuf>,
        public_key: &[u8; 32],
        progress: impl Fn(u64, Option<u64>),
    ) -> Result<DownloadedRelease, UpdateError> {
        let file = tempfile::Builder::new()
            .prefix("package-")
            .suffix(".part")
            .tempfile_in(directory)
            .map_err(|_| UpdateError::StageFailed)?;
        let (digest, signature) = tokio::time::timeout(DOWNLOAD_TIMEOUT, async {
            tokio::try_join!(self.fetch_archive(backend, &file, progress), async {
                match &self.signature {
                    Some(url) => Self::read_signature(backend, url).await.map(Some),
                    None => Ok(None),
                }
            },)
        })
        .await
        .map_err(|_| UpdateError::Timeout)??;
        if self
            .expected_digest
            .is_some_and(|expected| expected != digest)
        {
            return Err(UpdateError::VerifyFailed);
        }
        let format = self.authenticated_format(&file, &digest, signature, public_key)?;

        let destination = match destination {
            Some(path)
                if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| format.matches_filename(name)) =>
            {
                path
            }
            Some(_) => return Err(UpdateError::InvalidRequest),
            None => file.path().with_extension(format.extension()),
        };
        file.into_temp_path()
            .persist_noclobber(&destination)
            .map_err(|error| {
                if error.error.kind() == std::io::ErrorKind::AlreadyExists {
                    UpdateError::InvalidRequest
                } else {
                    UpdateError::StageFailed
                }
            })?;
        let path = TempPath::try_from_path(destination).map_err(|_| UpdateError::StageFailed)?;
        #[cfg(windows)]
        let path = if self.installer == Some(InstallerKind::Windows) {
            tokio::task::spawn_blocking(move || {
                crate::release_install::windows_installer::verify(
                    &path,
                    &digest,
                    &signature.ok_or(UpdateError::UnsupportedPackage)?,
                    public_key,
                )
                .map_err(|_| UpdateError::VerifyFailed)?;
                Ok(path)
            })
            .await
            .map_err(|_| UpdateError::StageFailed)??
        } else {
            path
        };

        Ok(DownloadedRelease {
            path,
            format,
            digest,
            selection: self.selection,
        })
    }

    fn authenticated_format(
        &self,
        file: &NamedTempFile,
        digest: &[u8; 32],
        signature: Option<[u8; 64]>,
        public_key: &[u8; 32],
    ) -> Result<DownloadedFormat, UpdateError> {
        #[cfg(windows)]
        if self.installer == Some(InstallerKind::Windows) {
            let signature = signature.ok_or(UpdateError::UnsupportedPackage)?;
            crate::release_install::archive::verify_digest_signature(
                b"codeagent.release-windows-installer.v1\0",
                digest,
                &signature,
                public_key,
            )
            .map_err(|_| UpdateError::VerifyFailed)?;
            return Ok(DownloadedFormat::Installer {
                kind: InstallerKind::Windows,
                build_time: self.build_time.clone(),
                signature: Some(signature),
            });
        }
        let signature = signature.ok_or(UpdateError::UnsupportedPackage)?;
        let mut source = file.reopen().map_err(|_| UpdateError::StageFailed)?;
        #[cfg(target_os = "linux")]
        if let Some(kind) = self.installer {
            use crate::release_install::linux_installer;
            use std::io::Seek;
            if linux_installer::has_installer_header(&mut source)
                .map_err(|_| UpdateError::VerifyFailed)?
            {
                linux_installer::verify_signature(kind, digest, &signature, public_key)
                    .map_err(|_| UpdateError::VerifyFailed)?;
                return Ok(DownloadedFormat::Installer {
                    kind,
                    build_time: self.build_time.clone(),
                    signature: Some(signature),
                });
            }
            source.rewind().map_err(|_| UpdateError::StageFailed)?;
        }
        let format = ArchiveFormat::detect(&mut source).map_err(|_| UpdateError::VerifyFailed)?;
        if !format.supported()
            || ArchiveFormat::from_name(self.archive.path())
                .is_some_and(|declared| declared != format)
        {
            return Err(UpdateError::UnsupportedPackage);
        }
        verify_signature(format, digest, &signature, public_key)
            .map_err(|_| UpdateError::VerifyFailed)?;
        Ok(DownloadedFormat::Archive(format, signature))
    }

    async fn fetch_archive(
        &self,
        backend: &ReleaseBackend,
        file: &NamedTempFile,
        progress: impl Fn(u64, Option<u64>),
    ) -> Result<[u8; 32], UpdateError> {
        let response = backend.open_asset(&self.archive).await?;
        let total = response.body().size_hint().exact();
        if total.is_some_and(|size| size > MAX_ARCHIVE || size == 0)
            || response
                .headers()
                .get_all(header::CONTENT_LENGTH)
                .iter()
                .count()
                > 1
        {
            return Err(UpdateError::DownloadFailed);
        }
        let mut body = response.into_body();
        let mut output =
            tokio::fs::File::from_std(file.reopen().map_err(|_| UpdateError::StageFailed)?);
        let mut hash = Sha256::new();
        let mut downloaded = 0u64;
        progress(0, total);
        while let Some(frame) = body.frame().await {
            let Ok(bytes) = frame.map_err(|_| UpdateError::DownloadFailed)?.into_data() else {
                continue;
            };
            downloaded = downloaded
                .checked_add(bytes.len() as u64)
                .filter(|size| *size <= MAX_ARCHIVE && total.is_none_or(|total| *size <= total))
                .ok_or(UpdateError::DownloadFailed)?;
            output
                .write_all(&bytes)
                .await
                .map_err(|_| UpdateError::StageFailed)?;
            hash.update(&bytes);
            progress(downloaded, total);
        }
        if downloaded == 0 || total.is_some_and(|expected| expected != downloaded) {
            return Err(UpdateError::DownloadFailed);
        }
        output.flush().await.map_err(|_| UpdateError::StageFailed)?;
        Ok(hash.finalize().into())
    }

    pub(crate) async fn fetch_signature(
        &self,
        backend: &ReleaseBackend,
    ) -> Result<[u8; 64], UpdateError> {
        let url = self
            .signature
            .as_ref()
            .ok_or(UpdateError::UnsupportedPackage)?;
        tokio::time::timeout(DOWNLOAD_TIMEOUT, Self::read_signature(backend, url))
            .await
            .map_err(|_| UpdateError::Timeout)?
    }

    async fn read_signature(backend: &ReleaseBackend, url: &Url) -> Result<[u8; 64], UpdateError> {
        let content = Limited::new(backend.open_asset(url).await?.into_body(), 64)
            .collect()
            .await
            .map_err(|_| UpdateError::VerifyFailed)?
            .to_bytes();
        content
            .as_ref()
            .try_into()
            .map_err(|_| UpdateError::VerifyFailed)
    }
}

pub(crate) struct DownloadedRelease {
    pub path: TempPath,
    pub format: DownloadedFormat,
    pub digest: [u8; 32],
    pub selection: ReleaseSelection,
}

pub(crate) enum DownloadedFormat {
    Archive(ArchiveFormat, [u8; 64]),
    #[cfg(any(windows, target_os = "linux"))]
    Installer {
        kind: InstallerKind,
        build_time: Option<String>,
        signature: Option<[u8; 64]>,
    },
}

impl DownloadedFormat {
    fn extension(&self) -> &'static str {
        match self {
            Self::Archive(format, _) => format.extension(),
            #[cfg(any(windows, target_os = "linux"))]
            Self::Installer { kind, .. } => kind.extension(),
        }
    }

    fn matches_filename(&self, name: &str) -> bool {
        match self {
            Self::Archive(format, _) => ArchiveFormat::from_name(name) == Some(*format),
            #[cfg(any(windows, target_os = "linux"))]
            Self::Installer {
                kind: InstallerKind::Windows,
                ..
            } => has_exe_suffix(name),
            #[cfg(any(windows, target_os = "linux"))]
            Self::Installer { .. } => has_linux_installer_suffix(name),
        }
    }
}

fn has_exe_suffix(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("exe"))
}

pub(crate) fn is_windows_installer(path: &str, package_type: &str) -> bool {
    let package_type = package_type.to_ascii_lowercase();
    (has_exe_suffix(path) && package_type == "windows")
        || (super::policy::is_nsis_type(&package_type) && ArchiveFormat::from_name(path).is_none())
}

pub(crate) fn legacy_installer_kind(path: &str, package_type: &str) -> Option<InstallerKind> {
    if is_windows_installer(path, package_type) {
        Some(InstallerKind::Windows)
    } else if !has_exe_suffix(path) && ArchiveFormat::from_name(path).is_none() {
        InstallerKind::from_linux_package(package_type)
    } else {
        None
    }
}

fn has_linux_installer_suffix(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, suffix)| {
        ["run", "sh", "bin"]
            .iter()
            .any(|ext| suffix.eq_ignore_ascii_case(ext))
    })
}

pub(super) fn downloadable_archive(path: &str, package_type: &str) -> bool {
    if super::policy::is_nsis_type(&package_type.to_ascii_lowercase()) {
        return false;
    }
    match ArchiveFormat::from_name(path) {
        Some(format) => format.supported(),
        None if has_exe_suffix(path) => false,
        None => package_type.to_ascii_lowercase().ends_with("-corefull"),
    }
}

pub(super) fn destination_path(
    directory: &Path,
    requested: Option<&str>,
) -> Result<Option<PathBuf>, UpdateError> {
    requested
        .map(|requested| {
            let path = Path::new(requested);
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or(UpdateError::InvalidRequest)?;
            if !(ArchiveFormat::from_name(name).is_some_and(ArchiveFormat::supported)
                || cfg!(windows) && has_exe_suffix(name)
                || cfg!(target_os = "linux") && has_linux_installer_suffix(name))
                || name.len() > 128
                || name.starts_with('.')
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            {
                return Err(UpdateError::InvalidRequest);
            }
            if path != Path::new(name) && path != directory.join(name) {
                return Err(UpdateError::InvalidRequest);
            }
            Ok(directory.join(name))
        })
        .transpose()
}

fn parse_digest(value: &str) -> Result<[u8; 32], UpdateError> {
    let mut digest = [0; 32];
    hex::decode_to_slice(value, &mut digest).map_err(|_| UpdateError::InvalidRequest)?;
    Ok(digest)
}
