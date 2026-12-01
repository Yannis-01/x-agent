//! Linux 与 macOS 的托管附件文件处理。

use super::{check_running, is_file_digest};
use rustix::{
    fs::{
        self, AtFlags, FileType, Mode, OFlags, RenameFlags, Stat, fstat, fsync, open, openat,
        renameat_with, statat, unlinkat,
    },
    io::Errno,
    process::geteuid,
};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    os::fd::{AsFd, OwnedFd},
    path::{Component, Path},
};

mod artifacts;
pub use artifacts::{ArtifactDirectory, create_private_managed_directory};

#[cfg(target_os = "macos")]
mod macos_permissions;
#[cfg(test)]
#[path = "../../../tests/unit/storage/attachment_gc/unix_files/tests.rs"]
mod tests;

const DIRECTORY_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW);

/// 从已校验的私有目录句柄移除内容寻址的附件。
pub struct UnixAttachmentFiles {
    root: OwnedFd,
    directory: OwnedFd,
}

impl UnixAttachmentFiles {
    pub fn open(data_dir: impl AsRef<Path>) -> io::Result<Self> {
        let root = open_managed_root(data_dir.as_ref())?;
        let root_info = require_private_directory(&root)?;
        let directory = openat(&root, "attachments", DIRECTORY_FLAGS, Mode::empty())?;
        require_entry_name(&root, &directory, "attachments")?;
        if require_private_directory(&directory)?.st_dev != root_info.st_dev {
            return Err(unsafe_path());
        }
        Ok(Self { root, directory })
    }

    /// 读取已校验的同一文件句柄，限制字节数并核对交付给导出器的内容。
    pub fn read_verified(&self, digest: &str, size: usize) -> io::Result<Vec<u8>> {
        if !is_file_digest(digest) {
            return Err(unsafe_path());
        }
        require_private_directory(&self.root)?;
        require_private_directory(&self.directory)?;
        require_entry_name(&self.root, &self.directory, "attachments")?;
        let expected = inspect(&self.directory, digest)?.ok_or(io::ErrorKind::NotFound)?;
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let file = File::from(openat(&self.directory, digest, flags, Mode::empty())?);
        if !same_file(&expected, &fstat(&file)?)
            || usize::try_from(expected.st_size).ok() != Some(size)
        {
            return Err(unsafe_path());
        }
        require_entry_name(&self.directory, &file, digest)?;
        #[cfg(target_os = "macos")]
        macos_permissions::require_no_extended_acl(file.as_fd())?;
        let mut bytes = Vec::new();
        (&file)
            .take((size as u64).saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() != size
            || !same_file(&expected, &fstat(&file)?)
            || format!("{:x}", Sha256::digest(&bytes)) != digest
        {
            return Err(unsafe_path());
        }
        Ok(bytes)
    }

    /// 对经校验的普通文件改名、重验身份、删除。最后同步目录变更后才提交数据库完成状态。
    pub fn remove_verified(&self, digest: &str) -> io::Result<()> {
        self.remove_verified_until(digest, || false)
    }

    pub fn remove_verified_until(
        &self,
        digest: &str,
        mut cancelled: impl FnMut() -> bool,
    ) -> io::Result<()> {
        if !is_file_digest(digest) {
            return Err(unsafe_path());
        }
        check_running(&mut cancelled)?;
        require_private_directory(&self.root)?;
        let directory_info = require_private_directory(&self.directory)?;
        let entry = statat(&self.root, "attachments", AtFlags::SYMLINK_NOFOLLOW)?;
        if directory_info.st_dev != entry.st_dev || directory_info.st_ino != entry.st_ino {
            return Err(unsafe_path());
        }
        let staged_name = format!(".gc-{digest}");
        let staged = inspect(&self.directory, &staged_name)?;
        let source = inspect(&self.directory, digest)?;
        let (file, expected) = match (source, staged) {
            (None, None) => return fsync(&self.directory).map_err(Into::into),
            (Some(_), Some(_)) => return Err(unsafe_path()),
            (None, Some(info)) => (
                verify_file(&self.directory, &staged_name, digest, &info, &mut cancelled)?,
                info,
            ),
            (Some(info), None) => {
                let file = verify_file(&self.directory, digest, digest, &info, &mut cancelled)?;
                check_running(&mut cancelled)?;
                renameat_with(
                    &self.directory,
                    digest,
                    &self.directory,
                    &staged_name,
                    RenameFlags::NOREPLACE,
                )?;
                (file, info)
            }
        };
        check_running(&mut cancelled)?;
        let moved = statat(&self.directory, &staged_name, AtFlags::SYMLINK_NOFOLLOW)?;
        require_entry_name(&self.directory, &file, &staged_name)?;
        if !same_file(&expected, &moved) || !same_file(&expected, &fstat(&file)?) {
            // 有冲突时保留当前候选文件以便诊断。
            return Err(unsafe_path());
        }
        unlinkat(&self.directory, &staged_name, AtFlags::empty())?;
        fsync(&self.directory)?;
        Ok(())
    }
}

fn open_managed_root(data_dir: &Path) -> io::Result<OwnedFd> {
    let path = std::path::absolute(data_dir)?;
    let mut root = open("/resources/storage", DIRECTORY_FLAGS, Mode::empty())?;
    // 逐个父目录处理，避免中间层路径中的符号链接导向其他根目录。
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => root = openat(&root, name, DIRECTORY_FLAGS, Mode::empty())?,
            _ => return Err(unsafe_path()),
        }
    }
    Ok(root)
}

fn require_private_directory(fd: impl AsFd) -> io::Result<Stat> {
    let info = fstat(fd.as_fd())?;
    if info.st_uid != geteuid().as_raw() || info.st_mode & 0o077 != 0 {
        return Err(unsafe_path());
    }
    #[cfg(target_os = "macos")]
    macos_permissions::require_no_extended_acl(fd.as_fd())?;
    Ok(info)
}

fn inspect(directory: &OwnedFd, name: &str) -> io::Result<Option<Stat>> {
    match statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(info) if valid_file(&info) => Ok(Some(info)),
        Ok(_) => Err(unsafe_path()),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn verify_file(
    directory: &OwnedFd,
    name: &str,
    digest: &str,
    expected: &Stat,
    cancelled: &mut impl FnMut() -> bool,
) -> io::Result<File> {
    // NONBLOCK 避免被并发替换成 FIFO 时阻塞；NOFOLLOW 防止打开最终符号链接。
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let mut file = File::from(fs::openat(directory, name, flags, Mode::empty())?);
    require_entry_name(directory, &file, name)?;
    let info = fstat(&file)?;
    if !same_file(expected, &info) {
        return Err(unsafe_path());
    }
    #[cfg(target_os = "macos")]
    macos_permissions::require_no_extended_acl(file.as_fd())?;
    let expected_size = u64::try_from(expected.st_size).map_err(|_| unsafe_path())?;
    let mut hash = Sha256::new();
    let mut bytes = [0_u8; 16 * 1024];
    let mut capped = (&mut file).take(expected_size.saturating_add(1));
    loop {
        check_running(cancelled)?;
        let read = capped.read(&mut bytes)?;
        if read == 0 {
            break;
        }
        hash.update(&bytes[..read]);
    }
    if format!("{:x}", hash.finalize()) != digest {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "attachment digest changed",
        ));
    }
    if !same_file(expected, &fstat(&file)?) {
        return Err(unsafe_path());
    }
    Ok(file)
}

fn valid_file(info: &Stat) -> bool {
    FileType::from_raw_mode(info.st_mode) == FileType::RegularFile
        && info.st_nlink == 1
        && info.st_uid == geteuid().as_raw()
        && info.st_mode & 0o022 == 0
}

fn same_file(before: &Stat, after: &Stat) -> bool {
    valid_file(after)
        && before.st_dev == after.st_dev
        && before.st_ino == after.st_ino
        && before.st_size == after.st_size
        && before.st_mtime == after.st_mtime
        && before.st_mtime_nsec == after.st_mtime_nsec
}

#[cfg(target_os = "linux")]
fn require_entry_name(parent: &impl AsFd, fd: &impl AsFd, expected: &str) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // Linux proc 提供句柄实际名称；容器未挂载 proc 时按父目录实际条目核对。
    let path = std::fs::read_link(format!("/proc/self/fd/{}", fd.as_fd().as_raw_fd()));
    if let Ok(path) = path {
        return check_entry_name(&path, expected);
    }
    let inode = fstat(fd)?.st_ino;
    for entry in fs::Dir::read_from(parent)? {
        let entry = entry?;
        if entry.ino() == inode && entry.file_name().to_bytes() == expected.as_bytes() {
            return Ok(());
        }
    }
    Err(unsafe_path())
}

#[cfg(target_os = "macos")]
fn require_entry_name(_parent: &impl AsFd, fd: &impl AsFd, expected: &str) -> io::Result<()> {
    use std::os::unix::ffi::OsStringExt;
    let native = fs::getpath(fd)?;
    let path = std::path::PathBuf::from(std::ffi::OsString::from_vec(native.into_bytes()));
    check_entry_name(&path, expected)
}

fn check_entry_name(path: &Path, expected: &str) -> io::Result<()> {
    // 大小写不敏感卷上的近似拼写不能作为删除目标。
    if path.file_name() != Some(std::ffi::OsStr::new(expected)) {
        return Err(unsafe_path());
    }
    Ok(())
}

fn unsafe_path() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "attachment path identity could not be verified",
    )
}
