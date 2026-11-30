//! Standard Cordis plugins, with loading and HMR supplied by the host.
#[doc(hidden)]
pub mod __private;
mod artifacts;
mod build;
mod hmr;
mod module_provider;
mod native;
pub use module_provider::{NativeModuleProvider, NativeModuleSpec};
pub mod plugin;
pub use hmr::{BuildSpec, WatchHandle, WatchStatus};
pub use plugin::{LoaderConfig, LoaderPlugin, PluginLoader};

/// Check that this trusted development host actually shares a dynamic Core.
/// Call before mounting the Loader to retain an actionable startup error.
pub fn check_host() -> Result<()> {
    native::runtime_library().map(|_| ())
}

pub type Result<T> = std::result::Result<T, Error>;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub message: String,
}
impl Error {
    pub fn new(message: impl ToString) -> Self {
        Self {
            message: message.to_string(),
        }
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.message.fmt(f)
    }
}
impl std::error::Error for Error {}

fn trusted_path(
    root: &std::path::Path,
    path: &std::path::Path,
    outside: &'static str,
) -> Result<std::path::PathBuf> {
    let path = path.canonicalize().map_err(Error::new)?;
    if !path.starts_with(root) {
        return Err(Error::new(outside));
    }
    Ok(path)
}
