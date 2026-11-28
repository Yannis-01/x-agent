//! 挂起创建 AppContainer 进程，配额与进程限制生效后才恢复线程。

use super::security::ContainerSid;
use std::{
    ffi::OsStr,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr,
    sync::Arc,
};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    Security::SECURITY_CAPABILITIES,
    System::{
        JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
        },
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
            InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
            PROC_THREAD_ATTRIBUTE_JOB_LIST, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
            PROCESS_INFORMATION, ResumeThread, STARTUPINFOEXW, UpdateProcThreadAttribute,
            WaitForSingleObject,
        },
    },
};

pub(super) struct Child {
    job: OwnedHandle,
    process: Arc<OwnedHandle>,
    pub(super) id: u32,
}

impl Child {
    pub(super) fn start<Permit>(
        artifact: &Path,
        cwd: &Path,
        container: &ContainerSid,
        environment: &[u16],
        memory: usize,
        acquire_creation_permit: impl FnOnce() -> io::Result<Permit>,
    ) -> io::Result<Self> {
        let job = create_job(memory).map_err(|error| stage_error("job", error))?;
        let capabilities = SECURITY_CAPABILITIES {
            AppContainerSid: container.raw,
            ..Default::default()
        };
        let jobs = [job.as_raw_handle()];
        let mut list = Attributes::new().map_err(|error| stage_error("attributes", error))?;
        list.add(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &capabilities)
            .map_err(|error| stage_error("capabilities", error))?;
        list.add(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)
            .map_err(|error| stage_error("job ownership", error))?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.lpAttributeList = list.raw();
        let executable = wide(artifact.as_os_str());
        let cwd = wide(cwd.as_os_str());
        let mut information = PROCESS_INFORMATION::default();
        // 文件与隔离资源已准备，撤销许可只覆盖进程创建和安全身份确认。
        let permit = acquire_creation_permit()?;
        // 原子加入 Job。即使父进程在创建子进程后立即退出，系统也会终止子进程。
        let started = unsafe {
            CreateProcessW(
                executable.as_ptr(),
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                0,
                CREATE_SUSPENDED
                    | CREATE_NO_WINDOW
                    | CREATE_UNICODE_ENVIRONMENT
                    | EXTENDED_STARTUPINFO_PRESENT,
                environment.as_ptr().cast(),
                cwd.as_ptr(),
                &startup.StartupInfo,
                &mut information,
            )
        };
        if started == 0 {
            return Err(stage_error("process creation", io::Error::last_os_error()));
        }
        let process = Arc::new(unsafe { OwnedHandle::from_raw_handle(information.hProcess) });
        let thread = unsafe { OwnedHandle::from_raw_handle(information.hThread) };
        let child = Self {
            job,
            process,
            id: information.dwProcessId,
        };
        container.check_process(child.process.as_raw_handle())?;
        if unsafe { ResumeThread(thread.as_raw_handle()) } != 1 {
            return Err(io::Error::other("could not resume isolated Worker"));
        }
        drop(permit);
        Ok(child)
    }

    pub(super) fn resource_source(&self) -> crate::executor::worker_resources::NativeProcess {
        crate::executor::worker_resources::NativeProcess(Arc::clone(&self.process))
    }

    pub(super) async fn wait(&self) -> io::Result<u32> {
        loop {
            match unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } {
                WAIT_OBJECT_0 => {
                    let mut code = 0;
                    return if unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &mut code) }
                        == 0
                    {
                        Err(io::Error::last_os_error())
                    } else {
                        Ok(code)
                    };
                }
                WAIT_TIMEOUT => tokio::time::sleep(std::time::Duration::from_millis(25)).await,
                _ => return Err(io::Error::last_os_error()),
            }
        }
    }

    pub(super) async fn terminate_and_wait(&self) -> io::Result<()> {
        match unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => return Ok(()),
            WAIT_TIMEOUT => {}
            _ => return Err(io::Error::last_os_error()),
        }
        if unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) } == 0 {
            let error = io::Error::last_os_error();
            if unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } != WAIT_OBJECT_0 {
                return Err(error);
            }
        }
        tokio::time::timeout(std::time::Duration::from_secs(2), self.wait())
            .await
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Worker job did not exit after termination",
                )
            })??;
        Ok(())
    }
}

fn stage_error(stage: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("Worker {stage} failed: {error}"))
}

impl Drop for Child {
    fn drop(&mut self) {
        // 先终止隔离 Job 再等待工件解锁。Job 句柄关闭时也会兜底终止。
        unsafe {
            TerminateJobObject(self.job.as_raw_handle(), 1);
            WaitForSingleObject(self.process.as_raw_handle(), 1_000);
        }
    }
}

fn create_job(memory: usize) -> io::Result<OwnedHandle> {
    let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    limits.ProcessMemoryLimit = memory;
    if unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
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
        const COUNT: u32 = 2;
        let mut bytes = 0;
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), COUNT, 0, &mut bytes) };
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0_usize; bytes.div_ceil(size_of::<usize>())];
        if unsafe {
            InitializeProcThreadAttributeList(buffer.as_mut_ptr().cast(), COUNT, 0, &mut bytes)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(buffer))
    }

    fn raw(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }

    fn add<T>(&mut self, key: u32, value: &T) -> io::Result<()> {
        if unsafe {
            UpdateProcThreadAttribute(
                self.raw(),
                0,
                key as usize,
                (value as *const T).cast(),
                size_of::<T>(),
                ptr::null_mut(),
                ptr::null(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.raw()) };
    }
}

pub(super) fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}
