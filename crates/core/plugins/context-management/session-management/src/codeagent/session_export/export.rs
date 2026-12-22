//! 导出编排：校验入参 → 固定修订读取原始历史 → 暂存渲染 → 无覆盖发布。
//!
//! 正文逐条消息写入目标目录里的暂存文件，不在内存里拼出整篇文本；渲染或发布失败、收到取消
//! 信号时暂存文件随句柄删除，目标名不会被占用。

use context_management_contracts::session::MessageExt;
use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::Instant;

use context_management_contracts::CancellationToken;
use context_management_contracts::session::SessionError;
use context_management_contracts::session::{Message, MessageBlock};
use context_management_contracts::transcript::EntryType;
use context_management_contracts::transcript::transcript::{
    EntryRecord, ReadChunk, ReadDirection, ReadParams, ReadRange, ReadStreamParams,
    TranscriptError, TranscriptTarget,
};
use core_contracts::SessionId;
use futures_util::StreamExt;
use serde_json::Value;

use crate::codeagent::session::codec::{self, InitInfo, Projected};
use crate::codeagent::session::queries::resolve_title;
use crate::codeagent::session::replay::{ReplayOptions, inline_record, parse_op, replay_view};
use crate::codeagent::session_meta::flatten_by_name;
use crate::codeagent::transcript_jsonl::format::{RecordKind, record_kind};

use super::publish::StagedFile;
use super::{
    ExportError, ExportReceipt, ExportReference, ExportRequest, ExportRevision, LOG_TARGET,
    ReferenceAvailability, SessionExport, filename, render,
};

/// 子代理转录缺失或不可读时写进章节的状态行。
const SUBAGENT_UNAVAILABLE: &str = "[unavailable]\n";

/// 附件引用里可作为引用标识的字段，按优先级排列。
const REFERENCE_ID_FIELDS: [&str; 4_usize] = ["url", "id", "digest", "path"];

/// 附件引用里可作为显示名称的字段，按优先级排列。
const REFERENCE_LABEL_FIELDS: [&str; 3_usize] = ["name", "filename", "title"];

fn validate_request(request: &ExportRequest) -> Result<Option<String>, ExportError> {
    let filename = request
        .filename
        .as_deref()
        .map(filename::explicit_filename)
        .transpose()?;
    if let Some(directory) = &request.directory
        && !directory.is_dir()
    {
        return Err(ExportError::InvalidInput(
            "export output directory is not a directory".to_owned(),
        ));
    }
    Ok(filename)
}

/// 导出读取的参数：全部条目按文件顺序排列，修订上界由版本选择决定。
fn read_params(revision: ExportRevision) -> ReadParams {
    ReadParams {
        range: ReadRange {
            from: 0_u64,
            to: match revision {
                ExportRevision::Latest => None,
                ExportRevision::Exact(revision) => Some(revision),
            },
            limit: None,
        },
        ..ReadParams::default()
    }
}

impl SessionExport {
    /// 导出 `request.session_id` 在所选修订下的完整历史。
    ///
    /// 1. 已取消时立即返回 [`ExportError::Cancelled`]；显式文件名与输出目录先于一切读取校验。
    /// 2. 固定原始历史切面：没有消息条目、会话没有转录或不在请求的工作区里 → `NotFound`。
    /// 3. 逐条消息写暂存文件；要求追加子代理转录时按主转录记录上的 `agentId` 逐个追加章节，
    ///    子代理转录缺失或不可读时在章节里写明状态。
    /// 4. 以不覆盖的方式发布：目标已存在 → [`ExportError::FileAlreadyExists`]。
    pub async fn export(
        &self,
        request: ExportRequest,
        cancel: Option<&CancellationToken>,
    ) -> Result<ExportReceipt, ExportError> {
        let started = Instant::now();
        let result = self.run(&request, cancel).await;
        match &result {
            Ok(receipt) => {
                agent_telemetry::event!(
                    Debug,
                    "session export completed",
                    session_id = request.session_id.as_str(),
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = request.session_id.as_str(),
                    message_count = receipt.message_count,
                    byte_size = receipt.byte_size,
                    source_revision = receipt.source_revision,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "session export completed"
                )
            }
            Err(error) => {
                // 未找到、文件已存在、入参非法与取消都是正常的业务结果，只记调试级别；
                // 读写失败才是需要关注的异常。不记录输出路径或失败原因原文。
                let error_type = match error {
                    ExportError::InvalidInput(_) => "invalid_input",
                    ExportError::NotFound => "not_found",
                    ExportError::FileAlreadyExists(_) => "file_already_exists",
                    ExportError::Cancelled => "cancelled",
                    ExportError::Transcript(error) => {
                        crate::diagnostics::transcript_error_type(error)
                    }
                    ExportError::Write(_) => "write",
                };
                if matches!(error, ExportError::Write(_) | ExportError::Transcript(_)) {
                    agent_telemetry::event!(
                        Warn,
                        "session export failed",
                        session_id = request.session_id.as_str(),
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = request.session_id.as_str(),
                        "error.type" = error_type,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "session export failed"
                    );
                } else {
                    agent_telemetry::event!(
                        Debug,
                        "session export refused",
                        session_id = request.session_id.as_str(),
                    );
                    tracing::debug!(
                        target: LOG_TARGET,
                        session_id = request.session_id.as_str(),
                        "error.type" = error_type,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "session export refused"
                    );
                }
            }
        }
        result
    }

    async fn run(
        &self,
        request: &ExportRequest,
        cancel: Option<&CancellationToken>,
    ) -> Result<ExportReceipt, ExportError> {
        if cancelled(cancel) {
            return Err(ExportError::Cancelled);
        }
        let filename = validate_request(request)?;
        let (target, params, directory) = self.prepare_target(request).await?;
        let (mut staged, body, source_revision) = self
            .stream_main(request, &target, &params, &directory, cancel)
            .await?;
        self.append_subagents(request, &params, &mut staged, &body.agents, cancel)
            .await?;
        self.append_references(&request.session_id, body.references.clone(), &mut staged)
            .await?;
        let filename = match filename {
            Some(filename) => filename,
            None => filename::title_filename(
                &self
                    .title(&request.session_id, body.first_user_text.as_deref())
                    .await,
            ),
        };
        let file_path = directory.join(&filename);
        let byte_size = staged
            .publish(&file_path)
            .map_err(|error| match error.kind() {
                ErrorKind::AlreadyExists => ExportError::FileAlreadyExists(file_path.clone()),
                _ => write_error(error),
            })?;
        Ok(ExportReceipt {
            file_path,
            filename,
            message_count: body.count,
            byte_size,
            source_revision,
        })
    }

    /// 解析会话目标与输出目录；未登记的会话从 init 条目取目录与工作区归属。
    async fn prepare_target(
        &self,
        request: &ExportRequest,
    ) -> Result<(TranscriptTarget, ReadParams, PathBuf), ExportError> {
        let exists = match &self.sessions {
            Some(sessions) => sessions
                .api
                .session_exists(&request.session_id)
                .await
                .map_err(|error| export_session_error(error, &request.session_id))?,
            None => self
                .transcript
                .api
                .session_exists(&request.session_id)
                .await
                .map_err(|error| match error {
                    TranscriptError::BackendUnavailable { .. } => ExportError::NotFound,
                    other => ExportError::Transcript(other),
                })?,
        };
        if !exists {
            return Err(ExportError::NotFound);
        }
        let target = TranscriptTarget::Session(request.session_id.clone());
        let params = read_params(request.revision);
        let init = if request.directory.is_none() || request.workspace_id.is_some() {
            let init_params = ReadParams {
                select: Some(vec![EntryType::SessionInit]),
                limit: Some(1),
                ..params.clone()
            };
            let init_records = self.read(&target, &init_params).await?;
            init_records
                .iter()
                .find_map(|record| match codec::project(&record.entry) {
                    Projected::Init(info) => Some(info),
                    Projected::Message(_) | Projected::Other => None,
                })
        } else {
            None
        };
        if request.workspace_id.is_some()
            && init.as_ref().and_then(|init| init.workspace_id.clone()) != request.workspace_id
        {
            return Err(ExportError::NotFound);
        }
        let directory = match &request.directory {
            Some(directory) => directory.clone(),
            None => self
                .session_directory(&request.session_id, init.as_ref())
                .ok_or(ExportError::NotFound)?,
        };
        Ok((target, params, directory))
    }

    async fn append_subagents(
        &self,
        request: &ExportRequest,
        params: &ReadParams,
        staged: &mut StagedFile,
        agents: &[String],
        cancel: Option<&CancellationToken>,
    ) -> Result<(), ExportError> {
        if !request.include_subagents {
            return Ok(());
        }
        for agent in agents {
            if cancelled(cancel) {
                return Err(ExportError::Cancelled);
            }
            staged
                .write(&render::subagent_header(agent))
                .map_err(write_error)?;
            let target = TranscriptTarget::Agent {
                session_id: request.session_id.clone(),
                agent_id: agent.clone(),
                explicit_path: None,
            };
            // 代理转录缺失或不可读一律按「没有可导出的内容」处理，在章节里写明状态。
            let records = self.read(&target, params).await.unwrap_or_default();
            let mut written = 0_usize;
            for record in &records {
                if let Projected::Message(message) = codec::project(&record.entry) {
                    staged
                        .write(&codec::render_message(&message))
                        .map_err(write_error)?;
                    written += 1_usize;
                }
            }
            if written == 0_usize {
                staged.write(SUBAGENT_UNAVAILABLE).map_err(write_error)?;
            }
        }
        Ok(())
    }

    async fn append_references(
        &self,
        session_id: &SessionId,
        references: Vec<ExportReference>,
        staged: &mut StagedFile,
    ) -> Result<(), ExportError> {
        if references.is_empty() {
            return Ok(());
        }
        let references = self.resolve_references(session_id, references).await;
        staged.write("## References\n").map_err(write_error)?;
        for reference in &references {
            staged
                .write(&render::reference_line(reference))
                .map_err(write_error)?;
        }
        Ok(())
    }

    /// 流式消费主会话历史并写暂存文件；后端不实现流式读取时回退一次基线历史读取。
    async fn stream_main(
        &self,
        request: &ExportRequest,
        target: &TranscriptTarget,
        params: &ReadParams,
        directory: &std::path::Path,
        cancel: Option<&CancellationToken>,
    ) -> Result<(StagedFile, Body, u64), ExportError> {
        let revision_to = params.range.to;
        let stream_params = ReadStreamParams {
            select: None,
            key_values: None,
            range: Default::default(),
            limit: None,
            direction: ReadDirection::Forward,
            skip_file_history_snapshots: false,
        };
        let mut stream =
            self.transcript
                .api
                .read_events_stream(target, stream_params, ReadChunk::Batch(512));
        let mut writer = MainWriter {
            session_id: &request.session_id,
            directory,
            staged: None,
            body: Body::default(),
            cancel,
            source_revision: 0,
        };
        let mut saw_record = false;
        while let Some(item) = stream.next().await {
            let batch = item.map_err(|error| match error {
                TranscriptError::BackendUnavailable { .. } => ExportError::NotFound,
                other => ExportError::Transcript(other),
            })?;
            for record in batch {
                saw_record = true;
                writer.write_history_record(&record, revision_to)?;
            }
        }
        if !saw_record {
            // 兼容只实现 read_events 的转录后端：流式接口无内容时回退到基线历史视图读取。
            for record in self.read(target, params).await? {
                writer.write_visible_record(&record)?;
            }
        }
        let staged = writer.staged.take().ok_or(ExportError::NotFound)?;
        Ok((staged, writer.body, writer.source_revision))
    }

    /// 读取一个目标的完整历史；没有后端可路由说明会话没有转录，按未找到处理。
    ///
    /// 导出要的是「写过什么」：回退死分支与压缩前的历史都属于完整历史，因此按历史视图重放。
    async fn read(
        &self,
        target: &TranscriptTarget,
        params: &ReadParams,
    ) -> Result<Vec<EntryRecord>, ExportError> {
        let records = self
            .transcript
            .api
            .read_events(target, params)
            .await
            .map_err(|error| match error {
                TranscriptError::BackendUnavailable { .. } => ExportError::NotFound,
                other => ExportError::Transcript(other),
            })?;
        Ok(replay_view(
            &records,
            &ReplayOptions {
                keep_dead_branches: true,
                keep_pre_compact: true,
            },
        ))
    }

    /// 缺省文件名依据的标题：元数据回退链，缺失时退回首条用户消息。
    async fn title(&self, session_id: &SessionId, first_prompt: Option<&str>) -> String {
        let metas = match &self.metas {
            Some(metas) => metas
                .api
                .get_session_metas(session_id)
                .await
                .map(flatten_by_name)
                .unwrap_or_else(|error| {
                    agent_telemetry::event!(
                        Warn,
                        "session meta read failed",
                        session_id = session_id.as_str(),
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        "error.type" = crate::diagnostics::meta_error_type(&error),
                        "session meta read failed"
                    );
                    HashMap::new()
                }),
            None => HashMap::new(),
        };
        resolve_title(&metas, first_prompt)
    }

    /// 会话自己的工作目录：注册表登记优先，未登记时取 init 条目记录的目录。
    fn session_directory(
        &self,
        session_id: &SessionId,
        init: Option<&InitInfo>,
    ) -> Option<PathBuf> {
        let registered = self
            .sessions
            .as_ref()
            .and_then(|sessions| sessions.api.get_cwd(session_id).ok());
        registered.or_else(|| recorded_directory(init).ok())
    }

    /// 逐条补齐引用在导出时刻的可用性；没有接线判定端口时保持未验证。
    async fn resolve_references(
        &self,
        session_id: &SessionId,
        mut references: Vec<ExportReference>,
    ) -> Vec<ExportReference> {
        let Some(probe) = &self.references else {
            return references;
        };
        for reference in &mut references {
            let availability = probe.availability(session_id, reference).await;
            reference.availability = availability;
        }
        references
    }
}

struct MainWriter<'a> {
    session_id: &'a SessionId,
    directory: &'a std::path::Path,
    staged: Option<StagedFile>,
    body: Body,
    cancel: Option<&'a CancellationToken>,
    source_revision: u64,
}

impl MainWriter<'_> {
    /// 历史视图顺序消费一条原始记录：分支跳过，op 展开内联条目，消息/元数据直接写正文。
    fn write_history_record(
        &mut self,
        record: &EntryRecord,
        revision_to: Option<u64>,
    ) -> Result<(), ExportError> {
        if revision_to.is_some_and(|to| record.revision > to) {
            return Ok(());
        }
        match record_kind(&record.entry) {
            Some(RecordKind::Branch) | None => Ok(()),
            Some(RecordKind::Op) => {
                let Some(spec) = parse_op(&record.entry) else {
                    return Ok(());
                };
                for entry in spec.with {
                    let Ok(inline) = inline_record(&entry, record.revision) else {
                        continue;
                    };
                    if revision_to.is_some_and(|to| inline.revision > to) {
                        continue;
                    }
                    self.write_visible_record(&inline)?;
                }
                Ok(())
            }
            Some(RecordKind::Message) | Some(RecordKind::Metadata) => {
                self.write_visible_record(record)
            }
        }
    }

    fn write_visible_record(&mut self, record: &EntryRecord) -> Result<(), ExportError> {
        if is_pinned_entry(&record.entry) {
            return Ok(());
        }
        self.write_record(record)?;
        self.source_revision = record.revision;
        Ok(())
    }

    fn write_record(&mut self, record: &EntryRecord) -> Result<(), ExportError> {
        if let Some(agent) = agent_id(&record.entry)
            && !self.body.agents.iter().any(|known| known == agent)
        {
            self.body.agents.push(agent.to_owned());
        }
        let Projected::Message(message) = codec::project(&record.entry) else {
            return Ok(());
        };
        if cancelled(self.cancel) {
            return Err(ExportError::Cancelled);
        }
        if self.staged.is_none() {
            let mut file = StagedFile::create(self.directory).map_err(write_error)?;
            file.write(&render::header(self.session_id, self.directory))
                .map_err(write_error)?;
            self.staged = Some(file);
        }
        self.staged
            .as_mut()
            .expect("the staged file exists after the first message")
            .write(&codec::render_message(&message))
            .map_err(write_error)?;
        self.body.count += 1_usize;
        if self.body.first_user_text.is_none() {
            self.body.first_user_text = first_user_text(&message);
        }
        self.body.references.extend(attachment_references(&message));
        Ok(())
    }
}

fn is_pinned_entry(entry: &Value) -> bool {
    entry.get("type").and_then(Value::as_str) == Some("system")
        && entry.get("subtype").and_then(Value::as_str) == Some("init")
}

/// 渲染过程中累计的正文信息。
#[derive(Default)]
struct Body {
    count: usize,
    first_user_text: Option<String>,
    references: Vec<ExportReference>,
    agents: Vec<String>,
}

fn cancelled(cancel: Option<&CancellationToken>) -> bool {
    cancel.is_some_and(|token| token.is_cancelled())
}

/// init 条目记录的目录；没有 init 条目或它没有目录时为 `NotFound`。
fn recorded_directory(init: Option<&InitInfo>) -> Result<PathBuf, ExportError> {
    init.map(|init| init.cwd.clone())
        .filter(|cwd| !cwd.as_os_str().is_empty())
        .ok_or(ExportError::NotFound)
}

fn write_error(error: std::io::Error) -> ExportError {
    ExportError::Write(error.kind().to_string())
}

/// 导出前的会话存在性查询失败：不存在与后端不可用按未找到处理，其余保留为转录失败。
fn export_session_error(error: SessionError, session_id: &SessionId) -> ExportError {
    match error {
        SessionError::NotFound => ExportError::NotFound,
        SessionError::Transcript(TranscriptError::BackendUnavailable { .. }) => {
            ExportError::NotFound
        }
        SessionError::Transcript(error) => ExportError::Transcript(error),
        other => ExportError::Transcript(TranscriptError::BackendError {
            session_id: session_id.as_str().to_owned(),
            reason: format!("{other:?}"),
        }),
    }
}

/// 条目顶层标记的子代理 ID。
fn agent_id(entry: &Value) -> Option<&str> {
    entry.get("agentId").and_then(Value::as_str)
}

/// 用户消息里第一段文本。
fn first_user_text(message: &Message) -> Option<String> {
    if !matches!(message, Message::User(_)) {
        return None;
    }
    message.blocks().iter().find_map(|block| match block {
        MessageBlock::Text { text } => Some(text.clone()),
        _ => None,
    })
}

/// 附件消息对应的引用：标识取元数据里的 `url` / `id` / `digest` / `path`，名称取 `name` /
/// `filename` / `title`；都缺失时标识退回 `#` 加提供方类型。可用性未经解析，一律标记为未验证。
fn attachment_references(message: &Message) -> impl Iterator<Item = ExportReference> + '_ {
    let Message::Attachment(body) = message else {
        return None.into_iter();
    };
    let value = &body.content;
    let reference_id = REFERENCE_ID_FIELDS
        .iter()
        .find_map(|field| value.get(*field).and_then(Value::as_str))
        .map_or_else(|| format!("#{}", body.subtype), str::to_owned);
    let display_label = REFERENCE_LABEL_FIELDS
        .iter()
        .find_map(|field| value.get(*field).and_then(Value::as_str))
        .unwrap_or(&reference_id)
        .to_owned();
    Some(ExportReference {
        kind: "attachment".to_owned(),
        reference_id,
        display_label,
        availability: ReferenceAvailability::Unverified,
    })
    .into_iter()
}
