//! 备份目录、保留清理与恢复时序的纯逻辑。

pub mod catalog;
pub mod continuous;
pub mod retention;
pub mod scheduler;
pub mod status;
pub mod timing;

/// Publish a complete bundle from staging after the caller's final health and cancellation checks.
pub fn publish_bundle<T>(
    directory: &std::path::Path,
    destination: &std::path::Path,
    build: impl FnOnce(&std::path::Path) -> std::io::Result<T>,
    before_publish: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<T> {
    use std::{fs, io};

    let staging = tempfile::tempdir_in(directory)?;
    let result = build(staging.path())?;
    before_publish()?;
    match fs::symlink_metadata(destination) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "daily backup destination is occupied",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    fs::rename(staging.path(), destination)?;
    Ok(result)
}
