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
//! 恢复链把刚写下的历史载入内存视图并发布 `session-management/session/state-restored` → ⑦ 发布 `session-management/session/created`
//! （对订阅方而言这是一次新建，元数据初值 hook 要走一次）→ ⑧ 透传自定义标题 →
//! ⑨ 登记失败时删除刚建的转录，不留下无人认领的文件。
//!
//! # 不落盘形态
//! `ForkOptions::disable_persistence` 为真时分叉不写任何转录：④ 不再调转录层的 fork，而是把可达
//! 视图（按锚点截断）逐条重放进新会话的内存消息日志，⑥ 改走 `register_in_memory` 登记——不写 init
//! 条目、不发布 `state-restored`，会话关闭即从注册表消失。该形态只有一份内存视图：`full` 没有落盘
//! 对象可保留，`Branch` 没有可共享的基线，因此 `full` 被忽略、`Branch` 直接拒绝。
//!
//! 登记用恢复而不是创建：fork 的历史已经在盘上，创建路径只会得到一个空视图（会话创建不重读
//! 转录）。`session-management/session/created` 在登记之后发布：注册表里此时已是可读的会话，订阅方拿到事件就能读到
//! 历史；先 `state-restored` 后 `created` 的顺序也是 `session-meta` 的期望——恢复先重放已持久化的
//! 元数据，创建再补初值，两者不会互相覆盖。
//!
//! 源会话全程只读。
//!
//! # `created` 的附带参数
//! 分叉没有创建请求，`session-management/session/created` 的参数由 [`ForkOrigin`] 合成：显式标记 `isFork`、来源会话、
//! 内容形态、父类型与子代理标识，给出 `custom_title` 时再附带 `title`（与创建请求同名，标题插件按
//! 同一条路径写入）。session-meta 据此把来源会话的元数据补进新会话；键名与解析只在
//! [`super::fork_origin`] 一处。

use context_management_contracts::context::context_token_meter::PermissionMode;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::session::{
    ForkError, ForkMode, ForkOptions, ForkOutcome, SessionApi, SessionCreatedPayload,
};
use context_management_contracts::session::session_meta::{MetaValue, SetSessionMetaParams};
use context_management_contracts::session::{
    MessageAnchor, ParentType, SessionDirectory, SessionError, SessionResponse,
};
use context_management_contracts::transcript::transcript::{
    EntryRecord, EntryType, ReadParams, TranscriptError, TranscriptTarget,
};
use context_management_contracts::transcript::{
    TranscriptForkContent, TranscriptForkLocation, TranscriptForkRequest,
};
use core_contracts::SessionId;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::Session;
use super::codec::{
    CwdMetaChange, InitInfo, Projected, cwd_meta_change, init_entry, parse_permission_mode,
    permission_mode_name, project,
};
use super::fork_origin::{ForkOrigin, ForkRequestParams};
use super::ids::{generate_session_id, new_random, now_iso8601};
use super::lifecycle::next_generation;
use super::registry::SessionEntry;
use super::replay::{ReplayOptions, replay_view};
use super::restore::replay_records;
use crate::codeagent::session_meta::projection::TITLE_PLUGIN_NAME;
use crate::codeagent::session_meta_title::CUSTOM_TITLE;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session";
/// 权限插件写入会话元数据的写入方名：读取来源会话当前生效的权限模式时使用。
const PERMISSION_MODE_META_PLUGIN: &str = "codeagent.permission";

impl Session {
    /// 读源会话的可达视图；空结果按会话不存在处理。
    async fn read_source(&self, session_id: &SessionId) -> Result<Vec<EntryRecord>, ForkError> {
        let records = self
            .inner
            .transcript
            .api
            .read_events(
                &TranscriptTarget::Session(session_id.clone()),
                &ReadParams::default(),
            )
            .await
            .map_err(map_read_error)?;
        Ok(replay_view(&records, &ReplayOptions::default()))
    }

    /// 分叉的完整流程；语义见 [`SessionApi::fork_session`]。
    pub(crate) async fn fork_session_inner(
        &self,
        source_session_id: &SessionId,
        options: ForkOptions,
    ) -> Result<ForkOutcome, ForkError> {
        self.ensure_exists(source_session_id)
            .await
            .map_err(map_session_error_to_fork)?;
        let (records, init) = self.read_fork_source(source_session_id).await?;
        // 分叉继承源会话的真实工作目录：已登记会话取真实目录，未登记的按转录最后一条 cwd
        // 元数据事实回退 init 记录目录；不取 worktree 临时切换后的当前目录，也不取创建目录。
        let source_cwd = self.fork_source_cwd(source_session_id, &records, &init);
        // 分叉继承来源会话当前生效的权限模式：权限插件写在元数据里的值优先，读不到时回退 init
        // 条目记录的创建模式。原始模式名继续向下传递，保留权限插件注册的自定义模式。
        let source_permission_mode = self
            .fork_source_permission_mode(source_session_id, &init)
            .await;
        let inherited_permission_mode = source_permission_mode
            .as_deref()
            .and_then(parse_permission_mode)
            .or(init.permission_mode)
            .unwrap_or(PermissionMode::Default);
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
        // 落点形态：给出 `agent_id` 即子代理形态，落源会话目录的 `subagents/`；文件名用的是
        // 子会话 ID（按会话 ID 才能两级反查）。
        let target_session_id = generate_session_id(new_random());
        let parent_type = match options.agent_id.as_ref() {
            Some(_) => ParentType::Parent,
            None => ParentType::ForkRoot,
        };
        let (copied_records, path) = if options.disable_persistence {
            // 不落盘形态只有一个内存视图，没有可与父会话共享的持久化基线：分支语义无从表达。
            if options.mode == ForkMode::Branch {
                return Err(ForkError::InvalidInput(
                    "a branch fork needs a persisted baseline and cannot be kept in memory".into(),
                ));
            }
            let copied = self.fork_in_memory(
                source_session_id,
                &target_session_id,
                &init,
                &source_cwd,
                &records,
                anchor_revision,
                parent_type,
                inherited_permission_mode,
            )?;
            (copied, None)
        } else {
            let (copied, path) = self
                .fork_persisted(
                    source_session_id,
                    &target_session_id,
                    &options,
                    &init,
                    &source_cwd,
                    anchor_revision,
                    source_next,
                    parent_type,
                    inherited_permission_mode,
                )
                .await?;
            (copied, Some(path))
        };
        // 登记之后发布 `session-management/session/created` 并等待订阅方：订阅方此时已能读到会话与历史，
        // 它们的创建期写入（hook、日期附件、分叉元数据继承等）要在返回前完成。参数由
        // `ForkOrigin` 统一组装（显式分叉标记、来源、形态、父类型，以及分叉请求给出的自定义
        // 标题与不落盘标记），订阅方按同一处键名解析。
        self.inner
            .events
            .created(
                &target_session_id,
                SessionCreatedPayload {
                    cwd: source_cwd.clone(),
                    params: ForkOrigin::new(
                        source_session_id.clone(),
                        options.mode,
                        options.agent_id.clone(),
                    )
                    .into_create_params(ForkRequestParams {
                        title: options.custom_title.as_deref(),
                        disable_persistence: options.disable_persistence,
                        permission_mode: source_permission_mode.as_deref(),
                    }),
                    parent_session_id: Some(source_session_id.clone()),
                    parent_type,
                },
            )
            .await;
        self.register_custom_title(&target_session_id, options.custom_title.as_deref())
            .await;
        Ok(ForkOutcome {
            session_id: target_session_id,
            mode: options.mode,
            path,
            parent_session_id: source_session_id.clone(),
            copied_records,
        })
    }

    /// 读分叉源：可达视图（模型视图，压缩后）与链头的 init 条目。会话不存在、缺 init 条目、没有
    /// 任何对话这三种「没有可复制内容」的情形都在这里统一报告。
    async fn read_fork_source(
        &self,
        source_session_id: &SessionId,
    ) -> Result<(Vec<EntryRecord>, InitInfo), ForkError> {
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
        if !records
            .iter()
            .any(|record| matches!(project(&record.entry), Projected::Message(_)))
        {
            return Err(ForkError::InvalidInput("no conversation to branch".into()));
        }
        Ok((records, init))
    }

    /// 来源会话当前生效的权限模式：权限插件写入会话元数据里的值优先，读不到时回退 init
    /// 条目记录的创建模式；两者都没有时返回 `None`。
    async fn fork_source_permission_mode(
        &self,
        source_session_id: &SessionId,
        init: &InitInfo,
    ) -> Option<String> {
        let stored = self
            .inner
            .meta
            .api
            .get_session_meta(
                source_session_id,
                PERMISSION_MODE_META_PLUGIN,
                permission_contracts::PERMISSION_MODE_META_NAME,
            )
            .await
            .ok()
            .flatten()
            .and_then(|value| {
                value
                    .as_str()
                    .map(str::trim)
                    .filter(|mode| !mode.is_empty())
                    .map(str::to_owned)
            });
        stored.or_else(|| {
            init.permission_mode
                .map(|mode| permission_mode_name(mode).to_owned())
        })
    }

    /// 分叉继承的目录：源会话真实工作目录（`session_cwd`）。
    ///
    /// 已登记会话直接取上下文；未登记会话按转录最后一条 cwd 元数据事实取值，没有事实时取
    /// init 记录的创建目录。worktree 的临时当前目录不是来源，避免分叉会话落进临时工作树。
    fn fork_source_cwd(
        &self,
        source_session_id: &SessionId,
        records: &[EntryRecord],
        init: &InitInfo,
    ) -> PathBuf {
        if let Ok(cwd) = self.get_session_cwd(source_session_id) {
            return cwd;
        }
        let mut metadata_cwd = None;
        for record in records {
            match cwd_meta_change(&record.entry) {
                CwdMetaChange::Set(directory) => metadata_cwd = Some(directory),
                CwdMetaChange::Cleared => metadata_cwd = None,
                CwdMetaChange::NotCwd => {}
            }
        }
        metadata_cwd.unwrap_or_else(|| init.cwd.clone())
    }

    /// 落盘分叉：调转录层写目标文件，再补写新会话的 init 条目并按恢复链登记（历史因此立即进入
    /// 内存视图）；登记失败时删除刚建的转录，不留下无人认领的文件。返回复制的记录条数与文件路径。
    async fn fork_persisted(
        &self,
        source_session_id: &SessionId,
        target_session_id: &SessionId,
        options: &ForkOptions,
        init: &InitInfo,
        cwd: &Path,
        anchor_revision: Option<u64>,
        source_next: u64,
        parent_type: ParentType,
        permission_mode: PermissionMode,
    ) -> Result<(u64, PathBuf), ForkError> {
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
        let registered = self
            .register_forked_session(
                target_session_id,
                source_session_id,
                init,
                cwd,
                parent_type,
                permission_mode,
            )
            .await;
        if let Err(error) = registered {
            // 回滚：删除刚建的转录，避免留下无人认领的文件。
            let _ = self
                .inner
                .transcript
                .api
                .delete_transcript(target_session_id, true)
                .await;
            return Err(map_session_error(error));
        }
        Ok((report.copied_records, report.path))
    }

    /// 透传自定义标题：登记失败不影响 fork 结果，留待会话自身的标题机制补全。
    async fn register_custom_title(&self, target_session_id: &SessionId, title: Option<&str>) {
        let Some(title) = title.map(str::trim).filter(|title| !title.is_empty()) else {
            return;
        };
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
            agent_telemetry::event!(
                Warn,
                "fork_custom_title_not_registered",
                session_id = target_session_id.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = target_session_id.as_str(),
                "error.type" = crate::diagnostics::meta_error_type(&error),
                "fork_custom_title_not_registered"
            );
        }
    }

    /// 不落盘分叉：把源会话的可达视图复制进只存在于进程内存的新会话，不写任何转录文件。
    ///
    /// 复制的是**模型视图**（压缩后的可达消息），因此 `full` 在这里没有落盘对象可保留：不落盘会话
    /// 的会话内容就是这份视图。`cut` 是闭区间上界（锚点修订号），`None` 表示复制到最新。
    ///
    /// 登记成功后调用方发布 `session-management/session/created`；关闭会话时条目直接从注册表移除，没有 flush。因此
    /// `list_children` 与转录摘要都看不到它——父会话派生关系只留在注册表里（关闭父会话时据此收尾）。
    ///
    /// 返回复制的消息条数。
    fn fork_in_memory(
        &self,
        source_session_id: &SessionId,
        target_session_id: &SessionId,
        init: &InitInfo,
        cwd: &Path,
        records: &[EntryRecord],
        cut: Option<u64>,
        parent_type: ParentType,
        permission_mode: PermissionMode,
    ) -> Result<u64, ForkError> {
        let kept: Vec<&EntryRecord> = records
            .iter()
            .filter(|record| cut.is_none_or(|cut| record.revision <= cut))
            .collect();
        let (log, dropped_unreadable) = replay_records(
            kept.iter().copied(),
            target_session_id,
            self.inner.config.swap_dir(target_session_id),
            self.inner.config.swap_ram_budget(),
        )
        .map_err(|error| ForkError::Persistence(error.to_string()))?;
        if dropped_unreadable > 0 {
            agent_telemetry::event!(
                Debug,
                "transcript_entry_dropped_on_fork",
                session_id = target_session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = target_session_id.as_str(),
                count = dropped_unreadable,
                kind = "unreadable_message",
                "transcript_entry_dropped_on_fork"
            );
        }
        let copied_records = kept
            .iter()
            .filter(|record| matches!(project(&record.entry), Projected::Message(_)))
            .count();
        // 工作区沿用源会话真实工作目录与 init 记录的工作区标识：分叉不改变工作目录，
        // 也不产生新的工作区标识。
        let workspace = SessionDirectory {
            id: init.workspace_id.clone(),
            cwd: Some(cwd.to_path_buf()),
        };
        let context = self.new_context(
            target_session_id,
            workspace,
            cwd,
            Some(source_session_id.clone()),
        );
        let (created_at_ms, _) = (self.inner.clock)();
        let entry = SessionEntry {
            context,
            log,
            summary: None,
            generation: next_generation(),
            created_at_ms,
            permission_mode,
            disable_persistence: true,
            disposed: false,
            // 子代理形态（给出 `agent_id`）仍标 `Parent`：内存里没有转录落点，父子关系只剩注册表
            // 这一份，关闭父会话时按它连带收尾。
            parent_type: Some(parent_type),
            write_lock: Arc::default(),
        };
        self.register_in_memory(entry).map_err(map_session_error)?;
        Ok(u64::try_from(copied_records).unwrap_or(u64::MAX))
    }

    /// 下级会话查询；语义见 [`SessionApi::list_children`]。
    pub(crate) async fn list_children_inner(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<SessionResponse>, ForkError> {
        self.ensure_exists(session_id)
            .await
            .map_err(map_session_error_to_fork)?;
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
        cwd: &Path,
        parent_type: ParentType,
        permission_mode: PermissionMode,
    ) -> Result<(), SessionError> {
        let entry = init_entry(
            target_session_id,
            cwd,
            permission_mode,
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

    /// 读会话的父会话 ID：取转录中最新的 init 条目（读取失败按「未知」处理）。
    ///
    /// 优先按 `SessionInit` 过滤，避免为取一条 init 把整份转录重放一遍；branch 形态的父会话 init
    /// 已在基线拼接时剔除，剩下的 init 就是本会话自己的。
    async fn parent_of(&self, session_id: &SessionId) -> Option<SessionId> {
        let params = ReadParams {
            select: Some(vec![EntryType::SessionInit]),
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

/// 存在性检查的会话错误映射到分叉错误。
fn map_session_error_to_fork(error: SessionError) -> ForkError {
    match error {
        SessionError::NotFound => ForkError::SessionNotFound,
        other => ForkError::Persistence(format!("{other:?}")),
    }
}
