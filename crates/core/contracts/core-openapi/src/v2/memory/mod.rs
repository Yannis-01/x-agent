mod memory_files;
pub use memory_files::MEMORY_FILES;
mod memory_files_delete;
pub use memory_files_delete::MEMORY_FILES_DELETE;
/// V2 契约目录收录的项目记忆文件管理操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[&MEMORY_FILES, &MEMORY_FILES_DELETE];
