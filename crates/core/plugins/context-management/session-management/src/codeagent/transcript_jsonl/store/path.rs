//! JSONL 后端的转录定位（`TranscriptStoreBackend::transcript_path`）：只读地回答「这个会话的主转录
//! 文件在哪」，不采纳既有文件、不修复末尾半行、不建文件，因此也不取迁移锁。
//!
//! 定位链与读路径（`JsonlStore::locate_session_for_read`）共用 `locate_existing_transcript`，
//! 保证这里给出的路径就是之后读写实际使用的路径；区别只在扫到尚未登记的既有文件时这里不采纳。
//! 盘上与内存里都没有时按 `create_transcripts` 的落点规则推导**将要**落盘的路径——调用方须给出
//! 工作目录，且持久化处于开启状态（关闭持久化时文件永远不会创建，只能定位盘上已有的旧转录）。

use std::path::{Path, PathBuf};

use context_management_contracts::transcript::transcript::TranscriptError;
use core_contracts::SessionId;

use super::{ExistingTranscript, JsonlStore};
use crate::codeagent::transcript_jsonl::layout::validate_session_id;

impl JsonlStore {
    /// `transcript_path` 的主体：先校验 ID，再做只读定位。
    pub(super) async fn transcript_path_inner(
        &self,
        session_id: &SessionId,
        working_directory: Option<&Path>,
        parent_session_id: Option<&SessionId>,
    ) -> Result<Option<PathBuf>, TranscriptError> {
        validate_session_id(session_id)?;
        if let Some(parent) = parent_session_id {
            validate_session_id(parent)?;
        }
        Ok(self.locate_transcript_path(session_id, working_directory, parent_session_id))
    }

    /// 只读定位：与读路径共用同一条链（登记项 → 正面结果缓存 → 全局扫描，但不采纳），都没有时
    /// 按 `create_transcripts` 的落点规则推导将要落盘的路径（仅持久化开启时）。
    fn locate_transcript_path(
        &self,
        session_id: &SessionId,
        working_directory: Option<&Path>,
        parent_session_id: Option<&SessionId>,
    ) -> Option<PathBuf> {
        if self.is_deleted(session_id) {
            return None;
        }
        match self.locate_existing_transcript(session_id) {
            // 盘上扫到的文件（含别的项目目录里的同 ID 转录，R36）就是之后读写实际使用的落点。
            Some(ExistingTranscript::Known(file) | ExistingTranscript::Unregistered(file)) => {
                Some(file)
            }
            // 关闭持久化时后端不建文件：只能定位盘上已有的旧转录，不能推导将来也不会出现的路径。
            None if !self.cfg.persistence_enabled => None,
            None => working_directory
                .map(|cwd| self.locate_or_derive(session_id, cwd, parent_session_id).0),
        }
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/codeagent/transcript_jsonl/store/path/tests.rs"]
mod tests;
