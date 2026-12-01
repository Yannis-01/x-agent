use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Path, PathBuf},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree},
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        SECURITY_ATTRIBUTES,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileInformationByHandle, MOVEFILE_WRITE_THROUGH, MoveFileExW, ReplaceFileW,
    },
};

fn wide(path: &OsStr) -> Vec<u16> {
    path.encode_wide().chain([0]).collect()
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct FileStamp {
    volume: u32,
    file_index: (u32, u32),
    len: (u32, u32),
    modified: i64,
    changed: i64,
}

pub(super) fn stamp(file: &File) -> io::Result<FileStamp> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx,
    };
    let info = file_info(file)?;
    let mut basic = FILE_BASIC_INFO::default();
    // The output buffer has the size and layout required by FileBasicInfo.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw mut basic).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(FileStamp {
        volume: info.dwVolumeSerialNumber,
        file_index: (info.nFileIndexHigh, info.nFileIndexLow),
        len: (info.nFileSizeHigh, info.nFileSizeLow),
        modified: basic.LastWriteTime,
        changed: basic.ChangeTime,
    })
}

fn file_info(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The open file stays alive for this query.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

/// Keep every physical parent directory open without delete sharing while accessing
/// a child by path. A concurrent rename cannot redirect the operation to another parent.
pub(super) struct Directory {
    path: PathBuf,
    _parents: Vec<File>,
}

impl Directory {
    pub(super) fn open(path: &Path, create: bool) -> io::Result<Self> {
        let ancestors: Vec<_> = path.ancestors().collect();
        let mut parents = Vec::with_capacity(ancestors.len());
        for dir in ancestors.into_iter().rev() {
            let open = || {
                OpenOptions::new()
                    .access_mode(FILE_READ_ATTRIBUTES)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(dir)
            };
            let file = match open() {
                Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                    match fs::create_dir(dir) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(e),
                    }
                    open()?
                }
                other => other?,
            };
            let meta = file.metadata()?;
            if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "redirected settings directory",
                ));
            }
            parents.push(file);
        }
        Ok(Self {
            path: path.into(),
            _parents: parents,
        })
    }

    pub(super) fn open_file(&self, name: &OsStr) -> io::Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.path.join(name))?;
        single_file(file)
    }

    pub(super) fn reopen(&self, path: &Path) -> io::Result<Self> {
        // Our ancestor handles deny delete sharing, keeping this directory at its bound path.
        Self::open(path, false)
    }
    pub(super) fn open_edit(&self, name: &OsStr) -> io::Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.path.join(name))?;
        single_file(file)
    }

    pub(super) fn open_lock(&self, name: &OsStr) -> io::Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .truncate(false)
            .create(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.path.join(name))?;
        single_file(file)
    }
    pub(super) fn create_private(&self, name: &OsStr) -> io::Result<File> {
        // The protected DACL covers the file from its creation; inherited directory ACLs
        // must not make unpublished settings readable while the temporary file is being written.
        let acl = wide(OsStr::new("D:P(A;;FA;;;OW)(A;;FA;;;SY)(A;;FA;;;BA)"));
        let mut descriptor = ptr::null_mut();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                acl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let path = wide(self.path.join(name).as_os_str());
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        let error = io::Error::last_os_error();
        unsafe { LocalFree(descriptor) };
        if handle == INVALID_HANDLE_VALUE {
            return Err(error);
        }
        Ok(unsafe { File::from_raw_handle(handle) })
    }
    pub(super) fn preserve_access(&self, _existing: Option<&File>, _temp: &File) -> io::Result<()> {
        // ReplaceFileW atomically preserves the existing target's DACL; failing the ACL
        // merge is a failure, so REPLACEFILE_IGNORE_MERGE_ERRORS is deliberately unused.
        Ok(())
    }
    pub(super) fn publish(&self, source: &OsStr, target: &OsStr, exists: bool) -> io::Result<()> {
        let source = wide(self.path.join(source).as_os_str());
        let target = wide(self.path.join(target).as_os_str());
        let ok = unsafe {
            if exists {
                ReplaceFileW(
                    target.as_ptr(),
                    source.as_ptr(),
                    ptr::null(),
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            } else {
                MoveFileExW(source.as_ptr(), target.as_ptr(), MOVEFILE_WRITE_THROUGH)
            }
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    pub(super) fn remove(&self, name: &OsStr) -> io::Result<()> {
        fs::remove_file(self.path.join(name))
    }
    pub(super) fn sync(&self) -> io::Result<()> {
        Ok(())
    }
}

fn single_file(file: File) -> io::Result<File> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "redirected or special settings file",
        ));
    }
    if file_info(&file)?.nNumberOfLinks != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "multiply linked settings file",
        ));
    }
    Ok(file)
}
