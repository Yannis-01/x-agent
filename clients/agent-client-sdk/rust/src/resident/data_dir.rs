use std::{
    env, io,
    path::{Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;

pub(super) fn default_data_dir() -> io::Result<PathBuf> {
    resolve_data_dir(
        env::var_os("CODEAGENT3_CONFIG_DIR").map(PathBuf::from),
        home_dir,
    )
}

fn resolve_data_dir(
    configured: Option<PathBuf>,
    home: impl FnOnce() -> io::Result<PathBuf>,
) -> io::Result<PathBuf> {
    let Some(path) = configured.filter(|path| !path.as_os_str().is_empty()) else {
        return Ok(normalize_nfc(home()?.join(".cac")));
    };
    let path = if path == Path::new("~") {
        home()?
    } else if let Ok(rest) = path
        .strip_prefix("~/")
        .or_else(|_| path.strip_prefix("~\\"))
    {
        home()?.join(rest)
    } else {
        path
    };
    let path = normalize_nfc(path);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "CODEAGENT3_CONFIG_DIR must be an absolute data directory",
        ))
    }
}

fn normalize_nfc(path: PathBuf) -> PathBuf {
    path.to_str()
        .map(|path| PathBuf::from(path.nfc().collect::<String>()))
        .unwrap_or(path)
}

fn home_dir() -> io::Result<PathBuf> {
    env::home_dir().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "current user's home directory is unavailable",
        )
    })
}

#[cfg(test)]
#[path = "../../tests/unit/resident/data_dir/tests.rs"]
mod tests;
