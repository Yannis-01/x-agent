//! Only this adapter touches the actual process environment or persistent OS settings.

#[cfg(not(windows))]
use environment_management_contracts::Scope;
use std::ffi::OsString;

pub(crate) fn process(name: &str) -> Option<OsString> {
    if name.is_empty() || name.contains(['=', '\0']) {
        return None;
    }
    std::env::var_os(name)
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{read, write};

// A shell startup file cannot provide a portable system/user environment store.
#[cfg(not(windows))]
pub(crate) fn read(_: Scope, _: &str) -> std::io::Result<Option<OsString>> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(not(windows))]
pub(crate) fn write(_: Scope, _: &str, _: Option<&std::ffi::OsStr>) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
#[path = "../tests/unit/host/tests.rs"]
mod tests;
