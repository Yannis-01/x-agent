//! 由用户选择归档路径，使用同目录暂存文件无覆盖地发布。

use super::CliResult;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(super) struct ExportDestination {
    parent: PathBuf,
    path: PathBuf,
}

impl ExportDestination {
    pub(super) fn new(selected: &Path) -> CliResult<Self> {
        let name = selected
            .file_name()
            .ok_or("Choose a ZIP destination file.")?;
        let parent = selected
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        if !parent.is_dir() {
            return Err("The destination parent must be a directory.".into());
        }
        let path = parent.join(name);
        match fs::symlink_metadata(&path) {
            Ok(_) => return Err("The export destination already exists.".into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(Self { parent, path })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn publish(self, archive: &[u8]) -> CliResult<()> {
        if self.parent.canonicalize()? != self.parent || !self.parent.is_dir() {
            return Err("The export destination directory changed after confirmation.".into());
        }
        let mut staged = tempfile::NamedTempFile::new_in(&self.parent)?;
        staged.write_all(archive)?;
        staged.as_file().sync_all()?;
        // 即使等待用户确认或下载期间创建了同名文件，也保留原文件。
        staged
            .persist_noclobber(self.path)
            .map_err(|error| error.error)?;
        Ok(())
    }
}
