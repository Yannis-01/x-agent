//! Readable roots a command needs but no setting lists.
//!
//! Both sandboxes deny what they do not grant. The interpreter and every
//! program the command may call live on `PATH`, so those directories must be
//! readable; they follow from the request alone and need no configuration.

use sandbox_execution_contracts::SandboxRunRequest;
use std::path::{Path, PathBuf};

/// The directory of `argv[0]` and every directory named on `PATH`.
pub fn extra_readable_roots(request: &SandboxRunRequest) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(program) = request.argv.first().map(PathBuf::from)
        && let Some(directory) = program.parent().map(Path::to_path_buf)
    {
        roots.push(directory);
    }
    if let Some(Some(path)) = request
        .env
        .iter()
        .find(|(key, _)| key.as_encoded_bytes() == b"PATH")
        .map(|(_, value)| value)
    {
        for directory in std::env::split_paths(path) {
            let directory = if directory.is_absolute() {
                directory
            } else {
                request.cwd.join(directory)
            };
            roots.push(directory);
        }
    }
    roots.sort();
    roots.dedup();
    roots
}

#[cfg(test)]
#[path = "../tests/unit/read_scope.rs"]
mod tests;
