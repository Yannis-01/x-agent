//! 只从同一已验签的原生包派生迁移目标。

use crate::executor::WorkerProcessError;
use plugin_framework_contracts::plugin_management::{PackageView, StateMigration};
use sha2::{Digest, Sha256};

pub(super) fn target(
    package: &dyn PackageView,
) -> Result<Option<(String, String)>, WorkerProcessError> {
    let manifest = &package.plugin().manifest;
    if manifest.state_migration == StateMigration::None {
        return Ok(None);
    }
    // 旧包可声明 Schema 路径但未签入实际文件。这样的路径不能作为迁移目标。
    let (_, bytes) = package
        .files()
        .find(|(path, _)| *path == manifest.state_schema)
        .filter(|(_, bytes)| (1..=64 * 1024).contains(&bytes.len()))
        .ok_or(WorkerProcessError::HostConfiguration)?;
    Ok(Some((
        package.package_sha256().to_owned(),
        format!("{:x}", Sha256::digest(bytes)),
    )))
}
