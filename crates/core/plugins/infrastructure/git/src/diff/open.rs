//! Open a regular leaf without following links or reopening a checked path.
use std::{fs::File, io, path::Path};

#[cfg(unix)]
pub(super) fn regular(root: &Path, path: &Path) -> io::Result<Option<File>> {
    use rustix::fs::{Mode, OFlags, open, openat};
    use rustix::io::Errno;
    use std::os::unix::fs::MetadataExt;

    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let mut dir = open(root, flags | OFlags::DIRECTORY, Mode::empty())?;
    let mut parts = path.iter().peekable();
    while let Some(part) = parts.next() {
        let leaf = parts.peek().is_none();
        let flags = if leaf {
            flags
        } else {
            flags | OFlags::DIRECTORY
        };
        let fd = match openat(&dir, part, flags, Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::LOOP | Errno::NOTDIR) => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        if leaf {
            let file = File::from(fd);
            let meta = file.metadata()?;
            return Ok((meta.is_file() && meta.nlink() == 1).then_some(file));
        }
        dir = fd;
    }
    Ok(None)
}

#[cfg(windows)]
pub(super) fn regular(root: &Path, path: &Path) -> io::Result<Option<File>> {
    use std::os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_TYPE_DISK, GetFileInformationByHandle, GetFileType, GetFinalPathNameByHandleW,
    };

    let mut expected = root.canonicalize()?;
    if crate::exec::strip_verbatim_prefix(expected.clone()) != root {
        return Ok(None);
    }
    for component in path {
        expected.push(component);
        let meta = expected.symlink_metadata()?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Ok(None);
        }
    }
    let file = File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&expected)?;
    let handle = file.as_raw_handle();
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns the handle throughout these synchronous queries and
    // the output structures and UTF-16 buffer outlive each call.
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.nNumberOfLinks != 1
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || unsafe { GetFileType(handle) } != FILE_TYPE_DISK
        || !file.metadata()?.is_file()
    {
        return Ok(None);
    }
    let mut resolved = vec![0u16; 32768];
    // SAFETY: resolved holds the advertised number of WCHARs, and file is live.
    let len = unsafe {
        GetFinalPathNameByHandleW(handle, resolved.as_mut_ptr(), resolved.len() as u32, 0)
    } as usize;
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    // Rust Path equality normalizes the slash direction in a Git path.
    if len >= resolved.len()
        || Path::new(&std::ffi::OsString::from_wide(&resolved[..len])) != expected
    {
        return Ok(None);
    }
    Ok(Some(file))
}

#[cfg(not(any(windows, unix)))]
pub(super) fn regular(_root: &Path, _path: &Path) -> io::Result<Option<File>> {
    Err(io::ErrorKind::Unsupported.into())
}
