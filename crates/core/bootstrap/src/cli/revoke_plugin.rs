//! 原生本机离线撤销参数与可信信任根装配。

use super::plugin_trust;
use codeagent_plugin_extension_management::PluginPackagePin;
use core_bootstrap::revoke_local_plugin;
use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
};

pub(super) const USAGE: &str = "codeagent-server revoke-plugin --data-dir <path> --plugin-id <id> --plugin-version <version> --package-sha256 <sha256> --reason <reason>";

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut data = None;
    let mut id = None;
    let mut version = None;
    let mut digest = None;
    let mut reason = None;
    while let Some(flag) = args.next() {
        let target = match flag.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(());
            }
            Some("--data-dir") => &mut data,
            Some("--plugin-id") => &mut id,
            Some("--plugin-version") => &mut version,
            Some("--package-sha256") => &mut digest,
            Some("--reason") => &mut reason,
            _ => return Err(invalid_options()),
        };
        let value = args
            .next()
            .filter(|value| !value.is_empty())
            .ok_or_else(invalid_options)?;
        if target.replace(value).is_some() {
            return Err(invalid_options());
        }
    }
    let data = PathBuf::from(data.ok_or_else(invalid_options)?);
    let id = text(id)?;
    let pin = PluginPackagePin {
        version: text(version)?,
        package_sha256: text(digest)?,
    };
    let record = revoke_local_plugin(
        &data,
        &id,
        &pin,
        &text(reason)?,
        &plugin_trust::build_keys()?,
    )?;
    writeln!(
        io::stdout().lock(),
        "{}",
        serde_json::json!({"disposition": "revoked", "receipt": record})
    )
}

fn text(value: Option<OsString>) -> io::Result<String> {
    value
        .and_then(|value| value.into_string().ok())
        .ok_or_else(invalid_options)
}

fn invalid_options() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, USAGE)
}
