//! 可信本机用户显式安装签名 ZIP 的离线命令。

use super::plugin_trust;
use codeagent_plugin_extension_management::InstallDisposition;
use codeagent_plugin_extension_management::install_local_plugin;
use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
};

pub(super) const USAGE: &str = "codeagent install-plugin --data-dir <path> --package <signed.zip>";

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut data_dir = None;
    let mut package = None;
    while let Some(flag) = args.next() {
        let target = match flag.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(());
            }
            Some("--data-dir") => &mut data_dir,
            Some("--package") => &mut package,
            _ => return Err(invalid_options()),
        };
        let value = args
            .next()
            .filter(|value| !value.is_empty())
            .ok_or_else(invalid_options)?;
        if target.replace(PathBuf::from(value)).is_some() {
            return Err(invalid_options());
        }
    }
    let (Some(data_dir), Some(package)) = (data_dir, package) else {
        return Err(invalid_options());
    };
    let report = install_local_plugin(&data_dir, &package, &plugin_trust::build_keys()?)?;
    let disposition = match report.disposition {
        InstallDisposition::Installed => "installed",
        InstallDisposition::AlreadyInstalled => "already_installed",
    };
    writeln!(
        io::stdout().lock(),
        "{}",
        serde_json::json!({"disposition": disposition, "receipt": report.receipt})
    )
}

fn invalid_options() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, USAGE)
}
