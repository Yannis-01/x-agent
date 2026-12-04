//! 构造定长、可校验的 ZIP，所有条目名均由服务端生成。

use context_management_contracts::{
    ExportAttachment, SessionArtifactEvidence, SessionExportError, SessionExportSnapshot,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    io::{Cursor, Write},
    path::Path,
};
use zip::{ZipWriter, write::SimpleFileOptions};

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
use codeagent_plugin_session_management::storage::ArtifactDirectory;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use codeagent_plugin_session_management::storage::UnixAttachmentFiles as AttachmentFiles;
#[cfg(windows)]
use codeagent_plugin_session_management::storage::WindowsAttachmentFiles as AttachmentFiles;

#[derive(Serialize)]
struct Manifest {
    format_version: u8,
    entries: Vec<Entry>,
}

#[derive(Serialize)]
struct Entry {
    path: String,
    size_bytes: usize,
    media_type: String,
    sha256: String,
}

pub(super) fn build(
    root: &Path,
    snapshot: SessionExportSnapshot,
) -> Result<Vec<u8>, SessionExportError> {
    build_zip(root, snapshot).map_err(|_| SessionExportError::Conflict)
}

fn build_zip(root: &Path, snapshot: SessionExportSnapshot) -> std::io::Result<Vec<u8>> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let mut manifest = Manifest {
        format_version: 1,
        entries: Vec::new(),
    };
    for (path, bytes) in snapshot.files {
        append(
            &mut zip,
            &mut manifest,
            path.into(),
            "application/json".into(),
            &bytes,
        )?;
    }
    append_managed_files(
        root,
        &mut zip,
        &mut manifest,
        snapshot.attachments,
        snapshot.artifacts,
        snapshot.remaining_content_bytes,
    )?;
    zip.start_file("manifest.json", SimpleFileOptions::default())?;
    serde_json::to_writer(&mut zip, &manifest)?;
    Ok(zip.finish()?.into_inner())
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn append_managed_files(
    root: &Path,
    zip: &mut ZipWriter<Cursor<Vec<u8>>>,
    manifest: &mut Manifest,
    attachments: Vec<ExportAttachment>,
    artifacts: Vec<SessionArtifactEvidence>,
    mut remaining: usize,
) -> std::io::Result<()> {
    if !attachments.is_empty() {
        let files = AttachmentFiles::open(root)?;
        for item in attachments {
            let bytes = files.read_verified(&item.digest, item.size)?;
            append(
                zip,
                manifest,
                format!("attachments/{}", item.digest),
                item.media_type,
                &bytes,
            )?;
        }
    }
    if !artifacts.is_empty() {
        let files = ArtifactDirectory::open_existing(root)?;
        for item in artifacts {
            let limit = remaining.min(crate::side_effects::MAX_ARTIFACT_BYTES);
            let bytes = files.read_verified(&item.artifact_id, &item.content_digest, limit)?;
            remaining -= bytes.len();
            append(
                zip,
                manifest,
                item.export_path(),
                "text/plain; charset=utf-8".into(),
                &bytes,
            )?;
        }
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn append_managed_files(
    _root: &Path,
    _zip: &mut ZipWriter<Cursor<Vec<u8>>>,
    _manifest: &mut Manifest,
    attachments: Vec<ExportAttachment>,
    artifacts: Vec<SessionArtifactEvidence>,
    _remaining: usize,
) -> std::io::Result<()> {
    if attachments.is_empty() && artifacts.is_empty() {
        Ok(())
    } else {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

fn append(
    zip: &mut ZipWriter<Cursor<Vec<u8>>>,
    manifest: &mut Manifest,
    path: String,
    media_type: String,
    bytes: &[u8],
) -> std::io::Result<()> {
    zip.start_file(&path, SimpleFileOptions::default())?;
    zip.write_all(bytes)?;
    manifest.entries.push(Entry {
        path,
        size_bytes: bytes.len(),
        media_type,
        sha256: format!("{:x}", Sha256::digest(bytes)),
    });
    Ok(())
}
