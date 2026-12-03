//! session-meta-cwd 的数据结构与错误类型。

use crate::session::SessionResponse;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct CwdChange {
    pub session: SessionResponse,
    pub previous_directory: PathBuf,
    pub directory: PathBuf,
    pub trusted: bool,
}

#[derive(Clone, Debug)]
pub enum CwdError {
    InvalidDirectory(PathBuf),
    NotTrusted(PathBuf),
    NotFound,
    Migration(String),
}
