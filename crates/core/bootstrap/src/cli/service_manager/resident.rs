//! 常驻服务的命令行入口与发现协议连接。

use super::{CliHost, invalid};
use codeagent_plugin_updates_and_operations::service_manager::resident::{
    self as plugin, ResidentRequest,
};
use std::{
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
    time::Duration,
};

pub(in super::super) fn run(
    command: &OsStr,
    mut args: impl Iterator<Item = OsString>,
) -> io::Result<()> {
    if command != "resident-stop" && !stdout_pipe()? {
        return Err(io::Error::other(
            "resident credentials require a private stdout pipe",
        ));
    }
    let stopping = command == "resident-stop";
    let ensure = command == "resident-connect";
    let dir = match args.next() {
        Some(flag) if flag == "--data-dir" => PathBuf::from(args.next().ok_or_else(invalid)?),
        None if stopping => {
            let path = crate::cli::resident_data_dir::default_data_dir()?;
            if !path.try_exists()? {
                return Ok(());
            }
            path
        }
        _ => return Err(invalid()),
    };
    let startup_timeout = match args.next() {
        None => Duration::from_secs(30),
        Some(flag) if ensure && flag == "--timeout-ms" => {
            let millis = args
                .next()
                .and_then(|s| s.to_str()?.parse::<u64>().ok())
                .ok_or_else(invalid)?;
            Duration::from_millis(millis)
        }
        _ => return Err(invalid()),
    };
    if !dir.is_absolute() || args.next().is_some() {
        return Err(invalid());
    }
    plugin::run(
        ResidentRequest {
            ensure,
            stopping,
            directory: &dir,
            timeout: startup_timeout,
        },
        &mut io::stdout().lock(),
        &CliHost,
    )
}

/// Uses the same locking, ownership checks and discovery as the SDK helper.
pub(in super::super) fn connect(dir: &Path) -> io::Result<Connection> {
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    plugin::run(
        ResidentRequest {
            ensure: true,
            stopping: false,
            directory: dir,
            timeout: Duration::from_secs(30),
        },
        &mut *bytes,
        &CliHost,
    )?;
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Reply {
        Ready(Connection),
        Status(String),
    }
    match serde_json::from_slice(&bytes)? {
        Reply::Ready(connection) if connection.protocol == 1 => Ok(connection),
        Reply::Status(status) if status == "timeout" => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "resident startup timed out",
        )),
        _ => Err(io::Error::other("incompatible resident discovery protocol")),
    }
}

#[derive(serde::Deserialize)]
pub(in super::super) struct Connection {
    protocol: u8,
    pub address: std::net::SocketAddr,
    pub token: String,
}

impl Drop for Connection {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.token.zeroize();
    }
}

#[cfg(unix)]
fn stdout_pipe() -> io::Result<bool> {
    use std::os::{fd::AsFd, unix::fs::FileTypeExt};
    Ok(
        std::fs::File::from(io::stdout().as_fd().try_clone_to_owned()?)
            .metadata()?
            .file_type()
            .is_fifo(),
    )
}

#[cfg(windows)]
fn stdout_pipe() -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
    // SAFETY: stdout retains ownership of the handle for the duration of this call.
    Ok(unsafe { GetFileType(io::stdout().as_raw_handle()) } == FILE_TYPE_PIPE)
}
