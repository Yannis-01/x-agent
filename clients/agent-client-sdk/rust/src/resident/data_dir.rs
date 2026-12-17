use std::{env, io, path::PathBuf};

pub(super) fn default_data_dir() -> io::Result<PathBuf> {
    if let Some(path) = env::var_os("CODEAGENT3_CONFIG_DIR") {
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
    env::home_dir()
        .map(|home| home.join(".cac"))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "current user's home directory is unavailable",
            )
        })
}
