use std::{
    ffi::OsStr,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{
        JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
            QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        },
        Threading::{
            CREATE_NO_WINDOW, CreateProcessW, DeleteProcThreadAttributeList,
            EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, InitializeProcThreadAttributeList,
            LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION,
            STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
        },
    },
};

pub(super) const INSTALL_TIMEOUT_MS: u32 = 600_000;
/// The installer itself failed or was terminated. Its children only get a short grace period.
const JOB_EXIT_GRACE: Duration = Duration::from_secs(5);

pub(super) struct JobProcess {
    job: OwnedHandle,
    process: OwnedHandle,
}

pub(super) fn spawn(executable: &Path, root: &Path, destination: &OsStr) -> io::Result<JobProcess> {
    let job = install_job()?;
    let jobs = [job.as_raw_handle()];
    let mut attributes = Attributes::new()?;
    // Join at process creation so interruption cannot leave an unowned installer running.
    if unsafe {
        UpdateProcThreadAttribute(
            attributes.raw(),
            0,
            PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
            jobs.as_ptr().cast(),
            size_of_val(&jobs),
            null_mut(),
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.lpAttributeList = attributes.raw();
    let program: Vec<_> = executable.as_os_str().encode_wide().chain([0]).collect();
    let directory: Vec<_> = root.as_os_str().encode_wide().chain([0]).collect();
    let mut command: Vec<_> = [u16::from(b'"')]
        .into_iter()
        .chain(executable.as_os_str().encode_wide())
        .chain("\" /S ".encode_utf16())
        .chain(destination.encode_wide())
        .chain([0])
        .collect();
    let mut handles = PROCESS_INFORMATION::default();
    // CreateProcess may update the command line buffer. All input storage lives across the call.
    if unsafe {
        CreateProcessW(
            program.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT,
            null(),
            directory.as_ptr(),
            &startup.StartupInfo,
            &mut handles,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let process = unsafe { OwnedHandle::from_raw_handle(handles.hProcess) };
    drop(unsafe { OwnedHandle::from_raw_handle(handles.hThread) });
    Ok(JobProcess { job, process })
}

impl JobProcess {
    pub(super) fn wait(self) -> io::Result<()> {
        let started = Instant::now();
        let process = self.process.as_raw_handle();
        match unsafe { WaitForSingleObject(process, INSTALL_TIMEOUT_MS) } {
            WAIT_OBJECT_0 => {
                let mut exit = 0;
                if unsafe { GetExitCodeProcess(process, &mut exit) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                if exit != 0 {
                    let failure = self.wait_for_job_exit(JOB_EXIT_GRACE);
                    return Err(failure.err().unwrap_or_else(|| {
                        io::Error::other(format!("Windows installer exited with {exit}"))
                    }));
                }
                // 子进程可以比安装器主进程活得更久。成功后用安装总时限的剩余部分等待
                // 整个 Job，避免主进程刚退出就关闭 Job 并终止仍在收尾的子进程。
                let budget = Duration::from_millis(INSTALL_TIMEOUT_MS as u64);
                self.wait_for_job_exit(budget.saturating_sub(started.elapsed()).max(JOB_EXIT_GRACE))
            }
            WAIT_TIMEOUT => {
                unsafe {
                    TerminateJobObject(self.job.as_raw_handle(), 1);
                }
                self.wait_for_job_exit(JOB_EXIT_GRACE)?;
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Windows installer timed out",
                ))
            }
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn wait_for_job_exit(&self, timeout: Duration) -> io::Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            let mut information = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            if unsafe {
                QueryInformationJobObject(
                    self.job.as_raw_handle(),
                    JobObjectBasicAccountingInformation,
                    (&mut information as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            if information.ActiveProcesses == 0 {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Windows installer child processes did not exit",
                ));
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

fn install_job() -> io::Result<OwnedHandle> {
    let raw = unsafe { CreateJobObjectW(null(), null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

struct Attributes(Vec<usize>);

impl Attributes {
    fn new() -> io::Result<Self> {
        let mut size = 0;
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size) };
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0_usize; size.div_ceil(size_of::<usize>())];
        if unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 1, 0, &mut size)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(storage))
    }

    fn raw(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.raw()) };
    }
}
