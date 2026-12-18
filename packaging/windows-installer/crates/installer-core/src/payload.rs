//! Payload manifest verification and safe Zip-Slip-proof archive extraction.

use installer_plugin_api::{InstallerError, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use zip::ZipArchive;

/// Manifest embedded in the installer payload directory (`payload-manifest.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PayloadManifest {
    pub version: String,
    #[serde(default)]
    pub entries: Vec<PayloadEntry>,
}

/// Single verified archive or asset entry inside `payload/`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PayloadEntry {
    pub id: String,
    pub rel_path: String,
    pub sha256: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub unpacked_bytes: u64,
}

impl PayloadManifest {
    /// Loads `payload-manifest.json` from `payload_dir` if present.
    pub fn load_optional(payload_dir: &Path) -> Result<Option<Self>> {
        let path = payload_dir.join("payload-manifest.json");
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read(&path)?;
        let clean = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&raw);
        let manifest: PayloadManifest = serde_json::from_slice(clean)?;
        Ok(Some(manifest))
    }

    /// Indexes manifest entries by normalized relative path.
    pub fn entry_map(&self) -> HashMap<String, &PayloadEntry> {
        self.entries
            .iter()
            .map(|e| (normalize_rel(&e.rel_path), e))
            .collect()
    }
}

fn normalize_rel(rel: &str) -> String {
    rel.replace('\\', "/").trim_start_matches("./").to_string()
}

/// Computes lowercase hex SHA-256 of a file.
pub fn sha256_file(path: &Path) -> Result<(String, u64)> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let bytes = io::copy(&mut file, &mut hasher)?;
    Ok((hex::encode(hasher.finalize()), bytes))
}

/// Verifies all entries listed in `payload-manifest.json`, or selected entries.
pub fn verify_manifest_entries(
    payload_dir: &Path,
    manifest: &PayloadManifest,
    required_ids: &[&str],
) -> Result<()> {
    for entry in &manifest.entries {
        let file_path = payload_dir.join(&entry.rel_path);
        if !file_path.is_file() {
            if required_ids.contains(&entry.id.as_str()) {
                return Err(InstallerError::PayloadVerification(format!(
                    "missing required payload file: {}",
                    entry.rel_path
                )));
            }
            continue;
        }
        let (actual_hash, actual_size) = sha256_file(&file_path)?;
        if actual_size != entry.size_bytes {
            return Err(InstallerError::PayloadVerification(format!(
                "size mismatch for {}: expected {}, got {}",
                entry.rel_path, entry.size_bytes, actual_size
            )));
        }
        if !actual_hash.eq_ignore_ascii_case(&entry.sha256) {
            return Err(InstallerError::PayloadVerification(format!(
                "SHA-256 mismatch for {}",
                entry.rel_path
            )));
        }
    }
    Ok(())
}

/// Safely extracts a `.zip` archive into `dest_dir`, blocking Zip Slip traversal.
/// Returns relative paths of all extracted files (using `/` separators).
pub fn extract_zip_safe(zip_path: &Path, dest_dir: &Path) -> Result<Vec<String>> {
    let file = fs::File::open(zip_path).map_err(|e| {
        InstallerError::PayloadVerification(format!(
            "cannot open archive {}: {e}",
            zip_path.display()
        ))
    })?;
    let mut archive = ZipArchive::new(file).map_err(|e| {
        InstallerError::PayloadVerification(format!(
            "invalid zip archive {}: {e}",
            zip_path.display()
        ))
    })?;

    fs::create_dir_all(dest_dir)?;
    let mut extracted = Vec::new();

    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx).map_err(|e| {
            InstallerError::PayloadVerification(format!("zip entry error: {e}"))
        })?;
        let Some(rel_path) = sanitize_archive_path(entry.name()) else {
            return Err(InstallerError::PayloadVerification(format!(
                "unsafe archive path rejected: {}",
                entry.name()
            )));
        };

        let out_path = dest_dir.join(&rel_path);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }

        // Write atomically via sibling temp file preserving full original filename + `.tmp_extract`.
        let file_name = out_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".to_string());
        let tmp_path = out_path.with_file_name(format!("{file_name}.tmp_extract"));
        let entry_unix_mode = entry.unix_mode();
        let copy_res = (|| -> Result<()> {
            {
                let mut out_file = fs::File::create(&tmp_path)?;
                io::copy(&mut entry, &mut out_file)?;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let rel_str = rel_path.to_string_lossy().replace('\\', "/");
                let mut mode = entry_unix_mode.unwrap_or(0o644) & 0o777;
                if rel_str.starts_with("bin/")
                    || rel_str.ends_with(".sh")
                    || rel_str.ends_with(".run")
                    || (mode & 0o111 != 0)
                {
                    mode |= 0o755;
                } else {
                    mode |= 0o644;
                }
                let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(mode));
            }
            #[cfg(not(unix))]
            let _ = entry_unix_mode;
            replace_file_resilient(&tmp_path, &out_path)?;
            Ok(())
        })();
        if let Err(err) = copy_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        extracted.push(rel_path.to_string_lossy().replace('\\', "/"));
    }

    Ok(extracted)
}

fn replace_file_resilient(tmp_path: &Path, out_path: &Path) -> Result<()> {
    let mut last_err = None;
    for attempt in 0..5 {
        if out_path.exists() {
            let _ = fs::remove_file(out_path);
        }
        match fs::rename(tmp_path, out_path) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                if attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
            }
        }
    }

    #[cfg(windows)]
    if out_path.exists() {
        let orig_name = out_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".to_string());
        let old_path = out_path.with_file_name(format!("{orig_name}.old.{}", std::process::id()));
        if old_path.exists() {
            let _ = fs::remove_file(&old_path);
        }
        if fs::rename(out_path, &old_path).is_ok() && fs::rename(tmp_path, out_path).is_ok() {
            if fs::remove_file(&old_path).is_err() {
                schedule_delete_on_reboot(&old_path);
            }
            return Ok(());
        }
    }

    Err(InstallerError::Io(last_err.unwrap_or_else(|| {
        io::Error::new(io::ErrorKind::Other, "failed to replace target file")
    })))
}

/// Schedules a file to be deleted by Windows on the next reboot (no-op on non-Windows).
pub fn schedule_delete_on_reboot(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};

        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let _ = MoveFileExW(PCWSTR(wide.as_ptr()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

fn sanitize_archive_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim_start_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        None
    } else {
        Some(clean)
    }
}
