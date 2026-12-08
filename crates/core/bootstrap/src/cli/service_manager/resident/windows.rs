//! Resident hosts must not retain client pipes or other inheritable handles.
use std::{
    ffi::OsStr,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    path::Path,
    process::ExitStatus,
    ptr,
};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
        CREATE_UNICODE_ENVIRONMENT, CreateProcessW, GetExitCodeProcess, PROCESS_INFORMATION,
        STARTUPINFOW, WaitForSingleObject,
    },
};

pub(super) struct Child(OwnedHandle);

impl Child {
    pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        // SAFETY: the owned process handle remains valid for both calls.
        match unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                if unsafe { GetExitCodeProcess(self.0.as_raw_handle(), &mut code) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Some(ExitStatus::from_raw(code)))
            }
            _ => Err(io::Error::last_os_error()),
        }
    }
}

pub(super) fn spawn(directory: &Path, address: std::net::SocketAddr) -> io::Result<Child> {
    let executable = std::env::current_exe()?;
    let application = terminated(executable.as_os_str())?;
    let current_directory = terminated(directory.as_os_str())?;
    let mut command = command_line_for(executable.as_os_str(), directory.as_os_str(), address)?;
    let mut startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // No inherited handles: a resident must not keep a caller's discovery pipe
    // open after the short-lived broker exits. Keep breakaway mandatory.
    // SAFETY: UTF-16 buffers are terminated, command is writable, and the native
    // structures outlive the call. Null environment inherits the parent's values.
    let created = unsafe {
        CreateProcessW(
            application.as_ptr(),
            command.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            CREATE_BREAKAWAY_FROM_JOB
                | CREATE_NEW_PROCESS_GROUP
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT,
            ptr::null(),
            current_directory.as_ptr(),
            &mut startup,
            &mut info,
        )
    };
    if created == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful CreateProcessW transfers both newly created handles.
    let process = unsafe { OwnedHandle::from_raw_handle(info.hProcess) };
    drop(unsafe { OwnedHandle::from_raw_handle(info.hThread) });
    Ok(Child(process))
}

fn terminated(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut value: Vec<_> = value.encode_wide().collect();
    if value.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in resident launch argument",
        ));
    }
    value.push(0);
    Ok(value)
}

fn quoted(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut result = vec![b'"' as u16];
    let mut slashes = 0;
    for unit in terminated(value)?.into_iter().take_while(|unit| *unit != 0) {
        if unit == b'\\' as u16 {
            slashes += 1;
            continue;
        }
        let count = if unit == b'"' as u16 {
            slashes * 2 + 1
        } else {
            slashes
        };
        result.extend(std::iter::repeat_n(b'\\' as u16, count));
        result.push(unit);
        slashes = 0;
    }
    result.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
    result.push(b'"' as u16);
    Ok(result)
}

#[cfg(test)]
fn command_line(executable: &OsStr, directory: &OsStr) -> io::Result<Vec<u16>> {
    command_line_for(
        executable,
        directory,
        "127.0.0.1:0".parse().expect("loopback address"),
    )
}

fn command_line_for(
    executable: &OsStr,
    directory: &OsStr,
    address: std::net::SocketAddr,
) -> io::Result<Vec<u16>> {
    let mut command = quoted(executable)?;
    command.extend(" resident-run --data-dir ".encode_utf16());
    command.extend(quoted(directory)?);
    command.extend(format!(" --bind {address}").encode_utf16());
    command.push(0);
    Ok(command)
}

#[cfg(test)]
#[path = "../../../../tests/unit/cli/service_manager/resident/windows.rs"]
mod tests;
