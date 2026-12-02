use std::ffi::{OsStr, OsString};

pub(super) enum ProcessState {
    Exited,
    Named(OsString),
    Unidentified,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn process_state(pid: u32) -> ProcessState {
    use rustix::{
        io::Errno,
        process::{Pid, test_kill_process},
    };

    let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return ProcessState::Unidentified;
    };
    match test_kill_process(pid) {
        Ok(()) => {
            image_name(pid.as_raw_pid()).map_or(ProcessState::Unidentified, ProcessState::Named)
        }
        Err(Errno::SRCH) => ProcessState::Exited,
        Err(_) => ProcessState::Unidentified,
    }
}

#[cfg(target_os = "linux")]
fn image_name(pid: i32) -> Option<OsString> {
    use std::{fs, os::unix::ffi::OsStrExt};

    let image = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let name = image.file_name()?.as_bytes();
    let name = name.strip_suffix(b" (deleted)").unwrap_or(name);
    Some(OsStr::from_bytes(name).to_owned())
}

#[cfg(target_os = "macos")]
fn image_name(pid: i32) -> Option<OsString> {
    use std::{ffi::CStr, os::unix::ffi::OsStrExt, path::Path};

    let mut buffer = [0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // libc writes at most the supplied number of bytes into this buffer.
    let length =
        unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    if length <= 0 {
        return None;
    }
    let image = OsStr::from_bytes(CStr::from_bytes_until_nul(&buffer).ok()?.to_bytes());
    Path::new(image).file_name().map(OsStr::to_owned)
}

#[cfg(windows)]
pub(super) fn process_state(pid: u32) -> ProcessState {
    use std::{
        io,
        os::windows::{
            ffi::OsStringExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        path::Path,
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_INVALID_PARAMETER, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
        },
    };

    // Only query the process and wait for its exit. The returned handle is owned by this call.
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        return match io::Error::last_os_error().raw_os_error() {
            Some(code) if code == ERROR_INVALID_PARAMETER as i32 => ProcessState::Exited,
            _ => ProcessState::Unidentified,
        };
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    match unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } {
        WAIT_OBJECT_0 => return ProcessState::Exited,
        WAIT_TIMEOUT => {}
        _ => return ProcessState::Unidentified,
    }
    let mut image = vec![0_u16; 32_768];
    let mut length = image.len() as u32;
    // The image buffer and its length remain live for the duration of the call.
    if unsafe {
        QueryFullProcessImageNameW(
            handle.as_raw_handle(),
            PROCESS_NAME_WIN32,
            image.as_mut_ptr(),
            &mut length,
        )
    } == 0
    {
        return ProcessState::Unidentified;
    }
    let image = OsString::from_wide(&image[..length as usize]);
    Path::new(&image)
        .file_name()
        .map_or(ProcessState::Unidentified, |name| {
            ProcessState::Named(name.to_owned())
        })
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(super) fn process_state(_: u32) -> ProcessState {
    ProcessState::Unidentified
}

#[cfg(not(windows))]
pub(super) fn same_name(actual: &OsStr, recorded: &str) -> bool {
    actual == OsStr::new(recorded)
}

#[cfg(windows)]
pub(super) fn same_name(actual: &OsStr, recorded: &str) -> bool {
    let actual = actual.to_string_lossy().to_ascii_lowercase();
    let recorded = recorded.to_ascii_lowercase();
    actual.strip_suffix(".exe").unwrap_or(&actual)
        == recorded.strip_suffix(".exe").unwrap_or(&recorded)
}
