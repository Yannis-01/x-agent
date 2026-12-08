//! Resolve deployment and per-user storage independently of the project working directory.
use std::{env, io, path::PathBuf};

pub(super) fn binary() -> io::Result<PathBuf> {
    if let Some(path) = env::var_os("CODEAGENT_BINARY_PATH") {
        return Ok(PathBuf::from(path));
    }
    let exe = env::current_exe()?;
    for dir in crate::launcher::configured_runtime_dirs().chain(exe.parent().map(PathBuf::from)) {
        if !dir.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "runtime directory must be absolute",
            ));
        }
        if let Some(candidate) = crate::launcher::installed_runtime(&dir) {
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "install codeagent next to the application or configure CODEAGENT_BINARY_PATH",
    ))
}
