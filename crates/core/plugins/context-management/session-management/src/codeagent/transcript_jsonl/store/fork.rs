//! fork 能力的 JSONL 实现：clone 复制上下文、branch 只写基线指针。
//!
//! # 两种形态
//! - **clone**：目标文件自包含。`full=true` 复制源文件全部原始记录（内容、op 与元数据均保留）；
//!   `full=false` 从最后一个压缩边界开始复制：边界的边界消息与摘要作为头部内容条目落盘
//!   （见 [`fork_tail_from_compact`]），边界之后的记录（含 op）原样保留，压缩前的历史不进入
//!   精简拷贝。
//! - **branch**：目标文件只有一行基线指针（它同时声明格式版本）
//!   `{"type":"branch","parentSessionId":…,"parentRevision":N}`，读取时由
//!   [`super::branch`] 先回放父会话基线。
//!
//! # 登记
//! 目标文件写完后立即登记目标会话的转录位置，因此随后的 `create_transcripts`（会话创建时调用）
//! 会沿用该文件而不是另外新建；`AgentFile` 形态把文件放进**源会话目录**的 `subagents/`
//! （`{project_dir}/{source_session_id}/subagents/agent-{agent_id}.jsonl`），文件名用的是子会话
//! 标识（子代理标识就是子会话标识）。
//!
//! 源会话只读：本流程不写源文件、不改源会话状态。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use context_management_contracts::transcript::transcript::{
    EntryRecord, EntryValue, Revision, TranscriptError,
};
use context_management_contracts::transcript::{
    TranscriptForkContent, TranscriptForkLocation, TranscriptForkReport, TranscriptForkRequest,
};
use core_contracts::SessionId;
use serde_json::Value;
use tokio::task::spawn_blocking;

use super::super::format::last_compact_index;
use super::super::format::{
    FORMAT, FORMAT_VERSION, INTERNAL_MESSAGE_COUNT, RecordKind, branch_entry, encode_line,
    entry_message_count, record_kind,
};
use super::super::layout::TRANSCRIPT_SUFFIX;
use super::super::layout::{validate_agent_id, validate_session_id};
use super::super::write_engine::create_private_dir_all;
use super::{
    JsonlStore, LOG_TARGET, SUBAGENTS_DIR, SessionState, delete_fenced, io_error, unavailable,
    unsupported_format,
};

impl JsonlStore {
    /// fork 能力的业务实现；语义见 [`TranscriptForkApi::fork_transcript`]。
    pub(crate) async fn fork_transcript_inner(
        &self,
        request: TranscriptForkRequest,
    ) -> Result<TranscriptForkReport, TranscriptError> {
        let TranscriptForkRequest {
            source_session_id,
            target_session_id,
            location,
            content,
        } = request;
        validate_session_id(&source_session_id)?;
        validate_session_id(&target_session_id)?;
        if let TranscriptForkLocation::AgentFile { agent_id } = &location {
            validate_agent_id(agent_id)?;
        }
        if self.is_deleted(&target_session_id) {
            return Err(delete_fenced(&target_session_id));
        }
        if self.registered(&target_session_id).is_some() {
            return Err(conflict(
                &target_session_id,
                "target session is already registered",
            ));
        }
        // 源会话：读路径定位（未登记则采纳既有文件），再按 branch 语义解析出完整基线。
        let Some(source_file) = self.locate_session_for_read(&source_session_id).await else {
            return Err(unavailable(&source_session_id));
        };
        let source_loaded = self.cache.load(&source_file).await;
        if source_loaded.read_failed {
            return Err(io_error(
                &source_session_id,
                "transcript read failed; refusing to fork",
            ));
        }
        if !source_loaded.records.is_empty() && source_loaded.format != Some(FORMAT_VERSION) {
            return Err(unsupported_format(&source_session_id, source_loaded.format));
        }
        let resolved: std::borrow::Cow<'_, [EntryRecord]> = if source_loaded.branch().is_some() {
            std::borrow::Cow::Owned(
                self.resolve_branch_baseline(&source_session_id, &source_loaded)
                    .await,
            )
        } else {
            std::borrow::Cow::Borrowed(&source_loaded.records)
        };
        let source_next = next_revision(resolved.as_ref());
        let Some(source_state) = self.registered(&source_session_id) else {
            return Err(unavailable(&source_session_id));
        };
        let (path, dir) = self.target_paths(
            &source_session_id,
            &source_state.dir,
            &target_session_id,
            &location,
        );
        if path.exists() {
            return Err(conflict(
                &target_session_id,
                "target transcript already exists",
            ));
        }
        let (bytes, copied_records, baseline_revision) = build_content(
            &content,
            resolved.as_ref(),
            &source_session_id,
            &target_session_id,
            source_next,
        )?;
        if let Err(error) = write_new_transcript(path.clone(), bytes).await {
            // 写失败可能留下半截文件：目标未登记，直接清掉，避免下次同名 fork 撞「已存在」。
            let _ = std::fs::remove_file(&path);
            return Err(io_error(&target_session_id, error));
        }
        self.register_forked_session(&target_session_id, path.clone(), dir);
        self.cache.invalidate(&path);
        agent_telemetry::event!(Info, "transcript_forked");
        tracing::info!(
            target: LOG_TARGET,
            source_session_id = source_session_id.as_str(),
            target_session_id = target_session_id.as_str(),
            records = copied_records,
            baseline_revision,
            "transcript_forked"
        );
        Ok(TranscriptForkReport {
            session_id: target_session_id,
            path,
            copied_records,
            baseline_revision,
        })
    }

    /// 由源会话目录推导目标文件与会话目录。
    fn target_paths(
        &self,
        source_session_id: &SessionId,
        source_dir: &Path,
        target_session_id: &SessionId,
        location: &TranscriptForkLocation,
    ) -> (PathBuf, PathBuf) {
        let project_dir = source_dir.parent().unwrap_or(source_dir).to_path_buf();
        // 目标会话自己的目录：放它派生的子代理转录。
        let dir = project_dir.join(target_session_id.as_str());
        let path = match location {
            TranscriptForkLocation::SessionFile => {
                project_dir.join(format!("{}{TRANSCRIPT_SUFFIX}", target_session_id.as_str()))
            }
            TranscriptForkLocation::AgentFile { agent_id } => project_dir
                .join(source_session_id.as_str())
                .join(SUBAGENTS_DIR)
                .join(format!("agent-{agent_id}{TRANSCRIPT_SUFFIX}")),
        };
        (path, dir)
    }

    /// 登记目标会话的转录位置，使后续 `create_transcripts` / `append_entry` 落在该文件上。
    fn register_forked_session(&self, session_id: &SessionId, file: PathBuf, dir: PathBuf) {
        let state = Arc::new(SessionState::new(file.clone(), dir));
        match self.sessions.lock() {
            Ok(mut sessions) => {
                sessions.insert(session_id.clone(), state);
            }
            Err(poisoned) => {
                poisoned.into_inner().insert(session_id.clone(), state);
            }
        }
        match self.path_cache.lock() {
            Ok(mut cache) => {
                cache.insert(session_id.clone(), file);
            }
            Err(poisoned) => {
                poisoned.into_inner().insert(session_id.clone(), file);
            }
        }
    }
}

/// 组装目标文件内容：返回 `(文件字节, 复制记录数, 目标写入侧起始修订号)`。
fn build_content(
    content: &TranscriptForkContent,
    records: &[EntryRecord],
    source_session_id: &SessionId,
    target_session_id: &SessionId,
    source_next: Revision,
) -> Result<(Vec<u8>, u64, Revision), TranscriptError> {
    let mut bytes: Vec<u8> = Vec::new();
    match content {
        TranscriptForkContent::Branch { cut } => {
            // 基线边界不能超过源会话当前修订，否则父会话后续新增的记录会被误当成基线。
            let cut = (*cut).min(source_next);
            bytes.extend(encode_line(&branch_entry(source_session_id.as_str(), cut)));
            Ok((bytes, 0, cut))
        }
        TranscriptForkContent::Clone { full, cut } => {
            let entries = clone_entries(records, *full, *cut, target_session_id)?;
            let copied = u64::try_from(entries.len()).unwrap_or(u64::MAX);
            let mut message_count = 0_u64;
            for (index, mut entry) in entries.into_iter().enumerate() {
                message_count = message_count.saturating_add(entry_message_count(&entry));
                if let Some(fields) = entry.as_object_mut() {
                    // 目标文件的第一条条目声明格式版本（克隆文件不复制源文件的 init 条目）。
                    if index == 0 {
                        fields.insert(FORMAT.to_owned(), Value::from(FORMAT_VERSION));
                    }
                    // 按目标文件自身记录序重算累积消息数，避免沿用源文件（或旧版本）的值。
                    fields.insert(
                        INTERNAL_MESSAGE_COUNT.to_owned(),
                        Value::from(message_count),
                    );
                }
                bytes.extend(encode_line(&entry));
            }
            // 复制出来的记录按下标重新编号（不写内部修订号），写入侧从复制条数续号。
            Ok((bytes, copied, copied))
        }
    }
}

/// 选出要写进 clone 目标文件的条目：`full` 用全部原始记录，否则以压缩边界为起点。
fn clone_entries(
    records: &[EntryRecord],
    full: bool,
    cut: Option<Revision>,
    target_session_id: &SessionId,
) -> Result<Vec<EntryValue>, TranscriptError> {
    let source = if full {
        records.to_vec()
    } else {
        fork_tail_from_compact(records)
    };
    Ok(source
        .into_iter()
        // 基线指针不复制：它只属于源文件，目标文件自己写。
        .filter(|record| {
            matches!(
                record_kind(&record.entry),
                Some(RecordKind::Message | RecordKind::Op | RecordKind::Metadata)
            )
        })
        .filter(|record| !super::branch::is_init_entry(&record.entry))
        .filter(|record| cut.is_none_or(|cut| record.revision <= cut))
        .map(|record| {
            let mut entry = record.entry;
            rewrite_session_id(&mut entry, target_session_id);
            entry
        })
        .collect())
}

/// 把条目里的会话 ID 改写为目标会话：顶层 `sessionId`、`message.sessionId`，以及
/// `op.with` 内联条目里同名的两处（压缩边界 op 把边界消息与摘要内联在 `with` 中）。
fn rewrite_session_id(entry: &mut EntryValue, target_session_id: &SessionId) {
    let Value::Object(fields) = entry else {
        return;
    };
    let target = Value::String(target_session_id.as_str().to_owned());
    for key in ["sessionId", "session_id"] {
        if fields.contains_key(key) {
            fields.insert(key.to_owned(), target.clone());
        }
    }
    if let Some(message) = fields.get_mut("message").and_then(Value::as_object_mut)
        && message.contains_key("sessionId")
    {
        message.insert("sessionId".to_owned(), target.clone());
    }
    if let Some(with) = fields
        .get_mut("op")
        .and_then(Value::as_object_mut)
        .and_then(|op| op.get_mut("with"))
        .and_then(Value::as_array_mut)
    {
        for inline in with {
            rewrite_session_id(inline, target_session_id);
        }
    }
}

/// 源会话的下一条待分配修订号（分支指针不占号）。
fn next_revision(records: &[EntryRecord]) -> Revision {
    records
        .iter()
        .filter(|record| record_kind(&record.entry) != Some(RecordKind::Branch))
        .map(|record| record.revision)
        .max()
        .map_or(0, |revision| revision.saturating_add(1))
}

/// 新建目标文件：目录按平台私有权限创建，文件以独占方式创建（已存在即失败）。
async fn write_new_transcript(path: PathBuf, bytes: Vec<u8>) -> std::io::Result<()> {
    use std::io::Write;
    spawn_blocking(move || {
        if let Some(dir) = path.parent() {
            create_private_dir_all(dir)?;
        }
        let mut file = super::repair::open_session_file(&path, true)?;
        file.write_all(&bytes)?;
        file.flush()
    })
    .await
    .unwrap_or_else(|error| Err(std::io::Error::other(format!("fork task failed: {error}"))))
}

/// fork 目标已存在（会话已登记或文件已落盘）。
fn conflict(session_id: &SessionId, reason: &str) -> TranscriptError {
    TranscriptError::BackendError {
        session_id: session_id.as_str().to_owned(),
        reason: reason.to_owned(),
    }
}

/// fork 复制用的「从压缩边界开始」片段：边界条目原样保留，边界之后的记录也原样保留。
///
/// 压缩边界是一条 `compact` op：它的 `with` 内联了边界消息与摘要。新转录以这条 op 开头，视图
/// 重放走「文件首条 op 只追加」的分支，把 `with` 落进视图——新会话的视图因此从压缩边界开始，
/// 摘要还在。不要把 `with` 拆成独立的内容条目：`compact_boundary` 在读取侧按条目 `subtype`
/// 归类为边界条目而不是消息条目，拆开会让边界与摘要排到视图末尾。
fn fork_tail_from_compact(records: &[EntryRecord]) -> Vec<EntryRecord> {
    let Some(index) = last_compact_index(records) else {
        return records.to_vec();
    };
    let mut tail = records[index..].to_vec();
    // 区间端点指向源会话里被压缩掉的记录，新文件没有对应条目：一并清掉，
    // 既避免把压缩前的 uuid 带进新转录，也让后续写入不会再引用源会话的锚点。
    // 新形态的区间端点平铺在条目顶层；升级前的写法放在 `op` 对象里，两种都要清。
    if let Some(head) = tail.first_mut()
        && let Value::Object(fields) = &mut head.entry
    {
        fields.remove("from");
        fields.remove("to");
        if let Some(op) = fields.get_mut("op").and_then(Value::as_object_mut) {
            op.remove("from");
            op.remove("to");
        }
    }
    tail
}
