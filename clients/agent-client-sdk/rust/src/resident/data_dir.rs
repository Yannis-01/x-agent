use std::{ffi::OsString, io, path::PathBuf};

// Shared by the standalone SDK and Core. Only the caller knows which
// environment provider belongs to its runtime.
pub(super) fn default_data_dir(lookup: impl Fn(&str) -> Option<OsString>) -> io::Result<PathBuf> {
    if let Some(path) = lookup("CODEAGENT3_CONFIG_DIR") {
        let path = PathBuf::from(path);
        return if path.is_absolute() {
            Ok(path)
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "CODEAGENT3_CONFIG_DIR must be an absolute data directory",
            ))
        };
    }
    let absolute = |name| {
        lookup(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    #[cfg(target_os = "macos")]
    let root = absolute("HOME").map(|home| home.join("Library/Application Support"));
    #[cfg(windows)]
    let root = absolute("LOCALAPPDATA");
    #[cfg(not(any(target_os = "macos", windows)))]
    let root = absolute("XDG_DATA_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local/share")));
    root.map(|root| root.join("codeagent").join("resident"))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "current user's data directory is unavailable",
            )
        })
}
