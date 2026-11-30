use std::{
    collections::BTreeSet,
    io,
    process::ExitStatus,
    sync::{Mutex, OnceLock},
};

struct Registry {
    children: BTreeSet<libc::pid_t>,
    exiting: bool,
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    children: BTreeSet::new(),
    exiting: false,
});
static INSTALLED: OnceLock<bool> = OnceLock::new();

pub(super) struct ExitRegistration {
    pid: libc::pid_t,
    active: bool,
}

impl ExitRegistration {
    pub(super) fn spawn(
        command: &mut tokio::process::Command,
    ) -> io::Result<(tokio::process::Child, Self)> {
        let installed = INSTALLED.get_or_init(|| {
            // The callback has static lifetime and may run at normal process exit.
            unsafe { libc::atexit(terminate_children) == 0 }
        });
        if !installed {
            return Err(io::Error::other("Could not register CodeAgent exit hook"));
        }
        let mut registry = REGISTRY.lock().unwrap_or_else(|error| error.into_inner());
        if registry.exiting {
            return Err(io::Error::other(
                "Cannot spawn CodeAgent during process exit",
            ));
        }
        let child = command.spawn()?;
        let pid = child
            .id()
            .and_then(|pid| libc::pid_t::try_from(pid).ok())
            .filter(|pid| *pid > 0)
            .ok_or_else(|| io::Error::other("Invalid child PID"))?;
        registry.children.insert(pid);
        Ok((child, Self { pid, active: true }))
    }

    pub(super) fn try_wait(
        &mut self,
        child: &mut tokio::process::Child,
    ) -> io::Result<Option<ExitStatus>> {
        let mut registry = REGISTRY.lock().unwrap_or_else(|error| error.into_inner());
        let status = child.try_wait();
        if self.active
            && (matches!(&status, Ok(Some(_)))
                || matches!(&status, Err(error) if error.raw_os_error() == Some(libc::ECHILD)))
        {
            registry.children.remove(&self.pid);
            self.active = false;
        }
        status
    }

    pub(super) fn terminate(&mut self) -> io::Result<()> {
        let mut registry = REGISTRY.lock().unwrap_or_else(|error| error.into_inner());
        if self.active && registry.children.contains(&self.pid) {
            // Stop takes ownership of shutdown. Dropping the runtime must not
            // turn a successfully delivered SIGTERM into a SIGKILL.
            if unsafe { libc::kill(self.pid, libc::SIGTERM) } != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error);
                }
            }
            registry.children.remove(&self.pid);
            self.active = false;
        }
        Ok(())
    }

    pub(super) fn start_kill(&self, child: &mut tokio::process::Child) -> io::Result<()> {
        let registry = REGISTRY.lock().unwrap_or_else(|error| error.into_inner());
        if self.active && registry.children.contains(&self.pid) {
            child.start_kill()?;
        }
        Ok(())
    }

    pub(super) fn dispose(&mut self, child: &mut tokio::process::Child) {
        let mut registry = REGISTRY.lock().unwrap_or_else(|error| error.into_inner());
        if self.active
            && registry.children.remove(&self.pid)
            && matches!(child.try_wait(), Ok(None))
        {
            // Signal before allowing Tokio to take over cleanup of the dropped Child.
            let _ = child.start_kill();
        }
        self.active = false;
    }
}

impl Drop for ExitRegistration {
    fn drop(&mut self) {
        if self.active {
            let mut registry = REGISTRY.lock().unwrap_or_else(|error| error.into_inner());
            registry.children.remove(&self.pid);
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/launcher/exit_hook.rs"]
mod tests;

extern "C" fn terminate_children() {
    let mut registry = REGISTRY.lock().unwrap_or_else(|error| error.into_inner());
    registry.exiting = true;
    let mut active = std::mem::take(&mut registry.children);
    active.retain(|pid| {
        let mut status = 0;
        // Verify that the PID still belongs to a running direct child before signalling.
        unsafe {
            libc::waitpid(*pid, &mut status, libc::WNOHANG) == 0
                && libc::kill(*pid, libc::SIGKILL) == 0
        }
    });
    // Bound the wait so a process stuck in a kernel call cannot hold up SDK exit.
    for _ in 0..20 {
        active.retain(|pid| {
            let mut status = 0;
            // Wait only for this child, without blocking the process exit hook.
            unsafe { libc::waitpid(*pid, &mut status, libc::WNOHANG) == 0 }
        });
        if active.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}
