//! Native process-tree fixtures shared by provider and lifecycle suites.
use std::{path::PathBuf, time::Duration};

pub fn orphan_parent_fixture() {
    let Some(ready) = std::env::var_os("CODEAGENT_ORPHAN_READY") else {
        return;
    };
    let count = std::env::var("CODEAGENT_ORPHAN_COUNT")
        .ok()
        .map(|value| value.parse::<usize>().unwrap())
        .unwrap_or(1);
    for index in 0..count {
        let ready = if count == 1 {
            PathBuf::from(&ready)
        } else {
            PathBuf::from(&ready).join(index.to_string())
        };
        #[cfg(windows)]
        if std::env::var_os("CODEAGENT_RESTRICTED_AT_CREATION").is_some() {
            spawn_restricted_descendant(&ready);
            continue;
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "orphan_descendant_fixture", "--nocapture"])
            .env("CODEAGENT_ORPHAN_PARENT", std::process::id().to_string())
            .env("CODEAGENT_ORPHAN_READY", ready)
            .spawn()
            .unwrap();
        drop(child);
    }
}

pub fn orphan_descendant_fixture() {
    let Some(parent) = std::env::var_os("CODEAGENT_ORPHAN_PARENT") else {
        return;
    };
    let parent: u32 = parent.to_string_lossy().parse().unwrap();
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
        };
        // SAFETY: this fixture only observes its own known parent and closes
        // the handle once. A null handle means the parent already exited.
        unsafe {
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, parent);
            if !handle.is_null() {
                assert_eq!(WaitForSingleObject(handle, 3000), 0);
                CloseHandle(handle);
            }
        }
    }
    #[cfg(unix)]
    {
        // SAFETY: signal zero only observes the known fixture parent.
        while unsafe { libc::kill(parent as libc::pid_t, 0) } == 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    #[cfg(windows)]
    if let Some(identity) = std::env::var_os("CODEAGENT_RESTRICTED_IDENTITY") {
        if std::env::var_os("CODEAGENT_RESTRICTED_AT_CREATION").is_some() {
            let release = PathBuf::from(std::env::var_os("CODEAGENT_RESTRICTED_RELEASE").unwrap());
            let started = std::time::Instant::now();
            while !release.exists() {
                assert!(started.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(5));
            }
        } else {
            use windows_sys::Win32::{
                Security::{
                    ACL, ACL_REVISION, DACL_SECURITY_INFORMATION, InitializeAcl,
                    InitializeSecurityDescriptor, SECURITY_DESCRIPTOR, SetKernelObjectSecurity,
                    SetSecurityDescriptorDacl,
                },
                System::Threading::GetCurrentProcess,
            };
            let identity = PathBuf::from(identity);
            let staging = identity.with_extension("pending");
            std::fs::write(&staging, std::process::id().to_string()).unwrap();
            std::fs::rename(staging, identity).unwrap();
            let release = PathBuf::from(std::env::var_os("CODEAGENT_RESTRICTED_RELEASE").unwrap());
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !release.exists() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "observer did not retain process identity"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            let mut security = SECURITY_DESCRIPTOR::default();
            let mut acl = ACL::default();
            // SAFETY: alter only this isolated fixture process's own DACL. An empty
            // ACL denies later OpenProcess calls, while pre-existing observer and
            // provider job handles retain the rights needed for observation/kill.
            unsafe {
                assert_ne!(
                    InitializeAcl(&mut acl, size_of::<ACL>() as u32, ACL_REVISION),
                    0
                );
                let descriptor = (&mut security as *mut SECURITY_DESCRIPTOR).cast();
                assert_ne!(InitializeSecurityDescriptor(descriptor, 1), 0);
                assert_ne!(SetSecurityDescriptorDacl(descriptor, 1, &acl, 0), 0);
                assert_ne!(
                    SetKernelObjectSecurity(
                        GetCurrentProcess(),
                        DACL_SECURITY_INFORMATION,
                        descriptor
                    ),
                    0
                );
            }
        }
    }
    std::fs::write(
        std::env::var_os("CODEAGENT_ORPHAN_READY").unwrap(),
        std::process::id().to_string(),
    )
    .unwrap();
    std::thread::sleep(Duration::from_secs(3));
    std::fs::write(
        std::env::var_os("CODEAGENT_ORPHAN_MARKER").unwrap(),
        b"leaked",
    )
    .unwrap();
}

/// Create the isolated fixture with denied OpenProcess rights from its first
/// instruction. Only its creator's returned HANDLE is copied to the observer.
#[cfg(windows)]
fn spawn_restricted_descendant(ready: &std::path::Path) {
    use std::{
        ffi::OsString,
        os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
    };
    use windows_sys::Win32::{
        Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle},
        Security::{
            ACL, ACL_REVISION, InitializeAcl, InitializeSecurityDescriptor, SECURITY_ATTRIBUTES,
            SECURITY_DESCRIPTOR, SetSecurityDescriptorDacl,
        },
        System::Threading::{
            CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, GetCurrentProcess,
            OpenProcess, PROCESS_DUP_HANDLE, PROCESS_INFORMATION, PROCESS_SYNCHRONIZE,
            STARTF_USESTDHANDLES, STARTUPINFOW,
        },
    };
    let mut security = SECURITY_DESCRIPTOR::default();
    let mut acl = ACL::default();
    let mut info = PROCESS_INFORMATION::default();
    let executable = std::env::current_exe().unwrap();
    let application: Vec<u16> = executable
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut command: Vec<u16> = OsString::from(format!(
        "\"{}\" --exact orphan_descendant_fixture --nocapture",
        executable.display()
    ))
    .encode_wide()
    .chain(Some(0))
    .collect();
    let mut env: Vec<_> = std::env::vars_os()
        .filter(|(key, _)| key != "CODEAGENT_ORPHAN_PARENT" && key != "CODEAGENT_ORPHAN_READY")
        .collect();
    env.push((
        "CODEAGENT_ORPHAN_PARENT".into(),
        std::process::id().to_string().into(),
    ));
    env.push((
        "CODEAGENT_ORPHAN_READY".into(),
        ready.as_os_str().to_owned(),
    ));
    env.sort_by_key(|(key, _)| key.to_string_lossy().to_uppercase());
    let mut environment = Vec::new();
    for (key, value) in env {
        environment.extend(key.encode_wide());
        environment.push('=' as u16);
        environment.extend(value.encode_wide());
        environment.push(0);
    }
    environment.push(0);
    let null = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("NUL")
        .unwrap();
    let mut null_raw = std::ptr::null_mut();
    // SAFETY: clone only this fixture's NUL handle for native stdio inheritance.
    unsafe {
        assert_ne!(
            DuplicateHandle(
                GetCurrentProcess(),
                null.as_raw_handle(),
                GetCurrentProcess(),
                &mut null_raw,
                0,
                1,
                DUPLICATE_SAME_ACCESS
            ),
            0
        );
    }
    let null = unsafe { OwnedHandle::from_raw_handle(null_raw) };
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESTDHANDLES,
        hStdInput: null.as_raw_handle(),
        hStdOutput: null.as_raw_handle(),
        hStdError: null.as_raw_handle(),
        ..Default::default()
    };
    // SAFETY: this descriptor affects only the newly-created fixture process.
    // The provider, OS configuration and user processes are never modified.
    unsafe {
        assert_ne!(
            InitializeAcl(&mut acl, size_of::<ACL>() as u32, ACL_REVISION),
            0
        );
        let descriptor = (&mut security as *mut SECURITY_DESCRIPTOR).cast();
        assert_ne!(InitializeSecurityDescriptor(descriptor, 1), 0);
        assert_ne!(SetSecurityDescriptorDacl(descriptor, 1, &acl, 0), 0);
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        assert_ne!(
            CreateProcessW(
                application.as_ptr(),
                command.as_mut_ptr(),
                &attributes,
                std::ptr::null(),
                1,
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                environment.as_ptr().cast(),
                std::ptr::null(),
                &startup,
                &mut info
            ),
            0,
            "{}",
            std::io::Error::last_os_error()
        );
    }
    let process = unsafe { OwnedHandle::from_raw_handle(info.hProcess) };
    let _thread = unsafe { OwnedHandle::from_raw_handle(info.hThread) };
    let observer_pid: u32 = std::env::var("CODEAGENT_RESTRICTED_OBSERVER")
        .unwrap()
        .parse()
        .unwrap();
    let observer_raw = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, observer_pid) };
    assert!(!observer_raw.is_null());
    let observer = unsafe { OwnedHandle::from_raw_handle(observer_raw) };
    let mut remote = std::ptr::null_mut();
    // SAFETY: copy the creation HANDLE into the requesting test observer. Its
    // native rights stay valid despite denying every later OpenProcess call.
    unsafe {
        assert_ne!(
            DuplicateHandle(
                GetCurrentProcess(),
                process.as_raw_handle(),
                observer.as_raw_handle(),
                &mut remote,
                PROCESS_SYNCHRONIZE,
                0,
                0
            ),
            0
        );
    }
    let identity = PathBuf::from(std::env::var_os("CODEAGENT_RESTRICTED_IDENTITY").unwrap());
    let staging = identity.with_extension("pending");
    std::fs::write(
        &staging,
        format!("{} {}", info.dwProcessId, remote as usize),
    )
    .unwrap();
    std::fs::rename(staging, identity).unwrap();
}

#[cfg(windows)]
pub fn restricted_observer(path: &std::path::Path) -> (u32, std::os::windows::io::OwnedHandle) {
    use std::os::windows::io::FromRawHandle;
    let identity = std::fs::read_to_string(path).unwrap();
    let mut fields = identity.split_whitespace();
    let pid = fields.next().unwrap().parse().unwrap();
    let handle: usize = fields.next().unwrap().parse().unwrap();
    assert!(fields.next().is_none());
    // SAFETY: the isolated parent copied this HANDLE into this exact observer;
    // consuming its handshake gives it one owner, closed once after observation.
    (pid, unsafe {
        std::os::windows::io::OwnedHandle::from_raw_handle(handle as *mut _)
    })
}
