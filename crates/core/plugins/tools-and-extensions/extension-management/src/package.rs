use crate::{PluginRouter, RouteError, TrustedKeyRing};
pub use agent_plugin_package::{
    MAX_ZIP_PACKAGE_BYTES, VerifiedPluginPackage, ZipPackageError, verify_zip_package,
    zip_signing_payload,
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PackageRegistrationError {
    #[error(transparent)]
    Package(#[from] ZipPackageError),
    #[error(transparent)]
    Catalog(#[from] RouteError),
}

impl PluginRouter {
    /// 校验本地包及宿主兼容性后登记内存目录，持久化包目录和审计由安装流程负责。
    pub fn register_signed_package(
        &mut self,
        bytes: &[u8],
        trust_root: &TrustedKeyRing,
    ) -> Result<VerifiedPluginPackage, PackageRegistrationError> {
        let package = verify_zip_package(bytes, trust_root)?;
        self.register_verified_package(&package)?;
        Ok(package)
    }
}
