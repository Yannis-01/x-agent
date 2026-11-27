//! 按创建时的内核进程句柄读取。观测不通过 PID 重新打开进程。

use super::WorkerProcessResources;
use std::{
    mem::size_of,
    os::windows::io::{AsRawHandle, OwnedHandle},
    sync::Arc,
};
use windows_sys::Win32::{
    Foundation::{FILETIME, WAIT_TIMEOUT},
    System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::{GetProcessTimes, WaitForSingleObject},
    },
};

#[derive(Clone)]
pub(crate) struct NativeProcess(pub(crate) Arc<OwnedHandle>);

impl NativeProcess {
    pub(super) fn sample(&self) -> WorkerProcessResources {
        WorkerProcessResources {
            cpu_millis: self.cpu_millis(),
            resident_memory_bytes: self.working_set(),
            disk_used_bytes: None,
        }
    }

    fn cpu_millis(&self) -> Option<u64> {
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let read = unsafe {
            GetProcessTimes(
                self.0.as_raw_handle(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        };
        if read == 0 {
            return None;
        }
        u64::try_from((file_time(kernel) + file_time(user)) / 10_000).ok()
    }

    fn working_set(&self) -> Option<u64> {
        let handle = self.0.as_raw_handle();
        if unsafe { WaitForSingleObject(handle, 0) } != WAIT_TIMEOUT {
            return None;
        }
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: size,
            ..Default::default()
        };
        if unsafe { K32GetProcessMemoryInfo(handle, &mut counters, size) } == 0
            || unsafe { WaitForSingleObject(handle, 0) } != WAIT_TIMEOUT
        {
            return None;
        }
        u64::try_from(counters.WorkingSetSize).ok()
    }
}

fn file_time(value: FILETIME) -> u128 {
    u128::from(u64::from(value.dwHighDateTime) << 32 | u64::from(value.dwLowDateTime))
}
