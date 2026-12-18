//! 测试用的假兼容插槽：按会话登记翻译结果，记录翻译与交接调用，并可模拟交接成功、拒绝或失败。
//! 克隆共享同一份状态，供 `codeagent_transcript_compat*` 系列集成测试使用。

use std::collections::HashMap;
use std::fs;
use std::future::ready;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use context_management_contracts::transcript::transcript::{
    TranscriptCompatibleBackend, TranscriptError, TranscriptSummary, TranslatedTranscript,
};
use context_management_contracts::{BoxFuture, SessionId};
use serde_json::{Value as EntryValue, json};

/// 假插槽交接旧数据时写出的文件名。
pub const LEGACY_FILE: &str = "legacy.jsonl";

fn session(id: &str) -> SessionId {
    SessionId::from(id)
}

/// 插槽持有的一个旧会话：列表用的摘要与翻译结果。
struct Held {
    summary: TranscriptSummary,
    entries: Vec<EntryValue>,
}

/// 插槽对导入后交接的应对方式。
#[derive(Clone, Copy, Default, PartialEq)]
enum Handover {
    /// 不搬运，继续持有该会话。
    #[default]
    Keep,
    /// 把旧数据写进交接目录后不再持有该会话。
    Move,
    /// 搬运失败。
    Fail,
}

/// 插槽对「删除旧数据」的应对方式。
#[derive(Clone, Copy, Default, PartialEq)]
enum LegacyDelete {
    /// 不清除，继续持有该会话。
    #[default]
    Keep,
    /// 清掉旧数据后不再持有该会话。
    Remove,
    /// 清除失败。
    Fail,
}

#[derive(Default)]
struct SlotState {
    kind: &'static str,
    fingerprint: Option<String>,
    sessions: Mutex<HashMap<SessionId, Held>>,
    translate_calls: Mutex<Vec<SessionId>>,
    handover: Handover,
    handover_calls: Mutex<Vec<(SessionId, PathBuf)>>,
    legacy_delete: LegacyDelete,
    delete_calls: Mutex<Vec<SessionId>>,
}

/// 假兼容插槽：按会话登记翻译结果并记录翻译调用；克隆共享同一份状态。
#[derive(Clone, Default)]
pub struct FakeCompatSlot {
    state: Arc<SlotState>,
}
impl FakeCompatSlot {
    pub fn new(kind: &'static str) -> Self {
        Self::with_fingerprint(kind, None)
    }

    /// 带配置指纹的插槽，用来验证同类重复注册的判定。
    pub fn with_fingerprint(kind: &'static str, fingerprint: Option<&str>) -> Self {
        Self {
            state: Arc::new(SlotState {
                kind,
                fingerprint: fingerprint.map(str::to_owned),
                ..SlotState::default()
            }),
        }
    }

    /// 登记一个旧会话：`updated_at` 进入列表摘要，`entries` 是翻译结果。
    pub fn holds(&self, id: &str, updated_at: u64, entries: Vec<EntryValue>) {
        self.state.sessions.lock().unwrap().insert(
            session(id),
            Held {
                summary: summary(id, entries.len() as u64, updated_at),
                entries,
            },
        );
    }

    pub fn translate_calls(&self) -> Vec<SessionId> {
        self.state.translate_calls.lock().unwrap().clone()
    }

    /// 导入后把旧数据搬进交接目录（文件名 `legacy.jsonl`），之后不再持有该会话。
    pub fn moves_legacy(mut self) -> Self {
        Arc::get_mut(&mut self.state)
            .expect("builder runs before the slot is shared")
            .handover = Handover::Move;
        self
    }

    /// 导入后的交接失败，旧数据留在插槽里。
    pub fn fails_handover(mut self) -> Self {
        Arc::get_mut(&mut self.state)
            .expect("builder runs before the slot is shared")
            .handover = Handover::Fail;
        self
    }

    /// 会话删除时清掉旧数据，之后不再持有该会话。
    pub fn deletes_legacy(mut self) -> Self {
        Arc::get_mut(&mut self.state)
            .expect("builder runs before the slot is shared")
            .legacy_delete = LegacyDelete::Remove;
        self
    }

    /// 会话删除时清除旧数据失败。
    pub fn fails_legacy_delete(mut self) -> Self {
        Arc::get_mut(&mut self.state)
            .expect("builder runs before the slot is shared")
            .legacy_delete = LegacyDelete::Fail;
        self
    }

    /// 删除旧数据调用的记录。
    pub fn delete_calls(&self) -> Vec<SessionId> {
        self.state.delete_calls.lock().unwrap().clone()
    }

    /// 交接调用的记录：会话与传入的目录。
    pub fn handover_calls(&self) -> Vec<(SessionId, PathBuf)> {
        self.state.handover_calls.lock().unwrap().clone()
    }

    /// 把该会话的旧数据写进交接目录，之后不再持有它。
    fn move_legacy(
        &self,
        session_id: &SessionId,
        directory: &Path,
    ) -> Result<bool, TranscriptError> {
        let Some(held) = self.state.sessions.lock().unwrap().remove(session_id) else {
            return Ok(false);
        };
        let io_error = |error: std::io::Error| TranscriptError::IoError {
            session_id: session_id.as_str().to_owned(),
            reason: error.to_string(),
        };
        fs::create_dir_all(directory).map_err(io_error)?;
        let legacy = serde_json::to_vec(&held.entries).expect("entries serialize");
        fs::write(directory.join(LEGACY_FILE), legacy).map_err(io_error)?;
        Ok(true)
    }

    /// 插槽里仍保留的该会话旧数据。
    pub fn held_entries(&self, id: &str) -> Vec<EntryValue> {
        self.state
            .sessions
            .lock()
            .unwrap()
            .get(&session(id))
            .map(|held| held.entries.clone())
            .unwrap_or_default()
    }
}

impl TranscriptCompatibleBackend for FakeCompatSlot {
    fn kind(&self) -> &'static str {
        self.state.kind
    }

    fn config_fingerprint(&self) -> Option<String> {
        self.state.fingerprint.clone()
    }

    fn list_transcript(
        &self,
        _limit: Option<u32>,
    ) -> BoxFuture<'_, Result<Vec<TranscriptSummary>, TranscriptError>> {
        let listed = self
            .state
            .sessions
            .lock()
            .unwrap()
            .values()
            .map(|held| held.summary.clone())
            .collect();
        Box::pin(ready(Ok(listed)))
    }

    fn is_compatible(&self, session_id: &SessionId) -> BoxFuture<'_, bool> {
        let held = self.state.sessions.lock().unwrap().contains_key(session_id);
        Box::pin(ready(held))
    }

    fn transcript_translate(
        &self,
        session_id: &SessionId,
    ) -> BoxFuture<'_, Result<TranslatedTranscript, TranscriptError>> {
        self.state
            .translate_calls
            .lock()
            .unwrap()
            .push(session_id.clone());
        let state = &self.state;
        let result = state
            .sessions
            .lock()
            .unwrap()
            .get(session_id)
            .map(|held| TranslatedTranscript {
                working_directory: PathBuf::from("/project"),
                parent_session_id: None,
                entries: held.entries.clone(),
            })
            .ok_or_else(|| unavailable(session_id));
        Box::pin(ready(result))
    }

    fn handover_transcript<'a>(
        &'a self,
        session_id: &'a SessionId,
        directory: &'a Path,
    ) -> BoxFuture<'a, Result<bool, TranscriptError>> {
        self.state
            .handover_calls
            .lock()
            .unwrap()
            .push((session_id.clone(), directory.to_path_buf()));
        let result = match self.state.handover {
            Handover::Keep => Ok(false),
            Handover::Fail => Err(TranscriptError::IoError {
                session_id: session_id.as_str().to_owned(),
                reason: "legacy store refused to move".to_owned(),
            }),
            Handover::Move => self.move_legacy(session_id, directory),
        };
        Box::pin(ready(result))
    }

    fn delete_transcript<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<bool, TranscriptError>> {
        self.state
            .delete_calls
            .lock()
            .unwrap()
            .push(session_id.clone());
        let result = match self.state.legacy_delete {
            LegacyDelete::Keep => Ok(false),
            LegacyDelete::Fail => Err(TranscriptError::IoError {
                session_id: session_id.as_str().to_owned(),
                reason: "legacy store refused to delete".to_owned(),
            }),
            LegacyDelete::Remove => Ok(self
                .state
                .sessions
                .lock()
                .unwrap()
                .remove(session_id)
                .is_some()),
        };
        Box::pin(ready(result))
    }
}

fn summary(id: &str, message_count: u64, updated_at: u64) -> TranscriptSummary {
    TranscriptSummary {
        session_id: session(id),
        file_size: 0,
        message_count,
        first_prompt: None,
        created_at: updated_at,
        updated_at,
    }
}

fn unavailable(session_id: &SessionId) -> TranscriptError {
    TranscriptError::BackendUnavailable {
        session_id: session_id.as_str().to_owned(),
    }
}

/// 旧存储里的一条用户消息。
pub fn legacy_user(text: &str) -> EntryValue {
    json!({"type": "user", "message": {"role": "user", "content": text}})
}

/// 旧存储里的会话 init 条目。
pub fn legacy_init(id: &str) -> EntryValue {
    json!({"type": "system", "subtype": "init", "message": {"sessionId": id, "cwd": "/project"}})
}
