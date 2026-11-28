//! Windows 夹具的进程资源测量。源码只编入测试。

use serde::Serialize;
use std::{
    ffi::OsString,
    io,
    mem::size_of,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_NO_MORE_FILES, FILETIME, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::{
            GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
        },
    },
};

#[derive(Clone, Copy, Serialize)]
struct Unavailable {
    reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    win32_error: Option<i32>,
}

impl Unavailable {
    fn reason(reason: &'static str) -> Self {
        Self {
            reason,
            win32_error: None,
        }
    }

    fn system(reason: &'static str, error: &io::Error) -> Self {
        Self {
            reason,
            win32_error: error.raw_os_error(),
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Reading<T> {
    Measured {
        value: T,
    },
    Unavailable {
        #[serde(flatten)]
        cause: Unavailable,
    },
}

impl<T> Reading<T> {
    fn from_result(result: Result<T, Unavailable>) -> Self {
        match result {
            Ok(value) => Self::Measured { value },
            Err(cause) => Self::Unavailable { cause },
        }
    }
}

#[derive(Serialize)]
struct Cpu {
    user_100ns: u64,
    kernel_100ns: u64,
}

#[derive(Serialize)]
struct Rss {
    working_set_bytes: usize,
    peak_working_set_bytes: usize,
}

struct VerifiedProcess {
    pid: u32,
    handle: OwnedHandle,
}

pub(super) struct ObservedWorker {
    role: &'static str,
    process: Result<VerifiedProcess, Unavailable>,
}

#[derive(Serialize)]
struct ProcessSample {
    role: &'static str,
    pid: Option<u32>,
    active: Reading<bool>,
    cpu: Reading<Cpu>,
    rss: Reading<Rss>,
}

#[derive(Serialize)]
pub(super) struct ResourcePhase {
    phase: &'static str,
    active_count: Reading<usize>,
    processes: Vec<ProcessSample>,
}

impl ResourcePhase {
    pub(super) fn capture(phase: &'static str, workers: &[&ObservedWorker]) -> Self {
        let processes: Vec<_> = workers.iter().map(|worker| worker.sample()).collect();
        let count = processes
            .iter()
            .try_fold(0, |count, process| match process.active {
                Reading::Measured { value } => Ok(count + usize::from(value)),
                Reading::Unavailable { cause } => Err(cause),
            });
        Self {
            phase,
            active_count: Reading::from_result(count),
            processes,
        }
    }
}

impl ObservedWorker {
    pub(super) fn discover(role: &'static str, expected_executable: &Path) -> Self {
        Self {
            role,
            process: find_process(expected_executable),
        }
    }

    fn sample(&self) -> ProcessSample {
        let process = self.process.as_ref().map_err(|cause| *cause);
        let active = process.and_then(VerifiedProcess::active);
        let rss = active.and_then(|active| {
            if !active {
                return Err(Unavailable::reason("process_exited"));
            }
            let process = process?;
            let rss = process.rss()?;
            process
                .active()?
                .then_some(rss)
                .ok_or_else(|| Unavailable::reason("process_exited"))
        });
        ProcessSample {
            role: self.role,
            pid: process.ok().map(|process| process.pid),
            active: Reading::from_result(active),
            cpu: Reading::from_result(process.and_then(VerifiedProcess::cpu)),
            rss: Reading::from_result(rss),
        }
    }
}

fn find_process(expected: &Path) -> Result<VerifiedProcess, Unavailable> {
    let expected = expected
        .canonicalize()
        .map_err(|error| Unavailable::system("fixture_image_unavailable", &error))?;
    let mut found = None;
    let mut query_error = None;
    for pid in child_worker_pids()? {
        let matching = open_matching_image(pid, &expected);
        match matching {
            Ok(Some(process)) if found.is_none() => found = Some(process),
            Ok(Some(_)) => return Err(Unavailable::reason("worker_identity_ambiguous")),
            Ok(None) => {}
            Err(error) => query_error = Some(error),
        }
    }
    let process = found.ok_or_else(|| {
        query_error.unwrap_or_else(|| Unavailable::reason("owned_worker_process_not_found"))
    })?;
    // 打开句柄后再次核对父 PID。此后采样始终使用同一内核对象，避免 PID 回收后串进程。
    if !child_worker_pids()?.contains(&process.pid) {
        return Err(Unavailable::reason("worker_identity_changed"));
    }
    Ok(process)
}

fn child_worker_pids() -> Result<Vec<u32>, Unavailable> {
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(Unavailable::system(
            "process_snapshot_failed",
            &io::Error::last_os_error(),
        ));
    }
    // 快照只用于名称、PID 和父 PID。其他进程的内存及 CPU 不被读取。
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut next = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
    let mut owned = Vec::new();
    while next != 0 {
        if entry.th32ParentProcessID == std::process::id() {
            let end = entry
                .szExeFile
                .iter()
                .position(|&ch| ch == 0)
                .unwrap_or(entry.szExeFile.len());
            if String::from_utf16_lossy(&entry.szExeFile[..end]).eq_ignore_ascii_case("worker.exe")
            {
                owned.push(entry.th32ProcessID);
            }
        }
        next = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(Unavailable::system("process_snapshot_read_failed", &error));
    }
    Ok(owned)
}

fn open_matching_image(pid: u32, expected: &Path) -> Result<Option<VerifiedProcess>, Unavailable> {
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if raw.is_null() {
        return Err(Unavailable::system(
            "child_query_handle_failed",
            &io::Error::last_os_error(),
        ));
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut image = vec![0_u16; 32_768];
    let mut length = image.len() as u32;
    if unsafe {
        QueryFullProcessImageNameW(
            handle.as_raw_handle(),
            PROCESS_NAME_WIN32,
            image.as_mut_ptr(),
            &mut length,
        )
    } == 0
    {
        return Err(Unavailable::system(
            "child_image_query_failed",
            &io::Error::last_os_error(),
        ));
    }
    let image = PathBuf::from(OsString::from_wide(&image[..length as usize]));
    let image = image
        .canonicalize()
        .map_err(|error| Unavailable::system("child_image_path_unavailable", &error))?;
    Ok((image == expected).then_some(VerifiedProcess { pid, handle }))
}

impl VerifiedProcess {
    fn active(&self) -> Result<bool, Unavailable> {
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) } {
            WAIT_TIMEOUT => Ok(true),
            WAIT_OBJECT_0 => Ok(false),
            _ => Err(Unavailable::system(
                "child_liveness_query_failed",
                &io::Error::last_os_error(),
            )),
        }
    }

    fn cpu(&self) -> Result<Cpu, Unavailable> {
        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        if unsafe {
            GetProcessTimes(
                self.handle.as_raw_handle(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        } == 0
        {
            return Err(Unavailable::system(
                "child_cpu_query_failed",
                &io::Error::last_os_error(),
            ));
        }
        let ticks =
            |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        Ok(Cpu {
            user_100ns: ticks(user),
            kernel_100ns: ticks(kernel),
        })
    }

    fn rss(&self) -> Result<Rss, Unavailable> {
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        let size = counters.cb;
        if unsafe { K32GetProcessMemoryInfo(self.handle.as_raw_handle(), &mut counters, size) } == 0
        {
            return Err(Unavailable::system(
                "child_working_set_query_failed",
                &io::Error::last_os_error(),
            ));
        }
        Ok(Rss {
            working_set_bytes: counters.WorkingSetSize,
            peak_working_set_bytes: counters.PeakWorkingSetSize,
        })
    }
}

#[cfg(test)]
#[tokio::test]
async fn process_metrics_require_the_exact_signed_worker_image_and_preserve_exit_cpu() {
    use super::*;

    let data = tempfile::tempdir().unwrap();
    let (digest, trust) = install(data.path(), "1.0.0");
    let profile = Profile::default();
    let (service, _) = rollover::open_worker(data.path(), &profile, &digest, trust).await;
    let staging = rollover::staging_paths(&data.path().join("worker-runtime"));
    assert_eq!(staging.len(), 1);
    let unrelated = data.path().join("worker.exe");
    std::fs::write(&unrelated, b"").unwrap();
    let rejected = ObservedWorker::discover("unrelated", &unrelated);
    let evidence = serde_json::to_value(rejected.sample()).unwrap();
    assert_eq!(evidence["pid"], Value::Null);
    assert_eq!(evidence["cpu"]["status"], "unavailable");
    assert!(evidence["cpu"]["reason"].as_str().is_some());

    let worker = ObservedWorker::discover("old", &staging[0].join("worker.exe"));
    let live = serde_json::to_value(worker.sample()).unwrap();
    assert!(live["pid"].as_u64().is_some(), "{live}");
    assert_eq!(live["active"]["value"], true, "{live}");
    assert!(
        live["cpu"]["value"]["user_100ns"].as_u64().is_some(),
        "{live}"
    );
    assert!(
        live["rss"]["value"]["working_set_bytes"]
            .as_u64()
            .is_some_and(|bytes| bytes > 0),
        "{live}"
    );

    service.serve_until(async {}).await.unwrap();
    let exited = serde_json::to_value(worker.sample()).unwrap();
    assert_eq!(exited["pid"], live["pid"]);
    assert_eq!(exited["active"]["value"], false, "{exited}");
    assert!(
        exited["cpu"]["value"]["user_100ns"].as_u64()
            >= live["cpu"]["value"]["user_100ns"].as_u64(),
        "{exited}"
    );
    assert_eq!(exited["rss"]["reason"], "process_exited");
}
