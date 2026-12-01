mod atomic;
mod directory;
mod locks;
mod metrics;
mod mutation;
mod path;
mod read_state;
mod sandboxed;
mod text;

pub(crate) use directory::list_dir;
pub(crate) use locks::{TargetGuard, TargetLocks};
pub(crate) use metrics::FsMetrics;
pub(crate) use mutation::{derive_intent, edit_text, write_text};
pub(crate) use path::{resolve, stat};
pub(crate) use read_state::{ReadStateLimits, ReadStateStore, ReadTicket};
pub(crate) use sandboxed::SandboxedBackend;
pub(crate) use text::{
    TextReader, read_byte_range, read_bytes, read_text, read_text_range, too_large,
};

use core_contracts::{
    CancellationToken,
    fs::{FsError, FsErrorCode},
};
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
