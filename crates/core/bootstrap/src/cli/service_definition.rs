//! 本机用户服务定义的命令行入口。

use codeagent_plugin_updates_and_operations::release_install::ReleaseInstall;
use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    net::SocketAddr,
    path::Path,
};

pub(super) const USAGE: &str = "codeagent service-definition --data-dir <absolute-path> [--bind <loopback:port>] [--release-root <absolute-path>]";

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut data_dir = None;
    let mut bind: Option<SocketAddr> = None;
    let mut release_root = None;
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(());
            }
            Some("--data-dir") if data_dir.is_none() => {
                data_dir = Some(next_value(&mut args)?);
            }
            Some("--bind") if bind.is_none() => {
                bind = Some(next_value(&mut args)?.parse().map_err(|_| invalid(USAGE))?);
            }
            Some("--release-root") if release_root.is_none() => {
                release_root = Some(next_value(&mut args)?);
            }
            _ => return Err(invalid(USAGE)),
        }
    }
    let data_dir = data_dir.ok_or_else(|| invalid(USAGE))?;
    let (executable, release_root) = if let Some(root) = &release_root {
        let root = Path::new(root);
        let install = ReleaseInstall::open_managed(root)?;
        (
            super::service_manager::normalized_path(&install.stable_launcher()?)?,
            Some(super::service_manager::normalized_path(root)?),
        )
    } else {
        let executable = env::current_exe()?
            .into_os_string()
            .into_string()
            .map_err(|_| invalid("service executable path is not representable as UTF-8"))?;
        (executable, None)
    };
    let bind = bind.unwrap_or_else(|| super::DEFAULT_BIND.parse().expect("valid default address"));
    let definition = codeagent_plugin_updates_and_operations::service_definition::render(
        &executable,
        &data_dir,
        bind,
        &codeagent_plugin_configuration_and_feature_flags::Transport::default().bind,
        release_root.as_deref(),
    )?;
    io::stdout().lock().write_all(definition.as_bytes())
}

fn next_value(args: &mut impl Iterator<Item = OsString>) -> io::Result<String> {
    args.next()
        .and_then(|value| value.into_string().ok())
        .ok_or_else(|| invalid(USAGE))
}

fn invalid(detail: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, detail)
}
