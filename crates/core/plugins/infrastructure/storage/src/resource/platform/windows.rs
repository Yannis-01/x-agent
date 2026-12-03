use super::*;
use std::{
    fs::{self, OpenOptions},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::AsRawHandle,
    },
    path::{Component, Path, Prefix},
};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED},
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_CASE_SENSITIVE_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FileCaseSensitiveInfo, GetDriveTypeW, GetFileInformationByHandle,
        GetFileInformationByHandleEx, GetFinalPathNameByHandleW, MOVEFILE_REPLACE_EXISTING,
        MOVEFILE_WRITE_THROUGH, MoveFileExW,
    },
    UI::WindowsAndMessaging::CharUpperBuffW,
};

const SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

pub(super) struct Directory {
    original: PathBuf,
    path: PathBuf,
    _ancestors: Vec<File>,
    id: (u64, u64),
    case_sensitive: bool,
}

impl Directory {
    pub(super) fn validate_name(name: &OsStr) -> Result<(), StorageError> {
        if name
            .encode_wide()
            .any(|unit| unit <= 31 || b"<>:\"/\\|?*".iter().any(|&byte| u16::from(byte) == unit))
            || name
                .encode_wide()
                .last()
                .is_some_and(|unit| unit == u16::from(b'.') || unit == u16::from(b' '))
        {
            return Err(StorageError::InvalidPath(
                "unsupported Windows filename".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn open(parent: &Path) -> Result<Self, StorageError> {
        require_disk_prefix(parent)?;
        let original_handle = open_directory(parent, SHARE)?;
        let before = file_id(info(&original_handle, true)?);
        let path = fs::canonicalize(parent).map_err(open_error)?;
        require_disk_prefix(&path)?;
        let drive = path.ancestors().last().ok_or_else(invalid_path)?;
        let drive = wide(drive.as_os_str());
        // SAFETY: 根路径以 NUL 结尾，且在整个调用期间保持有效。
        let drive_type = unsafe { GetDriveTypeW(drive.as_ptr()) };
        if !matches!(drive_type, 2 | 3 | 6) {
            return Err(StorageError::InvalidPath(
                "storage requires a local writable volume".into(),
            ));
        }
        let mut ancestors = Vec::new();
        let mut prefix = PathBuf::new();
        for component in path.components() {
            prefix.push(component);
            if matches!(component, Component::RootDir | Component::Normal(_)) {
                let handle = open_directory(&prefix, FILE_SHARE_READ | FILE_SHARE_WRITE)?;
                info(&handle, true)?;
                ancestors.push(handle);
            }
        }
        let handle = ancestors.last().ok_or_else(invalid_path)?;
        let id = file_id(info(handle, true)?);
        if id != before {
            return Err(StorageError::Conflict(
                "storage parent directory changed".into(),
            ));
        }
        let store = Self {
            original: parent.to_owned(),
            path,
            case_sensitive: case_sensitive(handle)?,
            _ancestors: ancestors,
            id,
        };
        store.validate()?;
        Ok(store)
    }

    pub(super) fn id(&self) -> (u64, u64) {
        self.id
    }

    /// 已存在的目标按句柄取磁盘上的长文件名，使 8.3 短文件名等别名
    /// 与长文件名归并；目标尚不存在时返回 None。
    pub(super) fn long_name(&self, name: &OsStr) -> Result<Option<OsString>, StorageError> {
        let file = match self.open_file(name, Access::Read) {
            Ok(file) => file,
            Err(StorageError::FileNotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut buffer = vec![0_u16; 512];
        // SAFETY: 句柄有效；缓冲区长度与传入的大小一致，并在调用期间保持可写。
        let written = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                0,
            )
        } as usize;
        if written == 0 {
            return Err(unknown(StorageStage::Open, io::Error::last_os_error()));
        }
        if written > buffer.len() {
            return Err(invalid_path());
        }
        let final_path = PathBuf::from(OsString::from_wide(&buffer[..written]));
        if !final_path
            .parent()
            .is_some_and(|parent| same_path(parent, &self.path))
        {
            return Err(StorageError::Conflict(
                "storage target identity changed".into(),
            ));
        }
        let long = final_path.file_name().ok_or_else(invalid_path)?.to_owned();
        Ok((long != name).then_some(long))
    }

    pub(super) fn key_name(&self, name: &OsStr) -> Result<OsString, StorageError> {
        if self.case_sensitive {
            return Ok(name.to_owned());
        }
        // 普通大小写不敏感目录使用操作系统提供的大小写映射，原地生成统一名称。
        let mut units: Vec<u16> = name.encode_wide().collect();
        let len = u32::try_from(units.len()).map_err(|_| invalid_path())?;
        // SAFETY: units 包含 len 个已初始化且可写的 UTF-16 编码单元。
        if unsafe { CharUpperBuffW(units.as_mut_ptr(), len) } != len {
            return Err(open_error(io::Error::last_os_error()));
        }
        Ok(OsString::from_wide(&units))
    }

    pub(super) fn validate(&self) -> Result<(), StorageError> {
        let handle = open_directory(&self.original, SHARE)
            .map_err(|_| StorageError::Conflict("storage parent directory changed".into()))?;
        if file_id(info(&handle, true)?) != self.id {
            return Err(StorageError::Conflict(
                "storage parent directory changed".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn open_file(&self, name: &OsStr, access: Access) -> Result<File, StorageError> {
        self.validate()?;
        let mut options = OpenOptions::new();
        options
            .read(true)
            .share_mode(SHARE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
        options
            .write(access != Access::Read)
            .create_new(access == Access::CreateNew);
        let file = options.open(self.path.join(name)).map_err(open_error)?;
        info(&file, false)?;
        Ok(file)
    }

    pub(super) fn verify_name(&self, name: &OsStr, file: &File) -> Result<(), StorageError> {
        let named = self.open_file(name, Access::Read)?;
        if file_id(info(&named, false)?) != file_id(info(file, false)?) {
            return Err(StorageError::Conflict(
                "storage target identity changed".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn check_sqlite_name(&self, name: &OsStr) -> Result<(), StorageError> {
        self.open_file(name, Access::Read).map(|_| ())
    }

    pub(super) fn remove(&self, name: &OsStr) -> Result<bool, StorageError> {
        match self.open_file(name, Access::Read) {
            Ok(_) => {}
            Err(StorageError::FileNotFound) => return Ok(false),
            Err(error) => return Err(error),
        }
        match fs::remove_file(self.path.join(name)) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(io_error(StorageStage::Delete, error)),
        }
    }

    pub(super) fn replace(
        &self,
        from: &OsStr,
        file: &File,
        to: &OsStr,
    ) -> Result<(), StorageError> {
        self.validate()?;
        self.verify_name(from, file)?;
        match self.open_file(to, Access::Read) {
            Ok(_) | Err(StorageError::FileNotFound) => {}
            Err(error) => return Err(error),
        }
        let source = wide(self.path.join(from).as_os_str());
        let target = wide(self.path.join(to).as_os_str());
        // SAFETY: 两个路径字符串都以 NUL 结尾，且均位于同一个已绑定的目录下。
        if unsafe {
            MoveFileExW(
                source.as_ptr(),
                target.as_ptr(),
                MOVEFILE_WRITE_THROUGH | MOVEFILE_REPLACE_EXISTING,
            )
        } == 0
        {
            return Err(unknown(StorageStage::Publish, io::Error::last_os_error()));
        }
        file.sync_all()
            .map_err(|error| unknown(StorageStage::DirectorySync, error))
    }

    pub(super) fn sync(&self) -> io::Result<()> {
        // MoveFileExW 使用写穿透方式发布，发布后的文件句柄也已完成刷新。
        // Windows 没有可在普通权限下直接替代目录 fsync 的操作。
        Ok(())
    }
}

fn require_disk_prefix(path: &Path) -> Result<(), StorageError> {
    if !matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    {
        return Err(invalid_path());
    }
    Ok(())
}

fn invalid_path() -> StorageError {
    StorageError::InvalidPath("storage requires a regular target on a local drive".into())
}

fn open_directory(path: &Path, share_mode: u32) -> Result<File, StorageError> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(share_mode)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(open_error)
}

fn info(file: &File, directory: bool) -> Result<BY_HANDLE_FILE_INFORMATION, StorageError> {
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file 持有有效句柄；information 指向已正确对齐、可写的存储空间。
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut information) } == 0 {
        return Err(open_error(io::Error::last_os_error()));
    }
    let attributes = information.dwFileAttributes;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (attributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
        || (!directory && information.nNumberOfLinks != 1)
    {
        return Err(invalid_path());
    }
    Ok(information)
}

fn same_path(left: &Path, right: &Path) -> bool {
    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}

fn file_id(info: BY_HANDLE_FILE_INFORMATION) -> (u64, u64) {
    (
        u64::from(info.dwVolumeSerialNumber),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    )
}

fn case_sensitive(file: &File) -> Result<bool, StorageError> {
    let mut mode = FILE_CASE_SENSITIVE_INFO::default();
    let length =
        u32::try_from(size_of::<FILE_CASE_SENSITIVE_INFO>()).map_err(|_| invalid_path())?;
    // SAFETY: 文件句柄有效，FileCaseSensitiveInfo 输出空间大小正确，且调用期间始终有效。
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileCaseSensitiveInfo,
            (&raw mut mode).cast(),
            length,
        )
    } != 0
    {
        return Ok(mode.Flags & 1 != 0);
    }
    let error = io::Error::last_os_error();
    if error
        .raw_os_error()
        .and_then(|code| u32::try_from(code).ok())
        .is_some_and(|code| {
            matches!(
                code,
                ERROR_INVALID_FUNCTION | ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED
            )
        })
    {
        return Ok(false);
    }
    Err(open_error(error))
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}
