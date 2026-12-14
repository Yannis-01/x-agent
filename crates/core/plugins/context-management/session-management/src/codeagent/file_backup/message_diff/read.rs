//! 从会话目录或备份目录读取普通文件。拒绝越界路径和链接，读取时不重新按路径打开文件。

use std::fs::File;
use std::io;
use std::path::{Component, Path};

/// 只接受普通文件路径。工作树迁移前的历史可能仍指向原仓库。
pub(super) fn relative<'a>(path: &'a Path, root: &Path) -> Option<&'a Path> {
    // Windows canonicalize 会添加逐字路径前缀，工具输入规范化时则会去除。
    #[cfg(windows)]
    let (path, root) = (disk_path(path), disk_path(root));
    let relative = if path.is_absolute() {
        path.strip_prefix(root).ok()?
    } else {
        path
    };
    let mut in_codeagent = false;
    for part in relative.components() {
        let Component::Normal(name) = part else {
            return None;
        };
        let name = name.to_str()?;
        if name.eq_ignore_ascii_case(".git")
            || (in_codeagent && name.eq_ignore_ascii_case("worktrees"))
            || name.contains(['\0', '\n', '\r', '\t'])
            || (cfg!(windows) && (name.contains(':') || name.ends_with([' ', '.'])))
        {
            return None;
        }
        in_codeagent = name.eq_ignore_ascii_case(".codeagent");
    }
    relative.file_name()?;
    Some(relative)
}

#[cfg(windows)]
fn disk_path(path: &Path) -> &Path {
    path.to_str()
        .and_then(|value| value.strip_prefix(r"\\?\"))
        .filter(|value| value.as_bytes().get(1) == Some(&b':'))
        .map(Path::new)
        .unwrap_or(path)
}

/// None 表示不允许读取。NotFound 由调用方区分为文件已删除或备份缺失。
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn open(root: &Path, relative: &Path) -> io::Result<Option<File>> {
    use rustix::fs::{Mode, OFlags, open as open_dir, openat};
    use rustix::io::Errno;
    use std::os::unix::fs::MetadataExt;

    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let mut dir = open_dir(root, flags | OFlags::DIRECTORY, Mode::empty())?;
    let mut parts = relative.iter().peekable();
    while let Some(name) = parts.next() {
        let leaf = parts.peek().is_none();
        let options = if leaf {
            flags
        } else {
            flags | OFlags::DIRECTORY
        };
        let handle = match openat(&dir, name, options, Mode::empty()) {
            Ok(handle) => handle,
            Err(Errno::LOOP | Errno::NOTDIR) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if leaf {
            let file = File::from(handle);
            let meta = file.metadata()?;
            return Ok((meta.is_file() && meta.nlink() == 1).then_some(file));
        }
        dir = handle;
    }
    Ok(None)
}

#[cfg(windows)]
pub(super) fn open(root: &Path, relative: &Path) -> io::Result<Option<File>> {
    use std::os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_TYPE_DISK, GetFileInformationByHandle, GetFileType, GetFinalPathNameByHandleW,
    };

    let mut path = root.to_path_buf();
    if path.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Ok(None);
    }
    for part in relative {
        path.push(part);
        if path.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Ok(None);
        }
    }
    let expected = root.canonicalize()?.join(relative);
    let file = File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&expected)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let handle = file.as_raw_handle();
    // 查询同一个已打开的句柄，避免先做路径校验再打开时目录被换成联接点。
    // File 持有句柄，缓冲区在相应系统调用返回前有效。
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { GetFileType(handle) } != FILE_TYPE_DISK
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || info.nNumberOfLinks != 1
        || !file.metadata()?.is_file()
    {
        return Ok(None);
    }
    let mut path = vec![0u16; 32_768];
    // GetFinalPathNameByHandleW 的缺省标志与 canonicalize 采用相同的规范 DOS 路径。
    let len = unsafe { GetFinalPathNameByHandleW(handle, path.as_mut_ptr(), path.len() as u32, 0) }
        as usize;
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    if len >= path.len() || std::ffi::OsString::from_wide(&path[..len]) != expected.as_os_str() {
        return Ok(None);
    }
    Ok(Some(file))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(super) fn open(_root: &Path, _relative: &Path) -> io::Result<Option<File>> {
    Err(io::ErrorKind::Unsupported.into())
}
