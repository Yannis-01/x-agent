use super::*;
use rustix::{
    fs::{self, AtFlags, FileType, Mode, OFlags},
    io::Errno,
};
use std::{
    os::unix::ffi::OsStrExt,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[cfg(target_os = "macos")]
#[path = "unix/macos.rs"]
mod macos;

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);
const REGULAR: OFlags = OFlags::NOFOLLOW
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

pub(super) struct Directory {
    original: PathBuf,
    handle: File,
    id: (u64, u64),
    #[cfg(target_os = "macos")]
    case_sensitive: bool,
}

impl Directory {
    pub(super) fn validate_name(name: &OsStr) -> Result<(), StorageError> {
        if name.as_bytes().contains(&0) {
            return Err(StorageError::InvalidPath("filename contains a NUL".into()));
        }
        Ok(())
    }

    pub(super) fn open(path: &Path) -> Result<Self, StorageError> {
        let handle = File::from(
            fs::open(path, DIRECTORY, Mode::empty()).map_err(|error| open_error(error.into()))?,
        );
        let info = handle.metadata().map_err(open_error)?;
        require_local(&handle)?;
        #[cfg(target_os = "macos")]
        let case_sensitive = macos::case_sensitive(&handle)?;
        Ok(Self {
            original: path.to_owned(),
            handle,
            id: (info.dev(), info.ino()),
            #[cfg(target_os = "macos")]
            case_sensitive,
        })
    }

    pub(super) fn id(&self) -> (u64, u64) {
        self.id
    }

    pub(super) fn key_name(&self, name: &OsStr) -> Result<OsString, StorageError> {
        #[cfg(target_os = "macos")]
        {
            macos::key_name(name, self.case_sensitive)
        }
        #[cfg(target_os = "linux")]
        Ok(name.to_owned())
    }

    pub(super) fn validate(&self) -> Result<(), StorageError> {
        let current = std::fs::metadata(&self.original)
            .map_err(|_| StorageError::Conflict("storage parent directory changed".into()))?;
        if (current.dev(), current.ino()) != self.id {
            return Err(StorageError::Conflict(
                "storage parent directory changed".into(),
            ));
        }
        Ok(())
    }

    fn entry(&self, name: &OsStr) -> Result<fs::Stat, StorageError> {
        let info = fs::statat(&self.handle, name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|error| open_error(error.into()))?;
        if FileType::from_raw_mode(info.st_mode) != FileType::RegularFile || info.st_nlink != 1 {
            return Err(StorageError::InvalidPath(
                "target must be a regular file without aliases".into(),
            ));
        }
        Ok(info)
    }

    /// 本地 POSIX 文件名没有短文件名别名；目标名称原样使用。
    pub(super) fn long_name(&self, _: &OsStr) -> Result<Option<OsString>, StorageError> {
        Ok(None)
    }

    pub(super) fn check_sqlite_name(&self, name: &OsStr) -> Result<(), StorageError> {
        // 关闭指向同一 inode 的其他文件描述符，可能释放本进程的
        // SQLite POSIX 锁。因此这里只检查目录项，不打开文件。
        self.entry(name).map(|_| ())
    }

    pub(super) fn open_file(&self, name: &OsStr, access: Access) -> Result<File, StorageError> {
        self.validate()?;
        let (flags, mode) = match access {
            Access::Read => {
                self.entry(name)?;
                (REGULAR | OFlags::RDONLY, Mode::empty())
            }
            Access::ReadWrite => {
                self.entry(name)?;
                (REGULAR | OFlags::RDWR, Mode::empty())
            }
            Access::CreateNew => (
                REGULAR | OFlags::RDWR | OFlags::CREATE | OFlags::EXCL,
                Mode::RUSR | Mode::WUSR,
            ),
        };
        let file = File::from(
            fs::openat(&self.handle, name, flags, mode).map_err(|error| {
                if error == Errno::LOOP {
                    return StorageError::InvalidPath("symbolic link at storage target".into());
                }
                open_error(error.into())
            })?,
        );
        if access == Access::Read {
            // 并发替换可能移除已打开版本对应的目录项，
            // 但该句柄仍可读取这一完整的普通文件版本。
            let info = fs::fstat(&file).map_err(|error| open_error(error.into()))?;
            if FileType::from_raw_mode(info.st_mode) != FileType::RegularFile || info.st_nlink > 1 {
                return Err(StorageError::InvalidPath(
                    "target must be a regular file without aliases".into(),
                ));
            }
        } else {
            self.verify_name(name, &file)?;
        }
        Ok(file)
    }

    pub(super) fn verify_name(&self, name: &OsStr, file: &File) -> Result<(), StorageError> {
        let on_disk = self.entry(name)?;
        let bound = fs::fstat(file).map_err(|error| open_error(error.into()))?;
        if bound.st_ino != on_disk.st_ino || bound.st_dev != on_disk.st_dev {
            return Err(StorageError::Conflict(
                "storage target identity changed".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn remove(&self, name: &OsStr) -> Result<bool, StorageError> {
        self.validate()?;
        match self.entry(name) {
            Ok(_) => {}
            Err(StorageError::FileNotFound) => return Ok(false),
            Err(error) => return Err(error),
        }
        match fs::unlinkat(&self.handle, name, AtFlags::empty()) {
            Ok(()) => Ok(true),
            Err(Errno::NOENT) => Ok(false),
            Err(error) => Err(io_error(StorageStage::Delete, error.into())),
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
        match self.entry(to) {
            Ok(_) | Err(StorageError::FileNotFound) => {}
            Err(error) => return Err(error),
        }
        fs::renameat(&self.handle, from, &self.handle, to)
            .map_err(|error| io_error(StorageStage::Publish, error.into()))
    }

    pub(super) fn sync(&self) -> io::Result<()> {
        self.handle.sync_all()
    }
}

#[cfg(target_os = "linux")]
fn require_local(handle: &File) -> Result<(), StorageError> {
    let fs = fs::fstatfs(handle).map_err(|error| open_error(error.into()))?;
    // NFS、SMB、CIFS、9P、Ceph、AFS、Coda 在 Linux 中各有专用的超级块类型标识。
    if matches!(
        // Linux 将文件系统类型标识定义为 32 位的位模式。先扩宽再
        // 取掩码，即使底层使用有符号长整数，也能保留原始的 32 位模式。
        i128::from(fs.f_type) & i128::from(u32::MAX),
        0x6969
            | 0x517b
            | 0xff53_4d42
            | 0xfe53_4d42
            | 0x0102_1997
            | 0x00c3_6400
            | 0x5346_414f
            | 0x7375_7245
    ) {
        return Err(StorageError::InvalidPath(
            "network filesystem is unsupported".into(),
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn require_local(handle: &File) -> Result<(), StorageError> {
    use std::{mem::MaybeUninit, os::fd::AsRawFd};
    let mut info = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: 传给 fstatfs 的文件描述符有效，且已为其结果提供足够的存储空间。
    let local = unsafe {
        if libc::fstatfs(handle.as_raw_fd(), info.as_mut_ptr()) != 0 {
            return Err(open_error(io::Error::last_os_error()));
        }
        info.assume_init().f_flags & libc::MNT_LOCAL as u32 != 0
    };
    if !local {
        return Err(StorageError::InvalidPath(
            "network filesystem is unsupported".into(),
        ));
    }
    Ok(())
}
