//! Decode one launch's flag layer. Never include payloads or local paths in errors.
use codeagent_plugin_configuration_and_feature_flags::settings::{
    SettingsPaths,
    document::{parse_file, parse_flag},
    storage::create_private_file,
};
use configuration_and_feature_flags_contracts::settings::Document;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const MAX_BYTES: u64 = 4 * 1024 * 1024;
const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const CACHE: &str = "flag-tmp";
const TOO_LARGE: &str = "--settings exceeds the 4 MiB limit";

pub(super) fn load(value: &OsStr, inline_allowed: bool) -> Result<(Document, PathBuf), String> {
    if inline_allowed
        && let Some(text) = value.to_str()
        && text.trim_start().starts_with(['{', '['])
    {
        if text.len() as u64 > MAX_BYTES {
            return Err(TOO_LARGE.into());
        }
        let document = parse_flag(text).map_err(|_| "invalid --settings JSON object")?;
        let paths = SettingsPaths::from_env().map_err(|_| "cannot locate --settings cache")?;
        let path = cache(&paths.user_dir, text.as_bytes())
            .map_err(|_| "cannot securely store --settings JSON")?;
        return Ok((document, path));
    }
    let path = std::path::absolute(value).map_err(|_| "invalid --settings path")?;
    let (_, bytes) = read(&path, false).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => "--settings file not found",
        io::ErrorKind::FileTooLarge => TOO_LARGE,
        _ => "cannot read --settings as a regular file",
    })?;
    let document =
        parse_file(&bytes).map_err(|_| "invalid --settings file, expected a JSON object")?;
    Ok((document, path))
}

fn cache_name(bytes: &[u8]) -> String {
    format!("codeagent-flag-{:x}.json", Sha256::digest(bytes))
}

fn is_cache_entry(path: &Path) -> bool {
    path.parent().and_then(Path::file_name) == Some(OsStr::new(CACHE))
        && path
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|s| s.strip_prefix("codeagent-flag-"))
            .and_then(|s| s.strip_suffix(".json"))
            .is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()))
}

pub(super) fn redirected(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn regular(meta: &fs::Metadata) -> io::Result<()> {
    if !meta.is_file() || redirected(meta) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if meta.len() > MAX_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(())
}

fn read(path: &Path, refresh: bool) -> io::Result<(File, Vec<u8>)> {
    regular(&fs::symlink_metadata(path)?)?;
    let cached = is_cache_entry(path);
    if cached && redirected(&fs::symlink_metadata(path.parent().unwrap())?) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true).write(refresh);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    regular(&meta)?;
    #[cfg(unix)]
    if cached {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != rustix::process::geteuid().as_raw()
            || meta.mode() & 0o077 != 0
            || meta.nlink() != 1
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    #[cfg(windows)]
    if cached {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the handle remains open and the fixed-size output is writable.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if info.nNumberOfLinks != 1 {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    let mut bytes = Vec::new();
    (&file).take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    if cached && path.file_name() != Some(OsStr::new(&cache_name(&bytes))) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((file, bytes))
}

fn cache(root: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    if !root.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let dir = root.join(CACHE);
    core_bootstrap_runtime::host::create_data_dir(&dir)?;
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || redirected(&meta) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    #[cfg(unix)]
    super::resident::validate_private_directory(&dir)?;
    let path = dir.join(cache_name(bytes));
    // No caller ever observes a partial document. A concurrent publisher must
    // prove it published the same bytes before its file can be reused.
    if let Err(err) = fs::symlink_metadata(&path) {
        if err.kind() != io::ErrorKind::NotFound {
            return Err(err);
        }
        prune(&dir);
        let mut temp = tempfile::Builder::new().make_in(&dir, create_private_file)?;
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        match temp.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.error),
        }
    }
    let (file, existing) = read(&path, true)?;
    if existing != bytes {
        return Err(io::ErrorKind::InvalidData.into());
    }
    file.set_modified(SystemTime::now())?;
    Ok(path)
}

fn prune(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        tracing::warn!("Could not scan the temporary settings cache");
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !is_cache_entry(&path) {
            continue;
        }
        let stale = |meta: &fs::Metadata| {
            meta.modified()
                .is_ok_and(|time| time.elapsed().is_ok_and(|age| age > RETENTION))
        };
        // Only remove files whose contents still match our own generated name.
        if entry.metadata().is_ok_and(|meta| stale(&meta))
            && let Ok((file, _)) = read(&path, false)
            && file.metadata().is_ok_and(|meta| stale(&meta))
            && fs::remove_file(path).is_err()
        {
            tracing::warn!("Could not remove a stale temporary settings file");
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/cli/tests/flag_file.rs"]
mod tests;
