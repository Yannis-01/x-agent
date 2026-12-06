//! Bounded, non-following access to the session-owned ENV_FILE.
use hook_management_contracts::HookError;
use std::{
    fs::OpenOptions,
    io::{Read, Write},
    path::Path,
};
const LIMIT: u64 = 1024 * 1024;
pub(crate) fn read(path: &Path) -> Result<String, HookError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x00200000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).map_err(error)?;
    let metadata = file.metadata().map_err(error)?;
    if !metadata.is_file() {
        return Err(HookError::Denied(
            "environment file is not a regular file".into(),
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(HookError::Denied(
                "environment file is a reparse point".into(),
            ));
        }
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(error)?;
    if bytes.len() as u64 > LIMIT {
        return Err(HookError::Execution(
            "environment output limit exceeded".into(),
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| HookError::Execution("environment script is not UTF-8".into()))
}
pub(crate) fn replace(path: &Path, text: &str) -> Result<(), HookError> {
    let mut file = tempfile::NamedTempFile::new_in(
        path.parent()
            .ok_or_else(|| HookError::Invalid("environment file path".into()))?,
    )
    .map_err(error)?;
    file.write_all(text.as_bytes()).map_err(error)?;
    file.persist(path)
        .map_err(|error| self::error(error.error))?;
    Ok(())
}
fn error(error: std::io::Error) -> HookError {
    HookError::Execution(format!("environment file: {error}"))
}

#[cfg(all(test, unix))]
#[path = "../tests/unit/environment.rs"]
mod tests;
