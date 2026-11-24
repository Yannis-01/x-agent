//! Windows 产物文件同样要求私有 ACL，并通过父目录句柄打开证据。

use super::*;
use crate::attachment_gc::ArtifactPublicationError;
use std::io::Write;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_WRITE_THROUGH, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};

pub struct ArtifactDirectory {
    root: File,
    directory: File,
    path: PathBuf,
}

/// 创建只允许当前用户、SYSTEM 和本机管理员访问的新目录。既有目录的 ACL 保持原样。
pub fn create_private_managed_directory(path: &Path) -> io::Result<()> {
    acl::create_private_directory(path)
}

impl ArtifactDirectory {
    pub fn open(data_dir: &Path) -> io::Result<Self> {
        Self::open_directory(data_dir, true)
    }

    pub fn open_existing(data_dir: &Path) -> io::Result<Self> {
        Self::open_directory(data_dir, false)
    }

    fn open_directory(data_dir: &Path, create: bool) -> io::Result<Self> {
        let (root, root_path) = open_private_root(data_dir)?;
        let path = root_path.join("artifacts");
        if create {
            match create_private_managed_directory(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        let directory = relative_open(&root, OsStr::new("artifacts"), EntryKind::Attachments)?
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let this = Self {
            root,
            directory,
            path,
        };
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

    /// 最终发布前获取调用方许可，并持有到写穿重命名和文件同步完成。
    pub fn save_with_permit<T>(
        &self,
        id: &str,
        content: &[u8],
        before_publish: impl FnOnce() -> io::Result<T>,
    ) -> Result<(), ArtifactPublicationError> {
        let name = artifact_name(id)?;
        self.validate()?;
        // 同一私有目录内准备文件，路径固定在禁止删除共享的已核对句柄上。
        // 使用普通文件，避免 FILE_ATTRIBUTE_TEMPORARY 让写入长期留在缓存中。
        let mut file = tempfile::Builder::new().make_in(&self.path, |path| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .custom_flags(FILE_FLAG_WRITE_THROUGH)
                .open(path)
        })?;
        let prepared: io::Result<T> = (|| {
            acl::require_private_owner(file.as_file())?;
            file.write_all(content)?;
            file.as_file().sync_all()?;
            let permit = before_publish()?;
            self.validate()?;
            Ok(permit)
        })();
        require_staging_path(&mut file).map_err(ArtifactPublicationError::Uncertain)?;
        let _permit = match prepared {
            Ok(permit) => permit,
            Err(error) => {
                // Drop 会丢弃删除失败。只有显式删除暂存文件成功才关闭调用意图。
                file.close().map_err(ArtifactPublicationError::Uncertain)?;
                return Err(ArtifactPublicationError::NotPublished(error));
            }
        };
        let destination = self.path.join(name);
        if let Err(error) = move_write_through(file.path(), &destination) {
            // 写穿改名报错时可能已更改目录项。只有随机路径仍指向原对象时才清理。
            let _ = require_staging_path(&mut file);
            return Err(ArtifactPublicationError::Uncertain(error));
        }
        // 改名成功后原随机路径已释放，不再通过该路径执行 Drop 清理。
        file.disable_cleanup(true);
        let published = file.as_file();
        if final_path(published).map_err(ArtifactPublicationError::Uncertain)? != destination
            || require_kind(published, false)
                .map_err(ArtifactPublicationError::Uncertain)?
                .nNumberOfLinks
                != 1
        {
            return Err(ArtifactPublicationError::Uncertain(unsafe_path()));
        }
        published
            .sync_all()
            .map_err(ArtifactPublicationError::Uncertain)
    }

    pub fn matches(&self, id: &str, digest: &str, max_bytes: usize) -> io::Result<bool> {
        let name = artifact_name(id)?;
        self.validate()?;
        let Some(mut file) = relative_open(&self.directory, OsStr::new(&name), EntryKind::File)?
        else {
            return Ok(false);
        };
        self.matches_file(&mut file, &name, digest, max_bytes)
    }

    /// 导出持有只读句柄，返回经路径、身份和摘要核对的同一份字节。
    pub fn read_verified(&self, id: &str, digest: &str, max_bytes: usize) -> io::Result<Vec<u8>> {
        let name = artifact_name(id)?;
        self.validate()?;
        let mut file = relative_open(&self.directory, OsStr::new(&name), EntryKind::ReadFile)?
            .ok_or(io::ErrorKind::NotFound)?;
        let bytes = self.read_file(&mut file, &name, max_bytes)?;
        if bytes.len() > max_bytes || format!("{:x}", Sha256::digest(&bytes)) != digest {
            return Err(unsafe_path());
        }
        Ok(bytes)
    }

    /// 文件经确认后才改名。中断后重新打开隔离文件并核验内容。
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
        let staged_name = format!(".gc-{name}");
        let source = relative_open(&self.directory, OsStr::new(&name), EntryKind::File)?;
        let staged = relative_open(&self.directory, OsStr::new(&staged_name), EntryKind::File)?;
        let (mut file, opened_name, needs_rename) = match (source, staged) {
            (None, None) => return Ok(()),
            (Some(file), None) => (file, name, true),
            (None, Some(file)) => (file, staged_name.clone(), false),
            (Some(_), Some(_)) => return Err(unsafe_path()),
        };
        if !self.matches_file(&mut file, &opened_name, digest, max_bytes)? {
            return Err(unsafe_path());
        }
        check_running(&mut cancelled)?;
        self.validate()?;
        if needs_rename {
            rename::without_replace(&file, &self.directory, &staged_name)?;
        }
        check_running(&mut cancelled)?;
        remove_file(file)
    }

    fn matches_file(
        &self,
        file: &mut File,
        name: &str,
        digest: &str,
        max_bytes: usize,
    ) -> io::Result<bool> {
        let bytes = self.read_file(file, name, max_bytes)?;
        Ok(bytes.len() <= max_bytes && format!("{:x}", Sha256::digest(bytes)) == digest)
    }

    fn read_file(&self, file: &mut File, name: &str, max_bytes: usize) -> io::Result<Vec<u8>> {
        let info = require_kind(file, false)?;
        if info.nNumberOfLinks != 1
            || final_path(file)?.as_os_str() != self.path.join(name).as_os_str()
        {
            return Err(unsafe_path());
        }
        acl::require_private_owner(file)?;
        let mut bytes = Vec::new();
        file.take(max_bytes.saturating_add(1) as u64)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn validate(&self) -> io::Result<()> {
        require_kind(&self.root, true)?;
        require_kind(&self.directory, true)?;
        acl::require_private_owner(&self.root)?;
        acl::require_private_owner(&self.directory)?;
        if final_path(&self.directory)?.as_os_str() != self.path.as_os_str()
            || final_path(&self.root)?.join("artifacts").as_os_str() != self.path.as_os_str()
        {
            return Err(unsafe_path());
        }
        Ok(())
    }
}

fn require_staging_path(file: &mut tempfile::NamedTempFile) -> io::Result<()> {
    match final_path(file.as_file()) {
        Ok(path) if path.as_os_str() == file.path().as_os_str() => Ok(()),
        outcome => {
            // 路径被替换时不能发布或清理后来占用它的文件。
            file.disable_cleanup(true);
            Err(outcome.err().unwrap_or_else(unsafe_path))
        }
    }
}

fn move_write_through(source: &Path, destination: &Path) -> io::Result<()> {
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let source = wide(source);
    let destination = wide(destination);
    // 同目录原子改名只请求 WRITE_THROUGH。禁止覆盖、跨卷复制或延迟到重启。
    // 两个由私有目录生成的路径均以 NUL 结尾，并存活到系统调用返回。
    let moved = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn artifact_name(id: &str) -> io::Result<String> {
    if !is_file_digest(id) {
        return Err(unsafe_path());
    }
    Ok(format!("{id}.txt"))
}
