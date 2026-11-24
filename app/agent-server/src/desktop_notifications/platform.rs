//! 向当前用户桌面投递固定文本，不继承服务凭据或调用外部通知服务。

use super::{DesktopNotice, stopping};
use std::{
    io, thread,
    time::{Duration, Instant},
};
use tokio::sync::watch;

#[cfg(any(target_os = "linux", target_os = "macos", test))]
mod unix;
#[cfg(windows)]
mod windows;

const CHECK: Duration = Duration::from_millis(25);

pub(super) fn deliver(notice: DesktopNotice, shutdown: &watch::Receiver<bool>) -> io::Result<()> {
    if stopping(shutdown) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    #[cfg(windows)]
    return windows::deliver(notice, shutdown);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    return unix::deliver(notice, shutdown);
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = notice;
        Err(io::ErrorKind::Unsupported.into())
    }
}
