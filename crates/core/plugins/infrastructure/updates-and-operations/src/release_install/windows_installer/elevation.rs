use super::{ReleaseInstall, local_path, process::INSTALL_TIMEOUT_MS};
use crate::release_install::{
    invalid,
    records::{Record, read_record},
    write_atomic,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs, io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::null,
    thread,
    time::Duration,
};
use windows_sys::Wdk::System::SystemInformation::NtQuerySystemInformation;
use windows_sys::Win32::{
    Foundation::{
        ERROR_INVALID_PARAMETER, ERROR_REQUIRES_INTERACTIVE_WINDOWSTATION, FILETIME, HANDLE,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::{
        Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize},
        RemoteDesktop::ProcessIdToSessionId,
        SystemInformation::GetTickCount64,
        Threading::{
            GetExitCodeProcess, GetProcessId, GetProcessTimes, OpenProcess,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
        },
    },
    UI::{
        Shell::{
            SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
            ShellExecuteExW,
        },
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};

#[repr(C)]
struct SystemBootEnvironmentInformation {
    identifier: windows_sys::core::GUID,
    firmware_type: u32,
    flags: u64,
}

const HANDOFF_DELAY: Duration = Duration::from_secs(1);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Elevation {
    uptime_ms: u64,
    #[serde(default)]
    boot_identifier: String,
    process: Option<ProcessIdentity>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProcessIdentity {
    pid: u32,
    creation_time: u64,
}

pub(super) fn run(
    install: &ReleaseInstall,
    executable: &Path,
    destination: &OsStr,
) -> io::Result<()> {
    let mut session = 0;
    if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if session == 0 {
        return Err(io::Error::from_raw_os_error(
            ERROR_REQUIRES_INTERACTIVE_WINDOWSTATION as i32,
        ));
    }

    let _com = ComApartment::initialize()?;
    let program: Vec<_> = local_path(executable)?.encode_wide().chain([0]).collect();
    let directory: Vec<_> = local_path(&install.root)?
        .encode_wide()
        .chain([0])
        .collect();
    let verb: Vec<_> = "runas".encode_utf16().chain([0]).collect();
    let args: Vec<_> = "/S "
        .encode_utf16()
        .chain(destination.encode_wide())
        .chain([0])
        .collect();
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: verb.as_ptr(),
        lpFile: program.as_ptr(),
        lpParameters: args.as_ptr(),
        lpDirectory: directory.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };

    let mut elevation = Elevation {
        uptime_ms: unsafe { GetTickCount64() },
        boot_identifier: boot_session()?,
        process: None,
    };
    // Consent can outlive this launcher. Establish the recovery guard before asking the shell.
    let path = install.elevation_path();
    write_atomic(&path, &serde_json::to_vec(&elevation)?)?;
    // All UTF-16 buffers remain alive through the synchronous shell call.
    if unsafe { ShellExecuteExW(&mut launch) } == 0 {
        let error = io::Error::last_os_error();
        fs::remove_file(&path)?;
        return Err(error);
    }
    if launch.hProcess.is_null() {
        fs::remove_file(&path)?;
        return Err(io::Error::other(
            "Windows did not return an elevated installer process",
        ));
    }
    let process = unsafe { OwnedHandle::from_raw_handle(launch.hProcess) };
    let handle = process.as_raw_handle();
    let saved = ProcessIdentity::read(handle).and_then(|identity| {
        elevation.process = Some(identity);
        write_atomic(&path, &serde_json::to_vec(&elevation)?)
    });
    if let Err(error) = saved {
        // The original guard still applies if the process identity could not be persisted.
        install.log_launcher(
            "windows_installer_elevation_identity_unavailable",
            serde_json::json!({ "detail": error.to_string() }),
        );
    }

    match unsafe { WaitForSingleObject(handle, INSTALL_TIMEOUT_MS) } {
        WAIT_OBJECT_0 => {
            // NSIS can still be settling after handoff. Activation checks its installed build.
            thread::sleep(HANDOFF_DELAY);
            let mut exit_code = 0;
            if unsafe { GetExitCodeProcess(handle, &mut exit_code) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let cleanup = fs::remove_file(&path);
            if exit_code != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("elevated Windows installer failed with exit code {exit_code}"),
                ));
            }
            cleanup
        }
        WAIT_TIMEOUT => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "elevated Windows installer is still running",
        )),
        _ => Err(io::Error::last_os_error()),
    }
}

impl ReleaseInstall {
    fn elevation_path(&self) -> PathBuf {
        self.updates.join("windows-installer-elevation.json")
    }

    pub(in crate::release_install) fn windows_elevation_pending(&self) -> io::Result<bool> {
        match fs::symlink_metadata(self.elevation_path()) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(in crate::release_install) fn recover_windows_elevation(&self) -> io::Result<()> {
        let path = self.elevation_path();
        let elevation: Elevation = match read_record(&path)? {
            Record::Missing => return Ok(()),
            Record::Damaged => {
                return Err(invalid("Windows installer elevation record is damaged"));
            }
            Record::Valid(elevation) => elevation,
        };
        let restarted = if elevation.boot_identifier.is_empty() {
            (unsafe { GetTickCount64() }) < elevation.uptime_ms
        } else {
            elevation.boot_identifier != boot_session()?
        };
        if restarted {
            return fs::remove_file(path);
        }
        if let Some(process) = elevation.process
            && process.exited()?
        {
            thread::sleep(HANDOFF_DELAY);
            return fs::remove_file(path);
        }
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Windows installer elevation is pending; wait for the installer or restart Windows if the handoff was interrupted",
        ))
    }
}

fn boot_session() -> io::Result<String> {
    let mut information = SystemBootEnvironmentInformation {
        identifier: windows_sys::core::GUID::from_u128(0),
        firmware_type: 0,
        flags: 0,
    };
    let mut returned = 0;
    let status = unsafe {
        NtQuerySystemInformation(
            90,
            (&mut information as *mut SystemBootEnvironmentInformation).cast(),
            size_of::<SystemBootEnvironmentInformation>() as u32,
            &mut returned,
        )
    };
    if status < 0 {
        return Err(io::Error::other(format!(
            "could not read the Windows boot identifier ({status:#010x})"
        )));
    }
    let identifier = information.identifier;
    Ok(format!(
        "{:08x}-{:04x}-{:04x}-{}-{}",
        identifier.data1,
        identifier.data2,
        identifier.data3,
        identifier.data4[..2]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
        identifier.data4[2..]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
    ))
}

impl ProcessIdentity {
    fn read(process: HANDLE) -> io::Result<Self> {
        let pid = unsafe { GetProcessId(process) };
        if pid == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            pid,
            creation_time: process_creation_time(process)?,
        })
    }

    fn exited(&self) -> io::Result<bool> {
        if self.pid == 0 || self.creation_time == 0 {
            return Err(invalid(
                "Windows installer elevation process identity is invalid",
            ));
        }
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                self.pid,
            )
        };
        if handle.is_null() {
            return Ok(
                io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32)
            );
        }
        let process = unsafe { OwnedHandle::from_raw_handle(handle) };
        let raw = process.as_raw_handle();
        match unsafe { WaitForSingleObject(raw, 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => {
                Ok(process_creation_time(raw).is_ok_and(|time| time != self.creation_time))
            }
            _ => Ok(false),
        }
    }
}

fn process_creation_time(process: HANDLE) -> io::Result<u64> {
    let [mut creation, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    if unsafe { GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(u64::from(creation.dwHighDateTime) << 32 | u64::from(creation.dwLowDateTime))
}

struct ComApartment;

impl ComApartment {
    fn initialize() -> io::Result<Self> {
        let result = unsafe {
            CoInitializeEx(
                null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            )
        };
        if result < 0 {
            return Err(io::Error::other(format!(
                "could not initialize Windows shell COM ({result:#010x})"
            )));
        }
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // Each successful initialization, including S_FALSE, requires an uninitialization.
        unsafe { CoUninitialize() };
    }
}
