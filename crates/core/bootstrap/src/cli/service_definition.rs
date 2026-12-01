//! 本机用户服务的声明式部署定义。

use codeagent_plugin_updates_and_operations::release_install::ReleaseInstall;
use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    net::SocketAddr,
    path::Path,
};

#[cfg(any(target_os = "macos", test))]
#[path = "service_definition/macos.rs"]
mod macos;
#[cfg(any(target_os = "linux", test))]
#[path = "service_definition/systemd.rs"]
mod systemd;
#[cfg(any(windows, test))]
#[path = "service_definition/windows.rs"]
mod windows;

#[cfg(windows)]
pub(super) fn current_windows_sid() -> io::Result<String> {
    windows::current_user_sid()
}

#[derive(Clone, Copy)]
enum Platform {
    #[cfg(any(windows, test))]
    Windows,
    #[cfg(any(target_os = "macos", test))]
    Macos,
    #[cfg(any(target_os = "linux", test))]
    Systemd,
}

struct LaunchSpec<'a> {
    executable: &'a str,
    data_dir: &'a str,
    bind: SocketAddr,
    installation: Option<&'a str>,
    extra_arguments: &'a [String],
    release_root: Option<&'a str>,
}

impl<'a> LaunchSpec<'a> {
    fn new(
        platform: Platform,
        executable: &'a str,
        data_dir: &'a str,
        bind: SocketAddr,
    ) -> io::Result<Self> {
        Self::with_transport(
            platform,
            executable,
            data_dir,
            bind,
            &codeagent_plugin_configuration_and_feature_flags::Transport::default(),
        )
    }

    fn with_transport(
        platform: Platform,
        executable: &'a str,
        data_dir: &'a str,
        bind: SocketAddr,
        transport: &codeagent_plugin_configuration_and_feature_flags::Transport,
    ) -> io::Result<Self> {
        // 定义保留启动 Profile，生成和启动使用相同的地址白名单。
        if !bind.ip().is_loopback()
            || !transport.bind.contains(&bind.ip())
            || bind.port() == 0
            || matches!(bind, SocketAddr::V6(addr) if addr.scope_id() != 0 || addr.flowinfo() != 0)
        {
            return Err(invalid(
                "service address must be an allowed unscoped loopback endpoint with a fixed port",
            ));
        }
        if !valid_path(platform, executable) || !valid_path(platform, data_dir) {
            return Err(invalid(
                "service definition requires fully qualified local paths",
            ));
        }
        Ok(Self {
            executable,
            data_dir,
            bind,
            installation: None,
            extra_arguments: &[],
            release_root: None,
        })
    }

    fn with_release_root(mut self, platform: Platform, root: Option<&'a str>) -> io::Result<Self> {
        if root.is_some_and(|path| !valid_path(platform, path)) {
            return Err(invalid(
                "service definition requires a fully qualified release root",
            ));
        }
        self.release_root = root;
        Ok(self)
    }

    fn launcher_registration(&self) -> Option<&'static str> {
        self.installation.map(|_| "--registered-service")
    }
}

pub(super) fn render_managed(
    executable: &str,
    directory: &str,
    bind: SocketAddr,
    installation: &str,
    arguments: &[String],
    transport: &codeagent_plugin_configuration_and_feature_flags::Transport,
    release_root: Option<&str>,
) -> io::Result<String> {
    #[cfg(windows)]
    let platform = Platform::Windows;
    #[cfg(target_os = "linux")]
    let platform = Platform::Systemd;
    #[cfg(target_os = "macos")]
    let platform = Platform::Macos;
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    {
        let mut spec =
            LaunchSpec::with_transport(platform, executable, directory, bind, transport)?
                .with_release_root(platform, release_root)?;
        spec.installation = Some(installation);
        spec.extra_arguments = arguments;
        #[cfg(windows)]
        return Ok(windows::render(&spec, &windows::current_user_sid()?));
        #[cfg(target_os = "linux")]
        return Ok(systemd::render(&spec));
        #[cfg(target_os = "macos")]
        return Ok(macos::render(&spec));
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    render_native(executable, directory, bind, release_root)
}

fn valid_path(platform: Platform, path: &str) -> bool {
    if path
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}'))
    {
        return false;
    }
    let (body, separator) = match platform {
        #[cfg(any(windows, test))]
        Platform::Windows => {
            // Windows 任务定义可展开百分号变量，使用固定本地磁盘路径避免运行时替换。
            if !matches!(
                path.as_bytes(),
                [b'A'..=b'Z' | b'a'..=b'z', b':', b'\\', _, ..]
            ) || path[3..].contains(['%', '"', '/', ':', '<', '>', '|', '?', '*'])
            {
                return false;
            }
            (&path[3..], '\\')
        }
        #[cfg(any(target_os = "linux", target_os = "macos", test))]
        _ => {
            let Some(body) = path.strip_prefix('/') else {
                return false;
            };
            (body, '/')
        }
    };
    let body = body.trim_end_matches(separator);
    !body.is_empty()
        && body
            .split(separator)
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

pub(super) const USAGE: &str = "codeagent-server service-definition --data-dir <absolute-path> [--bind <loopback:port>] [--release-root <absolute-path>]";

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut data_dir = None;
    let mut bind = None;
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
    let definition = render_native(&executable, &data_dir, bind, release_root.as_deref())?;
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

#[cfg(windows)]
fn render_native(
    executable: &str,
    data_dir: &str,
    bind: SocketAddr,
    root: Option<&str>,
) -> io::Result<String> {
    let spec = LaunchSpec::new(Platform::Windows, executable, data_dir, bind)?
        .with_release_root(Platform::Windows, root)?;
    Ok(windows::render(&spec, &windows::current_user_sid()?))
}

#[cfg(target_os = "linux")]
fn render_native(
    executable: &str,
    data_dir: &str,
    bind: SocketAddr,
    root: Option<&str>,
) -> io::Result<String> {
    let spec = LaunchSpec::new(Platform::Systemd, executable, data_dir, bind)?
        .with_release_root(Platform::Systemd, root)?;
    Ok(systemd::render(&spec))
}

#[cfg(target_os = "macos")]
fn render_native(
    executable: &str,
    data_dir: &str,
    bind: SocketAddr,
    root: Option<&str>,
) -> io::Result<String> {
    let spec = LaunchSpec::new(Platform::Macos, executable, data_dir, bind)?
        .with_release_root(Platform::Macos, root)?;
    Ok(macos::render(&spec))
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn render_native(
    _executable: &str,
    _data_dir: &str,
    _bind: SocketAddr,
    _root: Option<&str>,
) -> io::Result<String> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "service definition is unavailable for this platform",
    ))
}

#[cfg(any(windows, target_os = "macos", test))]
fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
#[path = "../../tests/unit/cli/service_definition/tests.rs"]
mod tests;
