mod memory_files;
pub use memory_files::MEMORY_FILES;
mod memory_files_delete;
pub use memory_files_delete::MEMORY_FILES_DELETE;
pub const CONTRACTS: &[&crate::Contract] = &[&MEMORY_FILES, &MEMORY_FILES_DELETE];
