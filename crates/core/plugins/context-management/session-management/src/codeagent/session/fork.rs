//! 会话分叉与下级会话查询：`Session` 的固有方法，由 `SessionApi` 的转发表转出。
//!
//! # 职责
//! 本模块只做「转录分叉 + 新身份登记」：内容如何复制、基线如何回放由 transcript 契约层的 fork
//! 能力承接（`TranscriptForkApi`）。因此它不持有死分支过滤、标题回退链等相邻域的职责：标题只把
//! 调用方给的 `custom_title` 透传给 session-meta，缺省时由标题机制自行补全。
//!
//! # 流程
//! ① 读源会话转录（可达视图）→ ② 从 init 条目取工作目录与权限模式 → ③ 把锚点解析成修订边界 →
//! ④ 调转录层 fork（clone 复制上下文 / branch 写基线指针；给出 agent_id 时落子代理目录）→
//! ⑤ 追加新会话的 init 条目（身份、父会话、工作目录）→ ⑥ 以 `open_session` 登记新会话，
//! 恢复链把刚写下的历史载入内存视图并发布 `session/state-restored` → ⑦ 发布 `session/created`
//! （对订阅方而言这是一次新建，元数据初值 hook 要走一次）→ ⑧ 透传自定义标题 →
//! ⑨ 登记失败时删除刚建的转录，不留下无人认领的文件。
//!
//! 登记用恢复而不是创建：fork 的历史已经在盘上，创建路径只会得到一个空视图（会话创建不重读
//! 转录）。`session/created` 在登记之后发布：注册表里此时已是可读的会话，订阅方拿到事件就能读到
//! 历史；先 `state-restored` 后 `created` 的顺序也是 `session-meta` 的期望——恢复先重放已持久化的
//! 元数据，创建再补初值，两者不会互相覆盖。
//!
//! 源会话全程只读。

use context_management_contracts::context::context_token_meter::PermissionMode;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::session::{
    ForkError, ForkMode, ForkOptions, ForkOutcome, SessionApi, SessionCreatedPayload,
};
use context_management_contracts::session::session_meta::{MetaValue, SetSessionMetaParams};
use context_management_contracts::session::{
    MessageAnchor, ParentType, SessionError, SessionResponse,
};
use context_management_contracts::transcript::transcript::{
    EntryRecord, ReadParams, TranscriptError, TranscriptTarget,
};
use context_management_contracts::transcript::{
    TranscriptForkContent, TranscriptForkLocation, TranscriptForkRequest,
};
use core_contracts::SessionId;
use serde_json::Value;

use super::Session;
use super::codec::{InitInfo, Projected, init_entry, project};
use super::ids::{generate_session_id, new_random, now_iso8601};
use crate::codeagent::session_meta::projection::TITLE_PLUGIN_NAME;
use crate::codeagent::session_meta_title::CUSTOM_TITLE;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session";

impl Session {
    /// 读源会话的可达视图；空结果按会话不存在处理。
    async fn read_source(&self, session_id: &SessionId) -> Result<Vec<EntryRecord>, ForkError> {
        self.inner
            .transcript
            .api
            .read_events(
                &TranscriptTarget::Session(session_id.clone()),
                &ReadParams::default(),
            )
            .await
            .map_err(map_read_error)
    }

    /// 分叉的完整流程；语义见 [`SessionApi::fork_session`]。
    pub(crate) async fn fork_session_inner(
        &self,
        source_session_id: &SessionId,
        options: ForkOptions,
    ) -> Result<ForkOutcome, ForkError> {
        let records = self.read_source(source_session_id).await?;
        if records.is_empty() {
            return Err(ForkError::SessionNotFound);
        }
        let Some(init) = records
            .iter()
            .find_map(|record| match project(&record.entry) {
                Projected::Init(info) => Some(info),
                _ => None,
            })
        else {
            return Err(ForkError::InvalidInput(
                "source session transcript has no init entry".into(),
            ));
        };
        let has_messages = records
            .iter()
            .any(|record| matches!(project(&record.entry), Projected::Message(_)));
        if !has_messages {
            return Err(ForkError::InvalidInput("no conversation to branch".into()));
        }
        // 锚点在视图上的修订号：clone 用它作包含边界，branch 用它算排他边界。
        let anchor_revision = match options.at_anchor.as_ref() {
            None => None,
            Some(anchor) => Some(resolve_anchor(&records, anchor)?),
        };
        let source_next = records
            .iter()
            .map(|record| record.revision)
            .max()
            .map_or(0, |revision| revision.saturating_add(1));
        let content = match options.mode {
            ForkMode::Clone => TranscriptForkContent::Clone {
                full: options.full.unwrap_or(false),
                cut: anchor_revision,
            },
            ForkMode::Branch => TranscriptForkContent::Branch {
                cut: anchor_revision
                    .map(|revision| revision.saturating_add(1))
                    .unwrap_or(source_next),
            },
        };
        // 落点形态：给出 `agent_id` 即子代理形态，落源会话目录的 `subagents/`；文件名用的是
        // 子会话 ID（按会话 ID 才能两级反查）。
        let target_session_id = generate_session_id(new_random());
        let parent_type = match options.agent_id.as_ref() {
            Some(_) => ParentType::Parent,
            None => ParentType::ForkRoot,
        };
        let location = match parent_type {
            ParentType::Parent => TranscriptForkLocation::AgentFile {
                agent_id: target_session_id.as_str().to_owned(),
            },
            ParentType::Root | ParentType::ForkRoot => TranscriptForkLocation::SessionFile,
        };
        let report = self
            .inner
            .transcript
            .api
            .fork_transcript(TranscriptForkRequest {
                source_session_id: source_session_id.clone(),
                target_session_id: target_session_id.clone(),
                location,
                content,
            })
            .await
            .map_err(map_fork_error)?;
        // 转录已就位：补写新会话的 init 条目，再按恢复链登记（历史因此立即进入内存视图）。
        let registered = self
            .register_forked_session(&target_session_id, source_session_id, &init, parent_type)
            .await;
        if let Err(error) = registered {
            // 回滚：删除刚建的转录，避免留下无人认领的文件。
            let _ = self
                .inner
                .transcript
                .api
                .delete_transcript(&target_session_id, true)
                .await;
            return Err(map_session_error(error));
        }
        // 登记之后发布 `session/created`：订阅方此时已能读到会话与历史。
        self.inner.events.created(SessionCreatedPayload {
            session_id: target_session_id.clone(),
            cwd: init.cwd.clone(),
            params: fork_params(
                source_session_id,
                options.mode,
                options.agent_id.as_deref(),
                parent_type,
            ),
        });
        if let Some(title) = options.custom_title.as_deref().map(str::trim)
            && !title.is_empty()
        {
            let registered = self
                .inner
                .meta
                .api
                .set_session_meta(SetSessionMetaParams {
                    session_id: target_session_id.clone(),
                    plugin_name: TITLE_PLUGIN_NAME.to_owned(),
                    name: CUSTOM_TITLE.to_owned(),
                    value: MetaValue::from(title),
                    operation_id: None,
                    expected_revision: None,
                    expected_metadata_projection_revision: None,
                })
                .await;
            if let Err(error) = registered {
                // 标题只是透传：登记失败不影响 fork 结果，留待会话自身的标题机制补全。
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = target_session_id.as_str(),
                    ?error,
                    "fork_custom_title_not_registered"
                );
            }
        }
        Ok(ForkOutcome {
            session_id: target_session_id,
            mode: options.mode,
            path: report.path,
            parent_session_id: source_session_id.clone(),
            copied_records: report.copied_records,
        })
    }

    /// 下级会话查询；语义见 [`SessionApi::list_children`]。
    pub(crate) async fn list_children_inner(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<SessionResponse>, ForkError> {
        // 父会话必须存在：没有转录就没有下级。
        if self.read_source(session_id).await?.is_empty() {
            return Err(ForkError::SessionNotFound);
        }
        // 会话 ID 的落点包含子代理形态（没有主转录文件），因此用后端的会话枚举而不是主转录扫描。
        let candidates = self
            .inner
            .transcript
            .api
            .list_session_ids()
            .await
            .map_err(map_fork_error)?;
        let mut children = Vec::new();
        for candidate in candidates {
            if &candidate == session_id {
                continue;
            }
            if self.parent_of(&candidate).await.as_ref() != Some(session_id) {
                continue;
            }
            match SessionApi::get_session(self, &candidate).await {
                Ok(response) => children.push(response),
                // 转录文件在扫描之后被删除：不算下级。
                Err(SessionError::NotFound) => continue,
                Err(error) => return Err(map_session_error(error)),
            }
        }
        Ok(children)
    }

    /// 写入新会话的 init 条目并以恢复链登记：恢复会把刚写下的历史载入内存视图。
    async fn register_forked_session(
        &self,
        target_session_id: &SessionId,
        source_session_id: &SessionId,
        source_init: &InitInfo,
        parent_type: ParentType,
    ) -> Result<(), SessionError> {
        let entry = init_entry(
            target_session_id,
            &source_init.cwd,
            source_init
                .permission_mode
                .unwrap_or(PermissionMode::Default),
            source_init.workspace_id.as_ref(),
            Some(source_session_id),
            Some(parent_type),
            &now_iso8601(),
        );
        self.inner
            .transcript
            .api
            .append_entry(target_session_id, entry, None, None)
            .await
            .map_err(SessionError::Transcript)?;
        SessionApi::open_session(self, target_session_id, None, None)
            .await
            .map(|_| ())
    }

    /// 读会话的父会话 ID：取可达视图最前的 init 条目（读取失败按「未知」处理）。
    async fn parent_of(&self, session_id: &SessionId) -> Option<SessionId> {
        let params = ReadParams {
            limit: Some(1),
            ..ReadParams::default()
        };
        let records = self
            .inner
            .transcript
            .api
            .read_events(&TranscriptTarget::Session(session_id.clone()), &params)
            .await
            .ok()?;
        records
            .first()
            .and_then(|record| match project(&record.entry) {
                Projected::Init(info) => info.parent_session_id,
                _ => None,
            })
    }
}

/// 锚点 → 视图中的修订号：uuid 优先，其次客户端可见的消息 ID。
fn resolve_anchor(records: &[EntryRecord], anchor: &MessageAnchor) -> Result<u64, ForkError> {
    match anchor {
        MessageAnchor::TranscriptUuid(uuid) => records
            .iter()
            .find(|record| record.entry.get("uuid").and_then(Value::as_str) == Some(uuid.as_str()))
            .map(|record| record.revision)
            .ok_or(ForkError::AnchorNotFound),
        MessageAnchor::MessageId(message_id) => records
            .iter()
            .find_map(|record| match project(&record.entry) {
                Projected::Message(message) if &message.head().id == message_id => {
                    Some(record.revision)
                }
                _ => None,
            })
            .ok_or(ForkError::AnchorNotFound),
    }
}

/// `session/created` 的附带参数：订阅方据此知道这不是普通新建，而是从哪个会话分叉出来的。
fn fork_params(
    source_session_id: &SessionId,
    mode: ForkMode,
    agent_id: Option<&str>,
    parent_type: ParentType,
) -> std::collections::BTreeMap<String, Value> {
    let mut params = std::collections::BTreeMap::new();
    if let Some(agent_id) = agent_id {
        params.insert("agentId".to_owned(), Value::from(agent_id));
    }
    params.insert(
        "parentSessionId".to_owned(),
        Value::from(source_session_id.as_str()),
    );
    params.insert(
        "forkMode".to_owned(),
        Value::from(match mode {
            ForkMode::Clone => "clone",
            ForkMode::Branch => "branch",
        }),
    );
    params.insert(
        "parentType".to_owned(),
        Value::from(match parent_type {
            ParentType::Root => "root",
            ParentType::ForkRoot => "fork_root",
            ParentType::Parent => "parent",
        }),
    );
    params
}

/// 读取源会话的错误映射：路由失败或会话没有转录都按「会话不存在」报告。
fn map_read_error(error: TranscriptError) -> ForkError {
    match error {
        TranscriptError::BackendUnavailable { .. } | TranscriptError::DeleteFenced { .. } => {
            ForkError::SessionNotFound
        }
        other => ForkError::Persistence(format!("{other:?}")),
    }
}

/// fork 转录的错误映射：此时源会话已知，失败都是持久化问题。
fn map_fork_error(error: TranscriptError) -> ForkError {
    match error {
        // 后端没有实现派生：与「后端不支持 fork」同义，调用方可以据此降级。
        TranscriptError::BackendUnavailable { .. } => ForkError::Unsupported,
        other => ForkError::Persistence(format!("{other:?}")),
    }
}

/// 会话登记的错误映射。
fn map_session_error(error: SessionError) -> ForkError {
    match error {
        SessionError::InvalidInput(reason) => ForkError::InvalidInput(reason),
        SessionError::AlreadyExists => {
            ForkError::InvalidInput("target session already exists".into())
        }
        SessionError::NotFound => ForkError::SessionNotFound,
        other => ForkError::Persistence(format!("{other:?}")),
    }
}
