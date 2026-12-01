//! Preserve the original DACL before writing any sensitive bytes, then use
//! Windows replacement semantics to retain the destination file's metadata.
use std::{ffi::c_void, io, os::windows::ffi::OsStrExt, path::Path, ptr};
fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}
#[link(name = "advapi32")]
unsafe extern "system" {
    fn GetNamedSecurityInfoW(
        name: *const u16,
        kind: i32,
        flags: u32,
        owner: *mut *mut c_void,
        group: *mut *mut c_void,
        dacl: *mut *mut c_void,
        sacl: *mut *mut c_void,
        descriptor: *mut *mut c_void,
    ) -> u32;
    fn SetNamedSecurityInfoW(
        name: *mut u16,
        kind: i32,
        flags: u32,
        owner: *mut c_void,
        group: *mut c_void,
        dacl: *mut c_void,
        sacl: *mut c_void,
    ) -> u32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
    fn ReplaceFileW(
        replaced: *const u16,
        replacement: *const u16,
        backup: *const u16,
        flags: u32,
        exclude: *mut c_void,
        reserved: *mut c_void,
    ) -> i32;
}
pub(super) fn copy_permissions(source: &Path, target: &Path) -> io::Result<()> {
    let mut dacl = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    // SAFETY: all UTF-16 buffers are NUL-terminated, output pointers live until
    // LocalFree and the returned descriptor owns the DACL referenced below.
    unsafe {
        let result = GetNamedSecurityInfoW(
            wide(source).as_ptr(),
            1,
            4,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut descriptor,
        );
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result as i32));
        }
        let result = SetNamedSecurityInfoW(
            wide(target).as_mut_ptr(),
            1,
            4 | 0x8000_0000,
            ptr::null_mut(),
            ptr::null_mut(),
            dacl,
            ptr::null_mut(),
        );
        LocalFree(descriptor);
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result as i32));
        }
    }
    Ok(())
}
pub(super) fn replace(source: &Path, target: &Path) -> io::Result<()> {
    if !target.exists() {
        return std::fs::rename(source, target);
    }
    // SAFETY: valid NUL-terminated paths, optional arguments are null. Do not
    // ignore ACL merge errors: failing leaves the original destination intact.
    if unsafe {
        ReplaceFileW(
            wide(target).as_ptr(),
            wide(source).as_ptr(),
            ptr::null(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
