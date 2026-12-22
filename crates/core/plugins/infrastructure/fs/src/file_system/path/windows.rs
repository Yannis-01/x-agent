//! Handle-relative access and publication on Windows.

use super::{ParentDir, io_error, path_changed};
use fs_contracts::fs::{FsEntryType, FsError, FsStat, FsTarget, FsVersion};
use std::{
    ffi::OsStr,
    fs::{File, OpenOptions},
    io,
    mem::{offset_of, size_of, size_of_val},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Component, Path, PathBuf},
    ptr,
};
use windows_sys::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN,
            FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION, FILE_SYNCHRONOUS_IO_NONALERT,
            FileRenameInformation, NtCreateFile, NtSetInformationFile,
        },
    },
    Win32::{
        Foundation::{
            GENERIC_READ, GENERIC_WRITE, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE,
            RtlNtStatusToDosError, STATUS_REPARSE_POINT_ENCOUNTERED, UNICODE_STRING,
        },
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO, FILE_DISPOSITION_INFO,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, FileBasicInfo,
            FileDispositionInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
            SYNCHRONIZE, SetFileInformationByHandle,
        },
        System::IO::IO_STATUS_BLOCK,
    },
};

const DIRECTORY_ACCESS: u32 = FILE_TRAVERSE | FILE_READ_ATTRIBUTES;
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

pub(crate) struct StagedFile<'a> {
    parent: &'a ParentDir,
    file: File,
    committed: bool,
}

impl ParentDir {
    pub(crate) fn stage(&self, name: &OsStr) -> io::Result<StagedFile<'_>> {
        let file = open_relative(
            &self.dir,
            name,
            GENERIC_READ | GENERIC_WRITE | DELETE,
            FILE_SHARE_READ,
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE,
        )?;
        Ok(StagedFile {
            parent: self,
            file,
            committed: false,
        })
    }

    pub(crate) fn remove_if_version(
        &self,
        target: &FsTarget,
        expected: &FsVersion,
        validate: impl FnOnce() -> Result<(), FsError>,
    ) -> Result<(), FsError> {
        let map_error = |error: io::Error| {
            if error.kind() == io::ErrorKind::NotFound {
                path_changed()
            } else {
                io_error("delete", target.display_path(), error)
            }
        };
        let file = open_relative(
            &self.dir,
            &self.name,
            DELETE | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT,
        )
        .map_err(map_error)?;
        let actual = stat_file(&file).map_err(map_error)?;
        if actual.kind != FsEntryType::File || actual.version != *expected {
            return Err(path_changed());
        }
        validate()?;
        mark_deleted(&file).map_err(map_error)
    }

    /// Keeping the target file open prevents replacement on Windows. Elect
    /// one publisher by volume and file ID, then recheck the observed version.
    pub(crate) fn lock_for_publish(
        &self,
        target: &FsTarget,
    ) -> Result<std::os::windows::io::OwnedHandle, FsError> {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows_sys::Win32::{
            Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
            System::Threading::CreateEventW,
        };
        let failure = |e: io::Error| {
            if e.kind() == io::ErrorKind::NotFound {
                path_changed()
            } else {
                io_error("lock", target.display_path(), e)
            }
        };
        let file = open_relative(
            &self.dir,
            &self.name,
            FILE_READ_ATTRIBUTES,
            SHARE_ALL,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
        )
        .map_err(failure)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the handle is live and info is an exclusive output buffer.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(failure(io::Error::last_os_error()));
        }
        let name: Vec<_> = format!(
            "Global\\CodeAgent-Publish-{:08x}-{:08x}{:08x}\0",
            info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
        )
        .encode_utf16()
        .collect();
        // SAFETY: the UTF-16 name is NUL terminated and remains live through the call.
        let handle = unsafe { CreateEventW(ptr::null(), 1, 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(failure(io::Error::last_os_error()));
        }
        // SAFETY: read this thread's last error before any subsequent Win32 call.
        let busy = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        // SAFETY: CreateEventW returned a fresh owned handle even when the event existed.
        let guard = unsafe { OwnedHandle::from_raw_handle(handle) };
        if busy {
            return Err(path_changed());
        }
        Ok(guard)
    }

    pub(super) fn stat_child(&self) -> io::Result<Option<FsStat>> {
        match open_relative(
            &self.dir,
            &self.name,
            FILE_READ_ATTRIBUTES,
            SHARE_ALL,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT,
        ) {
            Ok(file) => stat_file(&file).map(Some),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

impl StagedFile<'_> {
    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    pub(crate) fn publish(&mut self, replace: bool) -> io::Result<()> {
        rename_relative(&self.file, &self.parent.dir, &self.parent.name, replace)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for StagedFile<'_> {
    fn drop(&mut self) {
        if !self.committed
            && let Err(error) = remove_staged_file(&self.file)
        {
            agent_telemetry::event!(Warn, "could not clean filesystem staging entry");
            tracing::warn!(
                target: "codeagent_observability",
                kind = ?error.kind(),
                "could not clean filesystem staging entry"
            );
        }
    }
}

pub(super) fn open_chain(path: &Path, target: &FsTarget, create: bool) -> Result<File, FsError> {
    let mut components = path.components();
    let (Some(Component::Prefix(prefix)), Some(Component::RootDir)) =
        (components.next(), components.next())
    else {
        return Err(path_changed());
    };
    let mut root = PathBuf::from(prefix.as_os_str());
    root.push(r"\");
    let root = OpenOptions::new()
        .access_mode(DIRECTORY_ACCESS)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(root)
        .and_then(checked_directory);
    let mut directory = root.map_err(|error| directory_error(target, error))?;
    for component in components {
        match component {
            Component::Normal(name) => {
                directory = open_directory_at(&directory, name, create)
                    .map_err(|error| directory_error(target, error))?;
            }
            Component::CurDir => {}
            _ => return Err(path_changed()),
        }
    }
    Ok(directory)
}

fn open_directory_at(parent: &File, name: &OsStr, create: bool) -> io::Result<File> {
    let open_existing = || {
        open_relative(
            parent,
            name,
            DIRECTORY_ACCESS,
            SHARE_ALL,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT,
        )
    };
    let file = match open_existing() {
        Ok(file) => file,
        Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
            match open_relative(
                parent,
                name,
                DIRECTORY_ACCESS,
                SHARE_ALL,
                FILE_CREATE,
                FILE_DIRECTORY_FILE,
            ) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => open_existing()?,
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    };
    checked_directory(file)
}

fn checked_directory(file: File) -> io::Result<File> {
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(redirected());
    }
    if !metadata.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    Ok(file)
}

fn open_relative(
    root: &File,
    name: &OsStr,
    access: u32,
    share: u32,
    disposition: u32,
    options: u32,
) -> io::Result<File> {
    let mut wide = component_name(name)?;
    let length = size_of_val(wide.as_slice()) as u16;
    let mut name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: wide.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: root.as_raw_handle(),
        ObjectName: &mut name,
        Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        ..Default::default()
    };
    let mut handle = ptr::null_mut();
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: The directory and UTF-16 component stay live across this
    // synchronous call, and both output buffers are owned by the caller.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE,
            &attributes,
            &mut status_block,
            ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            disposition,
            options | FILE_SYNCHRONOUS_IO_NONALERT,
            ptr::null(),
            0,
        )
    };
    check_status(status)?;
    if handle.is_null() {
        return Err(io::Error::other("relative open returned no handle"));
    }
    // SAFETY: a successful NtCreateFile transfers this handle to the caller.
    Ok(unsafe { File::from_raw_handle(handle) })
}

fn component_name(name: &OsStr) -> io::Result<Vec<u16>> {
    let mut parts = Path::new(name).components();
    if !matches!((parts.next(), parts.next()), (Some(Component::Normal(part)), None) if part == name)
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let wide: Vec<_> = name.encode_wide().collect();
    if wide.contains(&0) || size_of_val(wide.as_slice()) > usize::from(u16::MAX) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(wide)
}

fn rename_relative(file: &File, directory: &File, name: &OsStr, replace: bool) -> io::Result<()> {
    let wide = component_name(name)?;
    let bytes = size_of_val(wide.as_slice());
    let offset = offset_of!(FILE_RENAME_INFORMATION, FileName);
    let size = size_of::<FILE_RENAME_INFORMATION>() + bytes;
    let mut buffer = vec![0_usize; size.div_ceil(size_of::<usize>())];
    let request = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: the aligned buffer covers the fixed struct and the UTF-16 name.
    // Both file handles remain live until the synchronous call returns.
    let status = unsafe {
        (*request).Anonymous.ReplaceIfExists = replace;
        (*request).RootDirectory = directory.as_raw_handle();
        (*request).FileNameLength = bytes as u32;
        request
            .cast::<u8>()
            .add(offset)
            .cast::<u16>()
            .copy_from_nonoverlapping(wide.as_ptr(), wide.len());
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut status_block,
            request.cast(),
            size as u32,
            FileRenameInformation,
        )
    };
    check_status(status)
}

fn remove_staged_file(file: &File) -> io::Result<()> {
    let mut permissions = file.metadata()?.permissions();
    if permissions.readonly() {
        // Abort cleanup still succeeds if copied permissions made the
        // unpublished file read-only.
        #[allow(
            clippy::permissions_set_readonly_false,
            reason = "This only clears a Windows attribute on the unpublished file handle"
        )]
        permissions.set_readonly(false);
        file.set_permissions(permissions)?;
    }
    mark_deleted(file)
}

fn mark_deleted(file: &File) -> io::Result<()> {
    let request = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the request and the file handle are live for this call.
    let deleted = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const request).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if deleted == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn stat_with_permissions(path: &Path) -> io::Result<(FsStat, std::fs::Permissions)> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    Ok((stat_file(&file)?, file.metadata()?.permissions()))
}

pub(super) fn stat_path(path: &Path) -> io::Result<FsStat> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    stat_file(&file)
}

pub(crate) fn stat_file(file: &File) -> io::Result<FsStat> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let mut basic = FILE_BASIC_INFO::default();
    let handle = file.as_raw_handle();
    // SAFETY: both output structs match their information classes and the
    // file handle remains live for both calls.
    let read = unsafe {
        GetFileInformationByHandle(handle, &mut info) != 0
            && GetFileInformationByHandleEx(
                handle,
                FileBasicInfo,
                (&raw mut basic).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            ) != 0
    };
    if !read {
        return Err(io::Error::last_os_error());
    }
    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    let kind = if basic.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        FsEntryType::Other
    } else if basic.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        FsEntryType::Directory
    } else {
        FsEntryType::File
    };
    Ok(FsStat {
        version: file_version(&info, &basic, size),
        kind,
        size,
        modified: basic
            .LastWriteTime
            .checked_sub(116_444_736_000_000_000)
            .and_then(|ticks| {
                super::modified_time(
                    ticks.div_euclid(10_000_000),
                    ticks.rem_euclid(10_000_000) * 100,
                )
            }),
    })
}

fn file_version(
    info: &BY_HANDLE_FILE_INFORMATION,
    basic: &FILE_BASIC_INFO,
    size: u64,
) -> FsVersion {
    FsVersion::new(format!(
        "{}:{}:{}:{size}:{}:{}",
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
        basic.LastWriteTime,
        basic.ChangeTime
    ))
}

fn check_status(status: i32) -> io::Result<()> {
    if status == STATUS_REPARSE_POINT_ENCOUNTERED {
        return Err(redirected());
    }
    if status < 0 {
        // SAFETY: this routine translates the returned NTSTATUS by value.
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    Ok(())
}

fn directory_error(target: &FsTarget, error: io::Error) -> FsError {
    if matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    ) || error
        .get_ref()
        .is_some_and(|inner| inner.is::<Redirected>())
    {
        return path_changed();
    }
    io_error("open", target.display_path(), error)
}

#[derive(Debug)]
struct Redirected;

impl std::fmt::Display for Redirected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("directory path was redirected")
    }
}

impl std::error::Error for Redirected {}

fn redirected() -> io::Error {
    io::Error::other(Redirected)
}

#[cfg(test)]
#[path = "../../../tests/unit/file_system/path/windows.rs"]
mod tests;
