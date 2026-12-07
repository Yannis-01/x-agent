//! Recover from an exhausted inode pool without unlinking a public name.

use super::*;
use std::io;

pub(super) fn remove(
    parent: &ParentDir,
    name: &CStr,
    before: &fs::Stat,
    target: &FsTarget,
    allocation_error: io::Error,
) -> Result<(), FsError> {
    let display = target.display_path();
    let source = target.key().as_path().parent().ok_or_else(path_changed)?;
    let device = fs::fstat(&parent.dir)
        .map_err(|e| io_error("stat directory", display, e.into()))?
        .st_dev;
    // An ancestor must also exclude peer readers: moving the file up must
    // never grant access that the original directory would have denied.
    for directory in source.ancestors() {
        let handle = if directory == source {
            parent.dir.try_clone()
        } else {
            fs::open(
                directory,
                crate::file_system::path::DIRECTORY_FLAGS,
                fs::Mode::empty(),
            )
            .map(File::from)
            .map_err(io::Error::from)
        };
        let Ok(dir) = handle else { continue };
        let Ok(info) = fs::fstat(&dir) else { continue };
        if info.st_dev != device {
            break;
        }
        if info.st_uid != rustix::process::geteuid().as_raw()
            || info.st_mode & 0o322 != 0o300
            || (directory != source && info.st_mode & 0o077 != 0)
            || !mode_controls_access(&dir)
        {
            continue;
        }

        let captured = with_staging_name(|candidate| {
            let candidate = unix_cstring(candidate)?;
            if candidate.as_c_str() == name {
                return Err(Errno::EXIST.into());
            }
            rename_exclusive(&parent.dir, name, &dir, &candidate)?;
            Ok(candidate)
        });
        match captured {
            Ok(captured) => {
                let entry = CapturedEntry {
                    dir: &dir,
                    name: &captured,
                    path: directory.join(OsStr::from_bytes(captured.to_bytes())),
                };
                return entry.finish(parent, name, before, target);
            }
            Err(e) => match Errno::from_io_error(&e) {
                Some(Errno::NOENT) => return Err(path_changed()),
                Some(Errno::NOSYS | Errno::OPNOTSUPP | Errno::INVAL) => break,
                Some(
                    Errno::NOSPC
                    | Errno::DQUOT
                    | Errno::ACCESS
                    | Errno::PERM
                    | Errno::XDEV
                    | Errno::ROFS,
                ) => continue,
                _ => return Err(io_error("stage deletion", display, e)),
            },
        }
    }
    Err(io_error("stage deletion", display, allocation_error))
}

#[cfg(not(target_vendor = "apple"))]
fn mode_controls_access(_: &File) -> bool {
    true
}

#[cfg(target_vendor = "apple")]
fn mode_controls_access(dir: &File) -> bool {
    use std::{
        ffi::{c_int, c_void},
        os::fd::AsRawFd,
    };
    // Darwin extended ACLs can grant deletion independently of POSIX mode bits.
    const ACL_TYPE_EXTENDED: c_int = 0x100;
    unsafe extern "C" {
        fn acl_get_fd_np(fd: c_int, kind: c_int) -> *mut c_void;
        fn acl_free(acl: *mut c_void) -> c_int;
    }
    // SAFETY: dir is live for the call and the ACL type is defined by sys/acl.h.
    let acl = unsafe { acl_get_fd_np(dir.as_raw_fd(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        return matches!(
            Errno::from_io_error(&io::Error::last_os_error()),
            Some(Errno::NOENT | Errno::OPNOTSUPP)
        );
    }
    // SAFETY: a successful acl_get_fd_np transfers this ACL to the caller.
    unsafe { acl_free(acl) };
    false
}
