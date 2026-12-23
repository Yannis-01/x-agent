//! 测试用的假兼容插槽：按会话登记旧数据，翻译时通过挂接的主后端生成 v2 会话，并记录翻译、交接与
//! 删除调用；可模拟交接/删除结果、翻译失败与返回成功但不生成会话。
//! 克隆共享同一份状态，供 `codeagent_transcript_compat*` 系列集成测试使用。

use std::collections::HashMap;
use std::fs;
use std::future::ready;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeagent_plugin_session_management::codeagent::transcript::with_entry_envelope;
use context_management_contracts::session::ListSessionsParams;
use context_management_contracts::transcript::transcript::{
    SubSessionSummary, TranscriptCompatibleBackend, TranscriptError, TranscriptStoreBackend,
    TranscriptSummary, TranscriptTranslateEnvironment,
};
use context_management_contracts::{BoxFuture, SessionId};
use serde_json::{Value as EntryValue, json};

/// 假插槽交接旧数据时写出的文件名。
pub const LEGACY_FILE: &str = "legacy.jsonl";

fn session(id: &str) -> SessionId {
    SessionId::from(id)
}

/// 插槽持有的一个旧会话：列表用的摘要与待翻译条目。
#[derive(Clone)]
struct Held {
    summary: TranscriptSummary,
    parent_session_id: Option<SessionId>,
    entries: Vec<EntryValue>,
}

/// 一次翻译调用的入参与环境快照。
#[derive(Clone)]
pub struct TranslateCall {
    pub session_id: SessionId,
    pub session_data_dir: PathBuf,
    pub environment: TranscriptTranslateEnvironment,
}

/// 插槽对翻译的模拟方式。
#[derive(Clone, Copy, Default, PartialEq)]
enum TranslateMode {
    /// 通过挂接的后端写出翻译出的 v2 会话。
    #[default]
    Normal,
    /// 翻译返回错误。
    Fail,
    /// 翻译返回成功但不写出会话。
    NoOutput,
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

/// 假插槽生成 v2 会话的目标后端：通过正常写入路径写会话与条目。
trait TranslationSink: Send + Sync {
    fn write<'a>(
        &'a self,
        session_id: &'a SessionId,
        parent_session_id: Option<&'a SessionId>,
        entries: &'a [EntryValue],
    ) -> BoxFuture<'a, Result<(), TranscriptError>>;
}

struct BackendSink<B> {
    backend: B,
}

impl<B> TranslationSink for BackendSink<B>
where
    B: TranscriptStoreBackend + Clone + 'static,
{
    fn write<'a>(
        &'a self,
        session_id: &'a SessionId,
        parent_session_id: Option<&'a SessionId>,
        entries: &'a [EntryValue],
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        let backend = self.backend.clone();
        let session_id = session_id.clone();
        let parent_session_id = parent_session_id.cloned();
        let entries = entries.to_vec();
        Box::pin(async move {
            backend
                .create_transcripts(&session_id, Path::new("/project"), parent_session_id)
                .await?;
            for entry in entries {
                let entry = with_entry_envelope(&session_id, entry);
                backend.append_entry(&session_id, entry, None, None).await?;
            }
            Ok(())
        })
    }
}

#[derive(Default)]
struct SlotState {
    kind: &'static str,
    fingerprint: Option<String>,
    sessions: Mutex<HashMap<SessionId, Held>>,
    list_calls: Mutex<Vec<ListSessionsParams>>,
    sub_list_calls: Mutex<Vec<ListSessionsParams>>,
    translate_calls: Mutex<Vec<SessionId>>,
    translate_requests: Mutex<Vec<TranslateCall>>,
    translate: Mutex<TranslateMode>,
    translate_delay: Mutex<Option<Duration>>,
    sink: Mutex<Option<Arc<dyn TranslationSink>>>,
    handover: Handover,
    handover_calls: Mutex<Vec<(SessionId, PathBuf)>>,
    legacy_delete: LegacyDelete,
    delete_calls: Mutex<Vec<SessionId>>,
}

/// 假兼容插槽：按会话登记旧数据并记录翻译调用；克隆共享同一份状态。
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

    /// 挂接生成 v2 会话的主后端；翻译成功后通过该后端的正常写入路径写出会话。
    pub fn attach_backend<B>(&self, backend: B)
    where
        B: TranscriptStoreBackend + Clone + 'static,
    {
        *self.state.sink.lock().unwrap() = Some(Arc::new(BackendSink { backend }));
    }

    /// 登记一个旧主会话：`updated_at` 进入列表摘要，`entries` 是待翻译条目。
    pub fn holds(&self, id: &str, updated_at: u64, entries: Vec<EntryValue>) {
        self.hold(id, None, updated_at, entries);
    }

    /// 登记一个旧子代理会话：父会话 ID 进入子会话摘要。
    pub fn holds_sub(&self, parent_id: &str, id: &str, updated_at: u64, entries: Vec<EntryValue>) {
        self.hold(id, Some(session(parent_id)), updated_at, entries);
    }

    fn hold(
        &self,
        id: &str,
        parent_session_id: Option<SessionId>,
        updated_at: u64,
        entries: Vec<EntryValue>,
    ) {
        self.state.sessions.lock().unwrap().insert(
            session(id),
            Held {
                summary: summary(id, entries.len() as u64, updated_at),
                parent_session_id,
                entries,
            },
        );
    }

    pub fn translate_calls(&self) -> Vec<SessionId> {
        self.state.translate_calls.lock().unwrap().clone()
    }

    /// 主会话列表调用记录的入参。
    pub fn list_calls(&self) -> Vec<ListSessionsParams> {
        self.state.list_calls.lock().unwrap().clone()
    }

    /// 子会话列表调用记录的入参。
    pub fn sub_list_calls(&self) -> Vec<ListSessionsParams> {
        self.state.sub_list_calls.lock().unwrap().clone()
    }

    /// 每次翻译调用收到的会话数据目录与运行环境。
    pub fn translate_requests(&self) -> Vec<TranslateCall> {
        self.state.translate_requests.lock().unwrap().clone()
    }

    /// 让之后的翻译延迟一段时间再完成，用于验证并发查询会等待翻译完成。
    pub fn delays_translation(&self, delay: Duration) {
        *self.state.translate_delay.lock().unwrap() = Some(delay);
    }

    /// 让之后的翻译返回错误。
    pub fn fails_translation(&self) {
        *self.state.translate.lock().unwrap() = TranslateMode::Fail;
    }

    /// 让之后的翻译返回成功但不生成会话。
    pub fn produces_no_transcript(&self) {
        *self.state.translate.lock().unwrap() = TranslateMode::NoOutput;
    }

    /// 恢复为正常翻译（正常写出 v2 会话）。
    pub fn recovers_translation(&self) {
        *self.state.translate.lock().unwrap() = TranslateMode::Normal;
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

    fn list_transcript<'a>(
        &'a self,
        params: &'a ListSessionsParams,
    ) -> BoxFuture<'a, Result<Vec<TranscriptSummary>, TranscriptError>> {
        self.state.list_calls.lock().unwrap().push(params.clone());
        let listed = self
            .state
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|held| held.parent_session_id.is_none())
            .map(|held| held.summary.clone())
            .collect();
        Box::pin(ready(Ok(listed)))
    }

    fn list_sub_transcripts<'a>(
        &'a self,
        params: &'a ListSessionsParams,
        parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<Vec<SubSessionSummary>, TranscriptError>> {
        self.state
            .sub_list_calls
            .lock()
            .unwrap()
            .push(params.clone());
        let listed = self
            .state
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter_map(|held| {
                held.parent_session_id
                    .as_ref()
                    .filter(|parent| parent_session_id.is_none_or(|wanted| wanted == *parent))
                    .map(|parent_session_id| SubSessionSummary {
                        parent_session_id: parent_session_id.clone(),
                        summary: held.summary.clone(),
                    })
            })
            .collect();
        Box::pin(ready(Ok(listed)))
    }

    fn is_compatible(&self, session_id: &SessionId) -> BoxFuture<'_, bool> {
        let held = self.state.sessions.lock().unwrap().contains_key(session_id);
        Box::pin(ready(held))
    }

    fn transcript_translate<'a>(
        &'a self,
        session_id: &'a SessionId,
        session_data_dir: &'a Path,
        environment: &'a TranscriptTranslateEnvironment,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        let session_id = session_id.clone();
        let session_data_dir = session_data_dir.to_path_buf();
        let environment = environment.clone();
        self.state
            .translate_calls
            .lock()
            .unwrap()
            .push(session_id.clone());
        self.state
            .translate_requests
            .lock()
            .unwrap()
            .push(TranslateCall {
                session_id: session_id.clone(),
                session_data_dir: session_data_dir.clone(),
                environment,
            });
        let mode = *self.state.translate.lock().unwrap();
        let delay = *self.state.translate_delay.lock().unwrap();
        let held = self
            .state
            .sessions
            .lock()
            .unwrap()
            .get(&session_id)
            .cloned();
        let sink = self.state.sink.lock().unwrap().clone();
        Box::pin(async move {
            let Some(held) = held else {
                return Err(unavailable(&session_id));
            };
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            match mode {
                TranslateMode::Fail => {
                    return Err(TranscriptError::IoError {
                        session_id: session_id.as_str().to_owned(),
                        reason: "legacy store refused to translate".to_owned(),
                    });
                }
                TranslateMode::NoOutput => return Ok(()),
                TranslateMode::Normal => {}
            }
            let Some(sink) = sink else {
                return Err(TranscriptError::BackendError {
                    session_id: session_id.as_str().to_owned(),
                    reason: "fake compat slot has no translation sink".to_owned(),
                });
            };
            sink.write(&session_id, held.parent_session_id.as_ref(), &held.entries)
                .await
        })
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
        first_prompt: Some(format!("prompt-{id}")),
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
