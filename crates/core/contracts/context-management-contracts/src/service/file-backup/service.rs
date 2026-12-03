//! file-backup 的Cordis 服务句柄。

use crate::session::file_backup::FileBackupApi;
use cordis_rs::Service;

pub struct FileBackupService {
    pub api: Box<dyn FileBackupApi>,
}

impl Service for FileBackupService {
    const NAME: &'static str = "codeagent.context.file-backup";
}
