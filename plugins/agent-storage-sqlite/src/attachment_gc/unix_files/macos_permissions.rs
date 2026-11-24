//! Darwin 的扩展 ACL 可独立于权限模式授予目录权限，存在未知授权时保留文件。

use std::{
    ffi::{c_int, c_void},
    io,
    os::fd::{AsRawFd, BorrowedFd},
};

const ACL_TYPE_EXTENDED: c_int = 0x0000_0100;
const ACL_FIRST_ENTRY: c_int = 0;
// Darwin errno.h: 扩展属性不存在。
const ENOATTR: i32 = 93;

unsafe extern "C" {
    fn acl_get_fd_np(fd: c_int, acl_type: c_int) -> *mut c_void;
    fn acl_get_entry(acl: *mut c_void, entry_id: c_int, entry: *mut *mut c_void) -> c_int;
    fn acl_free(acl: *mut c_void) -> c_int;
}

pub(super) fn require_no_extended_acl(fd: BorrowedFd<'_>) -> io::Result<()> {
    // 借用描述符持续有效。系统返回的 ACL 对象由 acl_free 释放。
    let acl = unsafe { acl_get_fd_np(fd.as_raw_fd(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(ENOATTR) {
            Ok(())
        } else {
            Err(error)
        };
    }
    let mut entry = std::ptr::null_mut();
    let result = unsafe { acl_get_entry(acl, ACL_FIRST_ENTRY, &mut entry) };
    let error = io::Error::last_os_error();
    unsafe { acl_free(acl) };
    if (result >= 0 && entry.is_null()) || (result < 0 && error.kind() == io::ErrorKind::NotFound) {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "attachment has an extended ACL",
    ))
}
