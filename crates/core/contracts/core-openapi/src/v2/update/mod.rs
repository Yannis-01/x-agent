mod update_check;
pub use update_check::UPDATE_CHECK;
mod update_download;
pub use update_download::UPDATE_DOWNLOAD;
mod update_install;
pub use update_install::UPDATE_INSTALL;
/// V2 契约目录收录的版本检查、下载与安装操作。
pub const CONTRACTS: &[&crate::Contract] = &[&UPDATE_CHECK, &UPDATE_DOWNLOAD, &UPDATE_INSTALL];
