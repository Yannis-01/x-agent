use super::{ReleaseInstall, service::STOP_LOCK};
use std::{
    io,
    process::{Child, ExitStatus},
};

impl ReleaseInstall {
    pub(super) fn stop_requested(&self) -> io::Result<bool> {
        let file = self.open_lock_file(STOP_LOCK)?;
        match file.try_lock_shared() {
            Ok(()) => file.unlock().map(|()| false),
            Err(std::fs::TryLockError::WouldBlock) => Ok(true),
            Err(error) => Err(io::Error::from(error)),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn wait(mut child: Child, interrupted: &impl Fn() -> bool) -> io::Result<ExitStatus> {
    use rustix::{
        io::Errno,
        process::{Pid, Signal, kill_process},
    };
    use std::{thread, time::Duration};

    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if interrupted() {
            // The child still belongs to us until wait reaps it. Send TERM once to enter Core's drain path.
            match kill_process(Pid::from_child(&child), Signal::TERM) {
                Ok(()) | Err(Errno::SRCH) => return child.wait(),
                Err(error) => return Err(error.into()),
            }
        }
        thread::sleep(Duration::from_millis(35));
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn wait(mut child: Child, _: &impl Fn() -> bool) -> io::Result<ExitStatus> {
    child.wait()
}
