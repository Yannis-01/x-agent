//! Platform ownership of one child process range, including orphaned descendants.
use std::{io, time::Duration};
use tokio::process::{Child, Command};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix_processes;
#[cfg(windows)]
mod windows_receipts;

pub(super) struct ProcessTree {
    pid: u32,
    #[cfg(unix)]
    armed: std::sync::atomic::AtomicBool,
    #[cfg(windows)]
    job: std::os::windows::io::OwnedHandle,
    #[cfg(windows)]
    receipts: windows_receipts::ReceiptOwner,
    #[cfg(windows)]
    helpers: std::sync::Mutex<Vec<std::sync::Arc<ProcessTree>>>,
    #[cfg(all(test, windows))]
    pub(super) taskkill_stall: std::sync::atomic::AtomicBool,
}

impl ProcessTree {
    pub(super) fn spawn(command: &mut Command) -> io::Result<(Child, Self, Option<String>)> {
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        let job = windows::new_job()?;
        #[cfg(windows)]
        let receipts = windows_receipts::ReceiptOwner::new(&job)?;
        #[cfg(windows)]
        command.creation_flags(
            windows_sys::Win32::System::Threading::CREATE_SUSPENDED
                | windows_sys::Win32::System::Threading::CREATE_NO_WINDOW,
        );
        #[allow(unused_mut)]
        let mut child = command.spawn()?;
        let mut startup_error = None;
        let pid = child.id().unwrap_or_else(|| {
            startup_error = Some("spawned child has no process id".to_string());
            0
        });
        #[cfg(windows)]
        if let Err(error) = receipts.retain_root(&child, pid) {
            startup_error = Some(error.to_string());
        }
        #[cfg(windows)]
        if startup_error.is_none()
            && let Err(error) = windows::assign_and_resume(&job, &child, pid)
        {
            startup_error = Some(error.to_string());
        }
        if startup_error.is_some() {
            let _ = child.start_kill();
        }
        Ok((
            child,
            Self {
                pid,
                #[cfg(unix)]
                armed: std::sync::atomic::AtomicBool::new(true),
                #[cfg(windows)]
                job,
                #[cfg(windows)]
                receipts,
                #[cfg(windows)]
                helpers: std::sync::Mutex::new(Vec::new()),
                #[cfg(all(test, windows))]
                taskkill_stall: std::sync::atomic::AtomicBool::new(false),
            },
            startup_error,
        ))
    }

    pub(super) fn disarm(&self) {
        #[cfg(unix)]
        {
            self.armed
                .store(false, std::sync::atomic::Ordering::Release);
        }
    }

    pub(super) fn running(&self) -> Result<bool, String> {
        #[cfg(unix)]
        {
            if !self.signal(0)? {
                return Ok(false);
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                unix_processes::group_has_live_process(self.pid).map_err(|error| error.to_string())
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                self.signal(0)
            }
        }
        #[cfg(windows)]
        {
            windows::active(&self.job).map_err(|error| error.to_string())
        }
        #[cfg(not(any(unix, windows)))]
        {
            Ok(false)
        }
    }

    pub(super) fn force(&self) -> Result<(), String> {
        #[cfg(unix)]
        {
            self.signal(libc::SIGKILL).map(|_| ())
        }
        #[cfg(windows)]
        {
            let mut error = windows::kill(&self.job)
                .err()
                .map(|error| error.to_string());
            let helpers = self.helpers.lock().expect("helper owner poisoned").clone();
            for helper in helpers {
                if let Err(detail) = helper.force() {
                    error.get_or_insert(detail);
                }
            }
            error.map_or(Ok(()), Err)
        }
        #[cfg(not(any(unix, windows)))]
        {
            Ok(())
        }
    }

    pub(super) fn observe(&self) -> Result<(), String> {
        #[cfg(windows)]
        {
            self.receipts
                .observe(&self.job)
                .map_err(|error| error.to_string())?;
            let helpers = self.helpers.lock().expect("helper owner poisoned").clone();
            for helper in helpers {
                helper.observe()?;
            }
        }
        Ok(())
    }

    pub(super) fn confirmed(&self) -> Result<bool, String> {
        #[cfg(windows)]
        {
            if !self
                .receipts
                .confirmed(&self.job)
                .map_err(|error| error.to_string())?
            {
                return Ok(false);
            }
            let helpers = self.helpers.lock().expect("helper owner poisoned").clone();
            for helper in helpers {
                if !helper.confirmed()? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        #[cfg(not(windows))]
        {
            self.running().map(|running| !running)
        }
    }

    pub(super) fn confirmation_detail(&self) -> String {
        #[cfg(windows)]
        {
            self.receipts.pending_detail()
        }
        #[cfg(not(windows))]
        {
            "process group exit confirmation incomplete".into()
        }
    }

    pub(super) async fn terminate(
        &self,
        child: &mut Child,
        grace: Duration,
        confirmation: Duration,
    ) -> Result<std::process::ExitStatus, String> {
        #[cfg(windows)]
        let mut helper_error = None;
        #[cfg(unix)]
        {
            self.signal(libc::SIGTERM)?;
            let started = tokio::time::Instant::now();
            loop {
                let _ = child.try_wait().map_err(|error| error.to_string())?;
                if !self.running()? {
                    return child.wait().await.map_err(|error| error.to_string());
                }
                if started.elapsed() >= grace {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            self.signal(libc::SIGKILL)?;
            let confirming = tokio::time::Instant::now();
            while self.running()? {
                if confirming.elapsed() >= confirmation {
                    return Err("process group exit confirmation timed out".into());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        #[cfg(windows)]
        {
            // Retain taskkill's graceful tree request when the root is alive.
            // The job remains authoritative after that root has already exited.
            self.observe()?;
            let started = tokio::time::Instant::now();
            if child
                .try_wait()
                .map_err(|error| error.to_string())?
                .is_none()
                && let Err(error) = self.taskkill_owned(false, grace, confirmation).await
            {
                helper_error = Some(error.to_string());
            }
            while self.running()? && started.elapsed() < grace {
                self.observe()?;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if self.running()? {
                self.observe()?;
                let root_alive = child
                    .try_wait()
                    .map_err(|error| error.to_string())?
                    .is_none();
                // Native force occurs at Spec grace, before waiting for a
                // potentially stalled compatibility helper.
                self.force()?;
                if root_alive
                    && let Err(error) = self.taskkill_owned(true, confirmation, confirmation).await
                {
                    helper_error.get_or_insert_with(|| error.to_string());
                }
                // Query the owned job, not a recycled numeric root pid. Drain
                // every member before completing a wait or plugin retirement.
                let confirming = tokio::time::Instant::now();
                while self.running()? {
                    if confirming.elapsed() >= confirmation {
                        return Err("job termination confirmation timed out".into());
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            // ActiveProcesses reaches zero during termination before every
            // process HANDLE is signalled. Retain identities before the kill
            // and wait for actual exit, rather than just the job's counter.
            let confirming = tokio::time::Instant::now();
            while !self.confirmed()? {
                if confirming.elapsed() >= confirmation {
                    return Err(self.confirmation_detail());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        #[cfg(not(any(unix, windows)))]
        child.start_kill().map_err(|error| error.to_string())?;
        let status = tokio::time::timeout(confirmation, child.wait())
            .await
            .map_err(|_| "root exit confirmation timed out".to_string())?
            .map_err(|error| error.to_string())?;
        #[cfg(windows)]
        if let Some(detail) = helper_error {
            return Err(detail);
        }
        Ok(status)
    }

    #[cfg(windows)]
    async fn taskkill_owned(
        &self,
        force: bool,
        budget: Duration,
        confirmation: Duration,
    ) -> io::Result<()> {
        let mut command = windows::taskkill_command(self.pid, force);
        #[cfg(test)]
        if self
            .taskkill_stall
            .load(std::sync::atomic::Ordering::Acquire)
        {
            command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "executor::host::tests::stalled_helper_fixture",
                    "--nocapture",
                ])
                .env("CODEAGENT_STALLED_HELPER_FIXTURE", "1")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true);
        }
        let (mut child, tree, startup_error) = Self::spawn(&mut command)?;
        drop(command);
        let tree = std::sync::Arc::new(tree);
        self.helpers
            .lock()
            .expect("helper owner poisoned")
            .push(tree.clone());
        if let Some(detail) = startup_error {
            let _ = tree.force();
            let _ = tokio::time::timeout(confirmation, child.wait()).await;
            return Err(io::Error::other(detail));
        }
        match tokio::time::timeout(budget, child.wait()).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) => {
                let _ = tree.force();
                Err(error)
            }
            Err(_) => {
                if !force {
                    // Grace elapsed while the compatibility request was still
                    // running. Force the target now; helper cleanup gets only
                    // its separate post-kill confirmation budget.
                    windows::kill(&self.job)?;
                    match tokio::time::timeout(confirmation, child.wait()).await {
                        Ok(Ok(_)) => return Ok(()),
                        Ok(Err(error)) => {
                            let _ = tree.force();
                            return Err(error);
                        }
                        Err(_) => {}
                    }
                }
                let _ = tree.force();
                let _ = tokio::time::timeout(confirmation, child.wait()).await;
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "termination helper exceeded its budget",
                ))
            }
        }
    }

    #[cfg(all(test, windows))]
    pub(super) fn helper_pids(&self) -> Vec<u32> {
        self.helpers
            .lock()
            .expect("helper owner poisoned")
            .iter()
            .map(|helper| helper.pid)
            .collect()
    }
    #[cfg(all(test, windows))]
    pub(super) fn root_pid(&self) -> u32 {
        self.pid
    }

    #[cfg(unix)]
    fn signal(&self, signal: libc::c_int) -> Result<bool, String> {
        if self.pid == 0 {
            return Err("private group identity is unavailable".into());
        }
        let pid = libc::pid_t::try_from(self.pid).map_err(|_| "pid is out of range".to_string())?;
        // SAFETY: process_group(0) created a private group with this child pid.
        // Negative pid targets that group; signal zero only probes existence.
        if unsafe { libc::kill(-pid, signal) } == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            Ok(false)
        } else {
            Err(error.to_string())
        }
    }
}

#[cfg(unix)]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        // Runtime shutdown/task abortion can drop the supervisor before it has
        // driven async termination. Child::kill_on_drop covers only the root;
        // keep the private group armed until normal resource completion.
        if self.armed.load(std::sync::atomic::Ordering::Acquire) {
            let _ = self.signal(libc::SIGKILL);
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                Thread32Next,
            },
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
                JobObjectExtendedLimitInformation, QueryInformationJobObject,
                SetInformationJobObject, TerminateJobObject,
            },
            Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME},
        },
    };

    pub(super) fn new_job() -> io::Result<OwnedHandle> {
        // SAFETY: null arguments create a private, non-inheritable unnamed job.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: success returned an owned job handle, closed exactly once.
        let job = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the buffer and length match the selected information class.
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    pub(super) fn assign_and_resume(job: &OwnedHandle, child: &Child, pid: u32) -> io::Result<()> {
        let process = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("child process handle unavailable"))?;
        // SAFETY: both handles remain live for the call; child is suspended so
        // it cannot create a descendant before joining the private job.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // std/Tokio do not expose the primary thread handle. A suspended new
        // process has one thread; locate it without running any child code.
        // SAFETY: snapshots are read-only; this process id belongs to our live child.
        let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: valid owned snapshot handle, closed once when enumeration ends.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        // SAFETY: entry has the required size and writable lifetime.
        let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
        while found != 0 {
            if entry.th32OwnerProcessID == pid {
                // SAFETY: select only our suspended child's primary thread.
                let raw = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
                if raw.is_null() {
                    return Err(io::Error::last_os_error());
                }
                // SAFETY: valid thread handle returned above, closed once.
                let thread = unsafe { OwnedHandle::from_raw_handle(raw) };
                // SAFETY: child is assigned to its job before it can run user code.
                if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
                    return Err(io::Error::last_os_error());
                }
                return Ok(());
            }
            // SAFETY: same live snapshot and correctly-sized entry.
            found = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
        }
        Err(io::Error::other("suspended child primary thread not found"))
    }

    pub(super) fn active(job: &OwnedHandle) -> io::Result<bool> {
        let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: buffer size matches the requested accounting information.
        if unsafe {
            QueryInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(accounting.ActiveProcesses != 0)
    }

    pub(super) fn kill(job: &OwnedHandle) -> io::Result<()> {
        // SAFETY: terminate only the private job owned by this process range.
        if unsafe { TerminateJobObject(job.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn member_belongs(
        job: &OwnedHandle,
        process: windows_sys::Win32::Foundation::HANDLE,
    ) -> io::Result<bool> {
        let mut member = 0;
        // SAFETY: both handles are live; the process has query access, and the
        // output bool is writable for the full duration of this call.
        if unsafe { IsProcessInJob(process, job.as_raw_handle(), &mut member) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(member != 0)
    }

    pub(super) fn taskkill_command(pid: u32, force: bool) -> Command {
        let root = crate::env_access::ENVIRONMENT
            .var_os("SystemRoot")
            .unwrap_or_else(|| "C:\\Windows".into());
        let mut command =
            Command::new(std::path::PathBuf::from(&root).join("System32/taskkill.exe"));
        command
            .args(["/PID", &pid.to_string(), "/T"])
            .env_clear()
            .env("SystemRoot", root)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .kill_on_drop(true);
        if force {
            command.arg("/F");
        }
        command
    }
}

#[cfg(all(test, windows))]
#[path = "../../tests/unit/executor/process_tree.rs"]
mod tests;
