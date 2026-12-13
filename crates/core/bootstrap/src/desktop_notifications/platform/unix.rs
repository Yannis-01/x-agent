//! 只使用本机成功安装的系统助手，环境和等待时间均受限。

#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::*;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::process::{Command, Stdio};

#[cfg(target_os = "linux")]
pub(super) fn deliver(notice: DesktopNotice, shutdown: &watch::Receiver<bool>) -> io::Result<()> {
    let address = local_bus(
        crate::env_access::ENVIRONMENT
            .var("DBUS_SESSION_BUS_ADDRESS")
            .ok()
            .as_deref(),
        crate::env_access::ENVIRONMENT
            .var("XDG_RUNTIME_DIR")
            .ok()
            .as_deref(),
    )
    .ok_or(io::ErrorKind::NotConnected)?;
    let mut command = Command::new("/usr/bin/notify-send");
    command
        .env_clear()
        .env("DBUS_SESSION_BUS_ADDRESS", address)
        .args([
            "--app-name=CodeAgent",
            "--expire-time=6000",
            "--",
            notice.title(),
            notice.body(),
        ]);
    wait(command, shutdown)
}

#[cfg(target_os = "macos")]
pub(super) fn deliver(notice: DesktopNotice, shutdown: &watch::Receiver<bool>) -> io::Result<()> {
    // 文案以数据参数传入，不拼接 AppleScript 源码。
    const SCRIPT: &str =
        "on run argv\ndisplay notification (item 2 of argv) with title (item 1 of argv)\nend run";
    let mut command = Command::new("/usr/bin/osascript");
    command
        .env_clear()
        .args(["-e", SCRIPT, notice.title(), notice.body()]);
    wait(command, shutdown)
}

#[cfg(any(target_os = "linux", test))]
fn local_bus(address: Option<&str>, runtime: Option<&str>) -> Option<String> {
    let valid = |value: &str| {
        !value.is_empty()
            && value.len() <= 1024
            && !value.chars().any(char::is_control)
            && !value.contains([';', '\\'])
    };
    if let Some(address) = address {
        // 只允许 Unix 传输。禁用回退地址、自定义命令和网络会话总线。
        let mut parts = address.split(',');
        let socket = parts.next()?;
        let guid = parts.next();
        let valid_guid = guid.is_none_or(|guid| {
            guid.strip_prefix("guid=").is_some_and(|value| {
                value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        });
        if valid(address)
            && valid_guid
            && parts.next().is_none()
            && (socket.starts_with("unix:path=/")
                || socket
                    .strip_prefix("unix:abstract=")
                    .is_some_and(|path| !path.is_empty()))
        {
            return Some(address.to_owned());
        }
        return None;
    }
    let runtime = runtime
        .filter(|path| valid(path) && path.starts_with('/') && !path.contains([',', '%']))?;
    Some(format!("unix:path={}/bus", runtime.trim_end_matches('/')))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn wait(mut command: Command, shutdown: &watch::Receiver<bool>) -> io::Result<()> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let result = loop {
        if stopping(shutdown) {
            break Err(io::ErrorKind::Interrupted.into());
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err(io::ErrorKind::NotConnected.into()),
            Ok(None) if Instant::now() < deadline => thread::sleep(CHECK),
            Ok(None) => break Err(io::ErrorKind::TimedOut.into()),
            Err(error) => break Err(error),
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    result
}

#[cfg(test)]
#[path = "../../../tests/unit/desktop_notifications/platform/unix/tests.rs"]
mod tests;
