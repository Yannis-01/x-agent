//! 本机用户服务定义的生成。
//!
//! 只根据启动参数校验并渲染平台定义；命令行解析、路径解析和输出由调用方负责。

use std::{
    io,
    net::{IpAddr, SocketAddr},
};

#[cfg(any(target_os = "macos", test))]
mod macos;
#[cfg(any(target_os = "linux", test))]
mod systemd;
#[cfg(any(windows, test))]
mod windows;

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
    #[cfg(test)]
    fn new(
        platform: Platform,
        executable: &'a str,
        data_dir: &'a str,
        bind: SocketAddr,
        allowed_bind: &[IpAddr],
    ) -> io::Result<Self> {
        Self::with_transport(platform, executable, data_dir, bind, allowed_bind)
    }

    fn with_transport(
        platform: Platform,
        executable: &'a str,
        data_dir: &'a str,
        bind: SocketAddr,
        allowed_bind: &[IpAddr],
    ) -> io::Result<Self> {
        // 定义保留启动 Profile，生成和启动使用相同的地址白名单。
        if !bind.ip().is_loopback()
            || !allowed_bind.contains(&bind.ip())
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

/// 生成当前平台的服务定义。
pub fn render(
    executable: &str,
    directory: &str,
    bind: SocketAddr,
    allowed_bind: &[IpAddr],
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
        let spec = LaunchSpec::with_transport(platform, executable, directory, bind, allowed_bind)?
            .with_release_root(platform, release_root)?;
        render_native(&spec)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (executable, directory, bind, allowed_bind, release_root);
        Err(unsupported())
    }
}

/// 生成由安装收据管理的服务定义。
pub fn render_managed(
    executable: &str,
    directory: &str,
    bind: SocketAddr,
    allowed_bind: &[IpAddr],
    installation: &str,
    arguments: &[String],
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
            LaunchSpec::with_transport(platform, executable, directory, bind, allowed_bind)?
                .with_release_root(platform, release_root)?;
        spec.installation = Some(installation);
        spec.extra_arguments = arguments;
        render_native(&spec)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (
            executable,
            directory,
            bind,
            allowed_bind,
            installation,
            arguments,
            release_root,
        );
        Err(unsupported())
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn render_native(spec: &LaunchSpec<'_>) -> io::Result<String> {
    #[cfg(windows)]
    return Ok(windows::render(spec, &windows::current_user_sid()?));
    #[cfg(target_os = "linux")]
    return Ok(systemd::render(spec));
    #[cfg(target_os = "macos")]
    return Ok(macos::render(spec));
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "service definition is unavailable for this platform",
    )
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

#[cfg(any(windows, target_os = "macos", test))]
fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// 服务定义中用于标识安装归属的标记。
pub fn ownership_marker(id: &str) -> String {
    format!("CodeAgent managed user service v1 {id}")
}

#[cfg(windows)]
pub fn current_windows_sid() -> io::Result<String> {
    windows::current_user_sid()
}

fn invalid(detail: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, detail)
}

#[cfg(test)]
#[path = "../../tests/unit/service_definition/tests.rs"]
mod tests;
