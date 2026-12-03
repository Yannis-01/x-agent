mod atomic;
mod locks;
mod metrics;
mod mutation;
mod path;
mod text;

pub(crate) use locks::TargetLocks;
pub(crate) use metrics::FsMetrics;
pub(crate) use mutation::write_text;
pub(crate) use path::{resolve, stat};
pub(crate) use text::{read_bytes, read_text, too_large};

use core_contracts::CancellationToken;
use fs_contracts::{FsError, FsErrorCode};
use std::{io, path::Path};

pub(crate) fn check_cancelled(signal: &CancellationToken) -> Result<(), FsError> {
    if signal.is_cancelled() {
        return Err(FsError::new(
            FsErrorCode::Aborted,
            "filesystem operation cancelled",
        ));
    }
    Ok(())
}

fn io_error(verb: &str, path: &Path, error: io::Error) -> FsError {
    let code = match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => FsErrorCode::NotFound,
        io::ErrorKind::PermissionDenied => FsErrorCode::PermissionDenied,
        io::ErrorKind::IsADirectory => FsErrorCode::NotRegularFile,
        _ => FsErrorCode::IoError,
    };
    FsError::with_cause(
        code,
        format!("cannot {verb} {}: {error}", path.display()),
        error,
    )
}
