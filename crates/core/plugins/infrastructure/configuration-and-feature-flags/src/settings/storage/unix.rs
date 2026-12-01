use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::{
    ffi::OsStr,
    fs::File,
    io,
    os::unix::fs::MetadataExt,
    path::{Component, Path},
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct FileStamp {
    device: u64,
    inode: u64,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

pub(super) fn stamp(file: &File) -> io::Result<FileStamp> {
    let meta = file.metadata()?;
    Ok(FileStamp {
        device: meta.dev(),
        inode: meta.ino(),
        len: meta.len(),
        modified: (meta.mtime(), meta.mtime_nsec()),
        changed: (meta.ctime(), meta.ctime_nsec()),
    })
}

/// All final-component operations are relative to the same open directory descriptor.
pub(super) struct Directory(File);

impl Directory {
    pub(super) fn open(path: &Path, create: bool) -> io::Result<Self> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut fd = fs::open("/", flags, Mode::empty())?;
        for component in path.components() {
            let Component::Normal(name) = component else {
                continue;
            };
            fd = match fs::openat(&fd, name, flags, Mode::empty()) {
                Err(rustix::io::Errno::NOENT) if create => {
                    match fs::mkdirat(&fd, name, Mode::from_raw_mode(0o700)) {
                        Ok(()) => fs::fsync(&fd)?,
                        Err(rustix::io::Errno::EXIST) => {}
                        Err(e) => return Err(e.into()),
                    }
                    fs::openat(&fd, name, flags, Mode::empty())?
                }
                result => result?,
            };
        }
        Ok(Self(fd.into()))
    }

    fn open_regular(&self, name: &OsStr, flags: OFlags) -> io::Result<File> {
        let fd: File = fs::openat(
            &self.0,
            name,
            flags | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )?
        .into();
        let meta = fd.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "settings path must identify a single regular file",
            ));
        }
        Ok(fd)
    }

    pub(super) fn reopen(&self, path: &Path) -> io::Result<Self> {
        let live = Self::open(path, false)?;
        let actual = live.0.metadata()?;
        let bound = self.0.metadata()?;
        if (actual.dev(), actual.ino()) != (bound.dev(), bound.ino()) {
            return Err(io::Error::other(
                "settings directory changed during the write",
            ));
        }
        Ok(live)
    }

    pub(super) fn open_file(&self, name: &OsStr) -> io::Result<File> {
        self.open_regular(name, OFlags::RDONLY)
    }
    pub(super) fn open_edit(&self, name: &OsStr) -> io::Result<File> {
        self.open_regular(name, OFlags::RDWR)
    }

    pub(super) fn open_lock(&self, name: &OsStr) -> io::Result<File> {
        self.open_regular(name, OFlags::RDWR | OFlags::CREATE)
    }
    pub(super) fn create_private(&self, name: &OsStr) -> io::Result<File> {
        self.open_regular(name, OFlags::RDWR | OFlags::CREATE | OFlags::EXCL)
    }
    pub(super) fn remove(&self, name: &OsStr) -> io::Result<()> {
        Ok(fs::unlinkat(&self.0, name, AtFlags::empty())?)
    }
    pub(super) fn sync(&self) -> io::Result<()> {
        self.0.sync_all()
    }

    pub(super) fn publish(&self, source: &OsStr, target: &OsStr, exists: bool) -> io::Result<()> {
        if exists {
            fs::renameat(&self.0, source, &self.0, target)?;
        } else {
            #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
            fs::renameat_with(&self.0, source, &self.0, target, fs::RenameFlags::NOREPLACE)?;
            #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
            {
                fs::linkat(&self.0, source, &self.0, target, AtFlags::empty())?;
                fs::unlinkat(&self.0, source, AtFlags::empty())?;
            }
        }
        Ok(())
    }

    pub(super) fn preserve_access(&self, existing: Option<&File>, temp: &File) -> io::Result<()> {
        let Some(existing) = existing else {
            return Ok(());
        };
        let old = existing.metadata()?;
        let new = temp.metadata()?;
        if old.uid() != new.uid() || old.gid() != new.gid() {
            fs::fchown(
                temp,
                Some(rustix::process::Uid::from_raw(old.uid())),
                Some(rustix::process::Gid::from_raw(old.gid())),
            )?;
        }
        #[cfg(target_os = "linux")]
        copy_access_acl(existing, temp)?;
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsRawFd;
            // COPYFILE_ACL copies the source's access control entries without copying the data.
            if unsafe {
                libc::fcopyfile(
                    existing.as_raw_fd(),
                    temp.as_raw_fd(),
                    std::ptr::null_mut(),
                    libc::COPYFILE_ACL,
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        temp.set_permissions(old.permissions())
    }
}

#[cfg(target_os = "linux")]
fn copy_access_acl(src: &File, dst: &File) -> io::Result<()> {
    use rustix::io::Errno;
    const ACL: &str = "system.posix_acl_access";
    // Linux limits a single extended attribute to 64 KiB.
    let mut buf = vec![0u8; 65536];
    match fs::fgetxattr(src, ACL, buf.as_mut_slice()) {
        Ok(n) => fs::fsetxattr(dst, ACL, &buf[..n], fs::XattrFlags::empty())?,
        Err(Errno::NODATA | Errno::NOTSUP) => match fs::fremovexattr(dst, ACL) {
            Ok(()) | Err(Errno::NODATA | Errno::NOTSUP) => {}
            Err(e) => return Err(e.into()),
        },
        Err(e) => return Err(e.into()),
    }
    Ok(())
}
