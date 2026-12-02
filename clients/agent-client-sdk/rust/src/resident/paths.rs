//! Resolve deployment and per-user storage independently of the project working directory.
use std::{env, io, path::PathBuf};

pub(super) fn binary() -> io::Result<PathBuf> {
    if let Some(path) = env::var_os("CODEAGENT_BINARY_PATH") {
        return Ok(PathBuf::from(path));
    }
    let exe = env::current_exe()?;
    let native = format!("codeagent-core{}", env::consts::EXE_SUFFIX);
    for dir in crate::launcher::configured_runtime_dirs().chain(exe.parent().map(PathBuf::from)) {
        if !dir.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "runtime directory must be absolute",
            ));
        }
        for name in [native.as_str(), crate::bundled_runtime_name()] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "install codeagent-core next to the application or configure CODEAGENT_BINARY_PATH",
    ))
}
