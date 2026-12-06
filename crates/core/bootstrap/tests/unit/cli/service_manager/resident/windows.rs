use super::*;
use std::{ffi::OsString, os::windows::ffi::OsStringExt};
use windows_sys::Win32::{Foundation::LocalFree, UI::Shell::CommandLineToArgvW};

#[test]
fn native_resident_arguments_round_trip_spaces_unicode_quotes_and_trailing_slashes() {
    let binary = OsStr::new(r"C:\Program Files\CodeAgent\codeagent.exe");
    for directory in [r"C:\用户\my workspace\", r#"C:\data\a"b\"#] {
        let command = command_line(binary, OsStr::new(directory)).unwrap();
        let mut count = 0;
        // SAFETY: command is terminated and stays alive until parsing completes.
        let arguments = unsafe { CommandLineToArgvW(command.as_ptr(), &mut count) };
        assert!(!arguments.is_null());
        let parsed: Vec<_> = unsafe { std::slice::from_raw_parts(arguments, count as usize) }
            .iter()
            .map(|argument| {
                let mut length = 0;
                // SAFETY: CommandLineToArgvW returned terminated UTF-16 strings.
                while unsafe { *argument.add(length) } != 0 {
                    length += 1;
                }
                OsString::from_wide(unsafe { std::slice::from_raw_parts(*argument, length) })
            })
            .collect();
        // SAFETY: the entire argv block uses one LocalAlloc allocation.
        unsafe {
            LocalFree(arguments.cast());
        }
        assert_eq!(
            parsed,
            [
                binary,
                OsStr::new("resident-run"),
                OsStr::new("--data-dir"),
                OsStr::new(directory),
                OsStr::new("--bind"),
                OsStr::new("127.0.0.1:0")
            ]
        );
    }
}

#[test]
fn native_resident_arguments_reject_embedded_nul() {
    let invalid = OsString::from_wide(&[65, 0, 66]);
    assert_eq!(
        command_line(OsStr::new("core.exe"), &invalid)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
}
