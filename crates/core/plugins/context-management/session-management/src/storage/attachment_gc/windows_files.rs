//! Windows 托管附件目录及句柄相对的文件操作。

mod acl;
mod artifacts;
mod rename;
#[cfg(test)]
#[path = "../../../tests/unit/storage/attachment_gc/windows_files/tests.rs"]
mod tests;

use super::{check_running, is_file_digest};
use sha2::{Digest, Sha256};
use std::{
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io::{self, Read},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr,
};
use windows_sys::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT,
            FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
        },
    },
    Win32::{
        Foundation::{
            OBJ_DONT_REPARSE, RtlNtStatusToDosError, STATUS_OBJECT_NAME_NOT_FOUND, UNICODE_STRING,
        },
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ADD_FILE, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES,
            FILE_READ_DATA, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, FILE_TYPE_DISK,
            FileDispositionInfo, GetFileInformationByHandle, GetFileType,
            GetFinalPathNameByHandleW, READ_CONTROL, SYNCHRONIZE, SetFileInformationByHandle,
            VOLUME_NAME_DOS,
        },
        System::IO::IO_STATUS_BLOCK,
    },
};

/// 受信任的宿主从已配置的数据目录打开附件目录后，将同一对象保留到批次结束。
pub struct WindowsAttachmentFiles {
    _root: File,
    directory: File,
    path: PathBuf,
}

impl WindowsAttachmentFiles {
    /// 绑定已有的本机数据目录和其私有附件目录。
    pub fn open(data_dir: impl AsRef<Path>) -> io::Result<Self> {
        let (root, actual) = open_private_root(data_dir.as_ref())?;
        let directory = relative_open(&root, OsStr::new("attachments"), EntryKind::Attachments)?
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "attachment directory is missing")
            })?;
        require_kind(&directory, true)?;
        let path = final_path(&directory)?;
        if path.as_os_str() != actual.join("attachments").as_os_str() {
            return Err(unsafe_path());
        }
        acl::require_private_owner(&directory)?;
        Ok(Self {
            _root: root,
            directory,
            path,
        })
    }

    /// 相对私有目录打开只读句柄，校验实际交付给导出器的字节。
    pub fn read_verified(&self, digest: &str, size: usize) -> io::Result<Vec<u8>> {
        if !is_file_digest(digest) {
            return Err(unsafe_path());
        }
        acl::require_private_owner(&self.directory)?;
        let file = relative_open(&self.directory, OsStr::new(digest), EntryKind::ReadFile)?
            .ok_or(io::ErrorKind::NotFound)?;
        let info = require_kind(&file, false)?;
        if info.nNumberOfLinks != 1
            || final_path(&file)?.as_os_str() != self.path.join(digest).as_os_str()
            || (u64::from(info.nFileSizeHigh) << 32 | u64::from(info.nFileSizeLow)) != size as u64
        {
            return Err(unsafe_path());
        }
        acl::require_private_owner(&file)?;
        let mut bytes = Vec::new();
        file.take((size as u64).saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() != size || format!("{:x}", Sha256::digest(&bytes)) != digest {
            return Err(unsafe_path());
        }
        Ok(bytes)
    }

    /// 用同一独占句柄验证文件身份、链接数和 SHA-256，再请求删除该文件。
    /// 相对打开明确报告目标不存在时，视为已完成前一轮的删除。
    pub fn remove_verified(&self, file_name: &str) -> io::Result<()> {
        self.remove_verified_until(file_name, || false)
    }

    pub fn remove_verified_until(
        &self,
        file_name: &str,
        mut cancelled: impl FnMut() -> bool,
    ) -> io::Result<()> {
        if !is_file_digest(file_name) {
            return Err(unsafe_path());
        }
        check_running(&mut cancelled)?;
        let staged_name = format!(".gc-{file_name}");
        let source = relative_open(&self.directory, OsStr::new(file_name), EntryKind::File)?;
        let staged = relative_open(&self.directory, OsStr::new(&staged_name), EntryKind::File)?;
        let file = match (source, staged) {
            (None, None) => return Ok(()),
            (Some(_), Some(_)) => return Err(unsafe_path()),
            (Some(mut file), None) => {
                self.verify_file(&mut file, file_name, file_name, &mut cancelled)?;
                check_running(&mut cancelled)?;
                rename::without_replace(&file, &self.directory, &staged_name)?;
                file
            }
            (None, Some(mut file)) => {
                self.verify_file(&mut file, &staged_name, file_name, &mut cancelled)?;
                file
            }
        };
        check_running(&mut cancelled)?;
        remove_file(file)
    }

    fn verify_file(
        &self,
        file: &mut File,
        name: &str,
        digest: &str,
        cancelled: &mut impl FnMut() -> bool,
    ) -> io::Result<()> {
        let info = require_kind(file, false)?;
        if info.nNumberOfLinks != 1
            || final_path(file)?.as_os_str() != self.path.join(name).as_os_str()
        {
            return Err(unsafe_path());
        }
        acl::require_private_owner(file)?;
        let mut hash = Sha256::new();
        let mut buffer = [0; 16 * 1024];
        loop {
            check_running(cancelled)?;
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hash.update(&buffer[..read]);
        }
        if format!("{:x}", hash.finalize()) != digest {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "attachment digest changed",
            ));
        }
        Ok(())
    }
}

fn open_private_root(data_dir: &Path) -> io::Result<(File, PathBuf)> {
    let expected = std::path::absolute(data_dir)?;
    if !local_disk_path(&expected) {
        return Err(unsafe_path());
    }
    let root = OpenOptions::new()
        .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES | READ_CONTROL)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&expected)?;
    require_kind(&root, true)?;
    let actual = final_path(&root)?;
    if !same_disk_path(&expected, &actual) {
        return Err(unsafe_path());
    }
    acl::require_private_owner(&root)?;
    Ok((root, actual))
}

pub use artifacts::{ArtifactDirectory, create_private_managed_directory};

fn remove_file(file: File) -> io::Result<()> {
    let dispose = FILE_DISPOSITION_INFO { DeleteFile: true };
    // 以改名时的同一独占句柄删除。进程中断时可从隔离名称重新验证。
    let removed = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const dispose).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if removed == 0 {
        return Err(io::Error::last_os_error());
    }
    drop(file);
    Ok(())
}

enum EntryKind {
    Attachments,
    File,
    ReadFile,
}

fn relative_open(root: &File, name: &OsStr, kind: EntryKind) -> io::Result<Option<File>> {
    let mut name: Vec<u16> = name.encode_wide().collect();
    let byte_len = u16::try_from(name.len() * 2).map_err(|_| unsafe_path())?;
    let mut object_name = UNICODE_STRING {
        Length: byte_len,
        MaximumLength: byte_len,
        Buffer: name.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: root.as_raw_handle(),
        ObjectName: &mut object_name,
        Attributes: OBJ_DONT_REPARSE,
        ..Default::default()
    };
    let mut handle = ptr::null_mut();
    let mut status_block = IO_STATUS_BLOCK::default();
    let directory_access = FILE_TRAVERSE | FILE_READ_ATTRIBUTES;
    let directory_share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    let (access, share, kind) = match kind {
        EntryKind::Attachments => (
            directory_access | READ_CONTROL | FILE_ADD_FILE,
            directory_share,
            FILE_DIRECTORY_FILE,
        ),
        EntryKind::File => (
            FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | DELETE,
            0,
            FILE_NON_DIRECTORY_FILE,
        ),
        EntryKind::ReadFile => (
            FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL,
            FILE_SHARE_READ,
            FILE_NON_DIRECTORY_FILE,
        ),
    };
    // 原生 API 使用已有目录句柄解析一个固定组件。同步打开与有效缓冲区保证调用结束前参数存活。
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE,
            &attributes,
            &mut status_block,
            ptr::null(),
            0,
            share,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT | kind,
            ptr::null(),
            0,
        )
    };
    if status == STATUS_OBJECT_NAME_NOT_FOUND {
        return Ok(None);
    }
    if status < 0 {
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    if handle.is_null() {
        return Err(unsafe_path());
    }
    // 调用成功后，原生 API 将新句柄的所有权交给调用方。
    Ok(Some(unsafe { File::from_raw_handle(handle) }))
}

fn require_kind(file: &File, directory: bool) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // 句柄归 File 所有，输出缓冲区在本次调用期间保持有效。
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
    {
        return Err(unsafe_path());
    }
    Ok(info)
}

fn final_path(file: &File) -> io::Result<PathBuf> {
    let mut path = vec![0_u16; 32_768];
    // 系统将已打开对象的规范 DOS 路径写入已分配的 UTF-16 缓冲区。
    let len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            VOLUME_NAME_DOS | FILE_NAME_NORMALIZED,
        )
    } as usize;
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    if len >= path.len() {
        return Err(unsafe_path());
    }
    Ok(PathBuf::from(OsString::from_wide(&path[..len])))
}

fn local_disk_path(path: &Path) -> bool {
    matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
}

fn same_disk_path(expected: &Path, actual: &Path) -> bool {
    let (Some(expected), Some(actual)) = (expected.to_str(), actual.to_str()) else {
        return false;
    };
    let expected = expected.strip_prefix(r"\\?\").unwrap_or(expected);
    let actual = actual.strip_prefix(r"\\?\").unwrap_or(actual);
    // 仅盘符可忽略大小写。大小写不同的目录在支持大小写敏感的卷内可能是不同对象。
    match (
        expected.as_bytes().split_first(),
        actual.as_bytes().split_first(),
    ) {
        (Some((left_drive, left_path)), Some((right_drive, right_path))) => {
            left_drive.eq_ignore_ascii_case(right_drive) && left_path == right_path
        }
        _ => false,
    }
}

fn unsafe_path() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "attachment path identity could not be verified",
    )
}
