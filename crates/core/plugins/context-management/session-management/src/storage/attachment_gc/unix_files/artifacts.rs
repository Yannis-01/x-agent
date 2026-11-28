//! Linux 与 macOS 的产物写入和证据查询都固定在私有目录句柄内。

use super::*;
use crate::storage::attachment_gc::ArtifactPublicationError;
use std::{io::Write, os::unix::fs::DirBuilderExt};

pub struct ArtifactDirectory {
    root: OwnedFd,
    directory: OwnedFd,
}

pub fn create_private_managed_directory(path: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

impl ArtifactDirectory {
    pub fn open(data_dir: &Path) -> io::Result<Self> {
        Self::open_directory(data_dir, true)
    }

    pub fn open_existing(data_dir: &Path) -> io::Result<Self> {
        Self::open_directory(data_dir, false)
    }

    fn open_directory(data_dir: &Path, create: bool) -> io::Result<Self> {
        let root = open_managed_root(data_dir)?;
        require_private_directory(&root)?;
        if create {
            match fs::mkdirat(&root, "artifacts", Mode::RUSR | Mode::WUSR | Mode::XUSR) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(error) => return Err(error.into()),
            }
        }
        let directory = openat(&root, "artifacts", DIRECTORY_FLAGS, Mode::empty())?;
        let this = Self { root, directory };
        this.validate()?;
        Ok(this)
    }

    pub fn save(
        &self,
        id: &str,
        content: &[u8],
        before_publish: impl FnOnce() -> io::Result<()>,
    ) -> Result<(), ArtifactPublicationError> {
        self.save_with_permit(id, content, before_publish)
    }

    /// 最终发布前获取调用方许可，并持有到重命名和目录同步完成。
    pub fn save_with_permit<T>(
        &self,
        id: &str,
        content: &[u8],
        before_publish: impl FnOnce() -> io::Result<T>,
    ) -> Result<(), ArtifactPublicationError> {
        let name = artifact_name(id)?;
        self.validate()?;
        let stage = format!(".pending-{id}");
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut file = File::from(
            openat(&self.directory, &stage, flags, Mode::RUSR | Mode::WUSR).map_err(|error| {
                if error == Errno::EXIST {
                    // 同一调用的暂存位置已被占用，不能确认是否遗留正文。
                    return ArtifactPublicationError::Uncertain(error.into());
                }
                ArtifactPublicationError::NotPublished(error.into())
            })?,
        );
        let result: Result<T, ArtifactPublicationError> = (|| {
            file.write_all(content)?;
            file.sync_all()?;
            let permit = before_publish()?;
            self.validate()?;
            let entry = statat(&self.directory, &stage, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(io::Error::from)?;
            if !same_file(&entry, &fstat(&file).map_err(io::Error::from)?) {
                return Err(unsafe_path().into());
            }
            renameat_with(
                &self.directory,
                &stage,
                &self.directory,
                &name,
                RenameFlags::NOREPLACE,
            )
            .map_err(|error| ArtifactPublicationError::Uncertain(error.into()))?;
            Ok(permit)
        })();
        let _permit = match result {
            Ok(permit) => permit,
            Err(error) => {
                let clean = self.discard_staged(&stage, &file);
                if matches!(error, ArtifactPublicationError::NotPublished(_)) {
                    clean.map_err(ArtifactPublicationError::Uncertain)?;
                }
                return Err(error);
            }
        };
        fsync(&self.directory)
            .map_err(|error| ArtifactPublicationError::Uncertain(error.into()))?;
        Ok(())
    }

    fn discard_staged(&self, stage: &str, file: &File) -> io::Result<()> {
        // 只有同一份暂存正文仍在原位且无其他链接时，才能确认清理完成。
        let entry = statat(&self.directory, stage, AtFlags::SYMLINK_NOFOLLOW)?;
        let opened = fstat(file)?;
        if !same_file(&entry, &opened) || opened.st_nlink != 1 {
            return Err(unsafe_path());
        }
        unlinkat(&self.directory, stage, AtFlags::empty())?;
        fsync(&self.directory)?;
        Ok(())
    }

    pub fn matches(&self, id: &str, digest: &str, max_bytes: usize) -> io::Result<bool> {
        Ok(self.read_bounded(id, max_bytes)?.is_some_and(|bytes| {
            bytes.len() <= max_bytes && format!("{:x}", Sha256::digest(bytes)) == digest
        }))
    }

    /// 从已固定的私有目录返回经摘要核对的同一份字节。
    pub fn read_verified(&self, id: &str, digest: &str, max_bytes: usize) -> io::Result<Vec<u8>> {
        let bytes = self
            .read_bounded(id, max_bytes)?
            .ok_or(io::ErrorKind::NotFound)?;
        if bytes.len() > max_bytes || format!("{:x}", Sha256::digest(&bytes)) != digest {
            return Err(unsafe_path());
        }
        Ok(bytes)
    }

    fn read_bounded(&self, id: &str, max_bytes: usize) -> io::Result<Option<Vec<u8>>> {
        let name = artifact_name(id)?;
        self.validate()?;
        let Some(expected) = inspect(&self.directory, &name)? else {
            return Ok(None);
        };
        if u64::try_from(expected.st_size).map_err(|_| unsafe_path())? > max_bytes as u64 {
            return Ok(None);
        }
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let mut file = File::from(openat(&self.directory, &name, flags, Mode::empty())?);
        require_entry_name(&self.directory, &file, &name)?;
        if !same_file(&expected, &fstat(&file)?) {
            return Err(unsafe_path());
        }
        #[cfg(target_os = "macos")]
        macos_permissions::require_no_extended_acl(file.as_fd())?;
        let mut bytes = Vec::new();
        (&mut file)
            .take(max_bytes.saturating_add(1) as u64)
            .read_to_end(&mut bytes)?;
        let current = statat(&self.directory, &name, AtFlags::SYMLINK_NOFOLLOW)?;
        if !same_file(&expected, &fstat(&file)?) || !same_file(&expected, &current) {
            return Err(unsafe_path());
        }
        Ok(Some(bytes))
    }

    /// 通过已固定的目录改名，再核验原文件身份，避免误删替换内容。
    pub fn remove_verified(
        &self,
        id: &str,
        digest: &str,
        max_bytes: usize,
        mut cancelled: impl FnMut() -> bool,
    ) -> io::Result<()> {
        check_running(&mut cancelled)?;
        let name = artifact_name(id)?;
        if !is_file_digest(digest) {
            return Err(unsafe_path());
        }
        self.validate()?;
        let stage = format!(".gc-{name}");
        let source = inspect(&self.directory, &name)?;
        let staged = inspect(&self.directory, &stage)?;
        let (expected, opened_name, needs_rename) = match (source, staged) {
            (None, None) => return fsync(&self.directory).map_err(Into::into),
            (Some(entry), None) => (entry, name.as_str(), true),
            (None, Some(entry)) => (entry, stage.as_str(), false),
            (Some(_), Some(_)) => return Err(unsafe_path()),
        };
        if u64::try_from(expected.st_size).map_err(|_| unsafe_path())? > max_bytes as u64 {
            return Err(unsafe_path());
        }
        let file = verify_file(
            &self.directory,
            opened_name,
            digest,
            &expected,
            &mut cancelled,
        )?;
        check_running(&mut cancelled)?;
        self.validate()?;
        if needs_rename {
            renameat_with(
                &self.directory,
                &name,
                &self.directory,
                &stage,
                RenameFlags::NOREPLACE,
            )?;
        }
        check_running(&mut cancelled)?;
        let entry = statat(&self.directory, &stage, AtFlags::SYMLINK_NOFOLLOW)?;
        require_entry_name(&self.directory, &file, &stage)?;
        if !same_file(&expected, &entry) || !same_file(&expected, &fstat(&file)?) {
            return Err(unsafe_path());
        }
        unlinkat(&self.directory, &stage, AtFlags::empty())?;
        fsync(&self.directory)?;
        Ok(())
    }

    fn validate(&self) -> io::Result<()> {
        let root = require_private_directory(&self.root)?;
        let info = require_private_directory(&self.directory)?;
        let entry = statat(&self.root, "artifacts", AtFlags::SYMLINK_NOFOLLOW)?;
        if info.st_dev != root.st_dev || info.st_dev != entry.st_dev || info.st_ino != entry.st_ino
        {
            return Err(unsafe_path());
        }
        require_entry_name(&self.root, &self.directory, "artifacts")
    }
}

fn artifact_name(id: &str) -> io::Result<String> {
    if !is_file_digest(id) {
        return Err(unsafe_path());
    }
    Ok(format!("{id}.txt"))
}
