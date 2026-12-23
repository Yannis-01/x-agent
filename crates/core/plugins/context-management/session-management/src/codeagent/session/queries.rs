//! `session` 插件的查询：会话列表、会话详情、会话存在性判定、跨项目恢复判定与导出，以及它们共用
//! 的 init 条目读取和标题回退链。
//!
//! `SessionApi` 的实现块只有一处（`session.rs`），那里把这五个方法逐行转发到本模块的固有方法
//! `Session::list_sessions` / `Session::get_session` / `Session::session_exists` /
//! `Session::check_cross_project_resume` / `Session::export_session`。
//!
//! 身份信息的来源按"注册表 → init 条目 → 转录摘要"回退：已登记的会话以注册表为准，未登记的会话
//! 只读转录链头的 init 条目（`Session::load_init`），不加载整个转录。注册表锁绝不跨 `await`
//! 持有：查表只取值的副本，读转录与读元数据都在锁释放之后进行。

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Arc;

use context_management_contracts::session::service::{SessionViewLog, SessionViewSlot};
use context_management_contracts::session::session_meta::{MetaError, MetaSnapshot, MetaValue};
use context_management_contracts::session::{
    CrossProjectResumeResult, ExportResponse, ListSessionsParams, Message, ParentType,
    SessionError, SessionInfo, SessionResponse, SessionTime,
};
use context_management_contracts::transcript::{
    EntryType, ReadParams, TranscriptError, TranscriptSummary, TranscriptTarget,
};
use core_contracts::SessionId;
use futures_executor::block_on;
use futures_util::StreamExt;
use serde_json::Value;

use super::codec::{CWD_META_FIELD, InitInfo, Projected, is_placeholder_title, project};
use super::ids::APP_VERSION;
use super::list_filter::{ListFilter, Listed, canonical_or_self, same_directory};
use super::message_store::{MessageStore, MessageStoreError, SlotId, SlotMeta};
use super::session::{Session, map_session_error};
use crate::codeagent::session_export::{
    ExportError, ExportRequest, ExportRevision, SessionExport, subagents_enabled,
};

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session";

/// `project_id` 的固定取值：没有多项目的概念。
const PROJECT_ID: &str = "default";

/// 元数据字段名：用户设置的标题。
pub const META_CUSTOM_TITLE: &str = "custom_title";
/// 元数据字段名：AI 生成的标题。
pub const META_AI_TITLE: &str = "ai_title";
/// 元数据字段名：首条 prompt。
pub const META_FIRST_PROMPT: &str = "first_prompt";
/// 元数据字段名：标签。
pub const META_TAG: &str = context_management_contracts::session::session_meta_tag::TAG_NAME;
/// 归档会话的标签值。
pub const ARCHIVED_TAG: &str =
    context_management_contracts::session::session_meta_tag::ARCHIVED_TAG;
/// 标题回退链的终点。
pub const DEFAULT_TITLE: &str = "(session)";

/// 标题回退链（AR-SE-39）：`custom_title` 非占位 → `ai_title` → 元数据里的首条 prompt →
/// [`DEFAULT_TITLE`]。
///
/// 占位降级只作用于 `custom_title`；`ai_title` 与首条 prompt 按原值使用，纯空白的视为没有。
/// 首条 prompt 统一取标题插件落在 session-meta 的 `first_prompt`；`first_prompt` 参数仅供导出
/// 文件名等已经持有消息文本的调用方作缺省回退，会话列表/详情不传转录摘要里的值。
/// 元数据值不是字符串时同样视为没有。
pub fn resolve_title(metas: &HashMap<String, MetaValue>, first_prompt: Option<&str>) -> String {
    if let Some(title) =
        meta_text(metas, META_CUSTOM_TITLE).filter(|title| !is_placeholder_title(title))
    {
        return title.to_owned();
    }
    meta_text(metas, META_AI_TITLE)
        .filter(|title| non_blank(title))
        .or_else(|| meta_text(metas, META_FIRST_PROMPT).filter(|title| non_blank(title)))
        .or(first_prompt.filter(|title| non_blank(title)))
        .map_or_else(|| DEFAULT_TITLE.to_owned(), str::to_owned)
}

/// 跨项目恢复命令：先切到原项目目录，再以品牌名恢复会话。
pub fn resume_command(brand: &str, directory: &Path, session_id: &SessionId) -> String {
    format!(
        "cd {}\n{brand} --sessions {session_id}",
        directory.display()
    )
}

/// 已登记会话的身份：注册表里的当前目录、创建时的工作目录、父会话、登记时刻与持久化开关。
struct Registered {
    /// 当前工作目录。
    cwd: PathBuf,
    /// 恢复得到的转录摘要缓存。
    summary: Option<TranscriptSummary>,
    /// 登记的父子形态。
    parent_type: Option<ParentType>,
    /// 创建会话时的工作目录（恢复的会话取转录 init 条目记录的目录），`cd` 不影响它。
    original_cwd: PathBuf,
    /// 父会话。
    parent_id: Option<SessionId>,
    /// 登记时刻（epoch 毫秒）。
    created_at_ms: u64,
    /// 是否禁用持久化。
    disable_persistence: bool,
}

/// `/message` 流式响应的槽位快照：只复制槽位引用与共享分页存储句柄，不复制消息正文。
#[derive(Clone)]
pub(crate) struct MessageStreamSnapshot {
    slots: Arc<[SlotId]>,
    store: Arc<MessageStore>,
    has_compact_boundary: bool,
}

impl MessageStreamSnapshot {
    pub(crate) fn slots(&self) -> &[SlotId] {
        &self.slots
    }

    pub(crate) fn has_compact_boundary(&self) -> bool {
        self.has_compact_boundary
    }

    pub(crate) fn slot_meta(&self, slot: SlotId) -> Option<SlotMeta> {
        self.store.slot_meta(slot)
    }

    pub(crate) fn load(&self, slot: SlotId) -> Result<Message, MessageStoreError> {
        self.store.load(slot)
    }

    pub(crate) fn load_many(&self, slots: &[SlotId]) -> Result<Vec<Message>, MessageStoreError> {
        self.store.load_many(slots)
    }
}

pub(crate) struct ViewLogSnapshot {
    slots: Arc<[SlotId]>,
    store: Arc<MessageStore>,
}

impl SessionViewLog for ViewLogSnapshot {
    fn len(&self) -> usize {
        self.slots.len()
    }

    fn slot(&self, index: usize) -> Result<Option<SessionViewSlot>, SessionError> {
        let Some(slot) = self.slots.get(index).copied() else {
            return Ok(None);
        };
        let meta = self
            .store
            .slot_meta(slot)
            .ok_or_else(|| SessionError::Internal("view slot metadata unavailable".into()))?;
        Ok(Some(SessionViewSlot {
            message_id_hash: meta.message_id_hash,
            is_user: meta.flags.is_user_message(),
            is_assistant: meta.flags.is_assistant(),
            assistant_has_text: meta.flags.assistant_has_text(),
            empty_message_id: meta.flags.empty_message_id(),
        }))
    }

    fn message(&self, index: usize) -> Result<Option<Message>, SessionError> {
        let Some(slot) = self.slots.get(index) else {
            return Ok(None);
        };
        self.store
            .load(*slot)
            .map(Some)
            .map_err(|error| SessionError::Internal(error.to_string()))
    }
}

/// 组装会话响应所需的事实：身份信息来自注册表或 init 条目，大小、消息数与修改时间取自转录
/// 摘要，标题与首条 prompt 取自 session-meta。
struct Facts {
    /// 会话目录；未知时为空路径。
    directory: PathBuf,
    /// 父会话。
    parent_id: Option<SessionId>,
    /// 父子关系形态：只有「转录落在父会话目录的 `subagents/` 下」这一件由路径直接证明的事才填
    /// [`ParentType::Parent`]，其余情况留 `None`（`root` / `fork_root` 需要 init 记录，这里不猜）。
    parent_type: Option<ParentType>,
    /// 创建该会话的应用版本；`None` 表示取当前版本。
    version: Option<String>,
    /// 创建时刻（epoch 毫秒）；`None` 表示取转录摘要的 `created_at`。
    created: Option<u64>,
    /// 会话的全部元数据。
    metas: HashMap<String, MetaValue>,
}

impl Facts {
    /// 以 init 条目记录的身份组装：目录取元数据里的当前目录（没有时取 init 条目），父会话与版本
    /// 取 init 条目；没有 init 条目且没有当前目录时目录为空路径。
    ///
    /// `sub_session_parent` 是子代理扫描给出的父会话（只有 `withSubSession` 打开、或按父会话查询时
    /// 才有值）：它同时说明「这条会话的转录在父会话目录的 `subagents/` 下」，因此形态记 `Parent`。
    fn from_init(
        init: Option<InitInfo>,
        metas: HashMap<String, MetaValue>,
        created: Option<u64>,
        sub_session_parent: Option<SessionId>,
    ) -> Self {
        let directory = current_directory(init.as_ref(), &metas);
        let parent_id = init
            .as_ref()
            .and_then(|init| init.parent_session_id.clone())
            .or_else(|| sub_session_parent.clone());
        Self {
            directory,
            parent_id,
            parent_type: sub_session_parent.map(|_| ParentType::Parent),
            version: init.and_then(|init| init.version),
            created,
            metas,
        }
    }
}

impl Session {
    /// 读取会话的 init 条目：自修订 0 正向取 1 条并投影。链头不是 init 条目（消息或其他条目）
    /// 时为 `None`；无后端可路由（会话没有转录）同样为 `None`，其余读取失败原样报告。
    ///
    /// init 条目是会话身份（目录、父会话、版本），压缩边界切断链之后仍要沿 `logicalParentUuid`
    /// 回到链头，所以这里固定 `keep_pre_compact`，与「展示是否包含压缩前消息」的设置无关。
    pub(crate) async fn load_init(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<InitInfo>, SessionError> {
        self.load_init_at(TranscriptTarget::Session(session_id.clone()))
            .await
    }

    /// 按给定读取目标取本会话的 init 条目；语义同 [`Self::load_init`]。
    ///
    /// 直接按 `SessionInit` 过滤：原始读取不重放，branch 形态的基线拼接又已剔除父会话 init，
    /// 命中项就是本会话自己的 init，不必为一条 init 重放整份转录。
    /// `SubSession` 目标只按父会话精确定位，因此「读不到」既表示文件不存在，也表示这条会话不在该
    /// 父会话目录下——调用方按 `NotFound` 处理。
    async fn load_init_at(
        &self,
        target: TranscriptTarget,
    ) -> Result<Option<InitInfo>, SessionError> {
        let params = ReadParams {
            select: Some(vec![EntryType::SessionInit]),
            limit: Some(1),
            ..ReadParams::default()
        };
        match self
            .inner
            .transcript
            .api
            .read_events(&target, &params)
            .await
        {
            Ok(records) => Ok(records
                .first()
                .and_then(|record| match project(&record.entry) {
                    Projected::Init(info) => Some(info),
                    Projected::Message(_) | Projected::Other => None,
                })),
            Err(TranscriptError::BackendUnavailable { .. }) => Ok(None),
            Err(error) => Err(map_session_error(error)),
        }
    }

    /// 列表批量 metadata 读取：只有扫描证明缓存已覆盖转录尾部的会话才走批量快照，
    /// 其余由单条富化回退完整 reconcile。
    async fn cached_list_metas(
        &self,
        summaries: &[TranscriptSummary],
    ) -> HashMap<SessionId, MetaSnapshot> {
        let session_ids: Vec<SessionId> = summaries
            .iter()
            .map(|summary| summary.session_id.clone())
            .collect();
        let max_revisions: HashMap<SessionId, u64> = match self.inner.list_facts.get() {
            Some(service) => service
                .api
                .max_revisions(&session_ids)
                .await
                .into_iter()
                .collect(),
            None => HashMap::new(),
        };
        let expected: Vec<(SessionId, u64)> = session_ids
            .iter()
            .filter_map(|session_id| {
                max_revisions
                    .get(session_id)
                    .map(|revision| (session_id.clone(), *revision))
            })
            .collect();
        if expected.is_empty() {
            return HashMap::new();
        }
        self.inner
            .meta
            .api
            .get_session_metas_cached_batch(&expected)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(
                    target: LOG_TARGET,
                    { "error.type" = crate::diagnostics::meta_error_type(&error) },
                    "session_meta_batch_read_failed"
                );
                HashMap::new()
            })
    }

    /// 读取单条列表项的 init 与元数据；并发上限由调用方控制，顺序在收集后恢复。
    async fn enrich_listed(
        &self,
        summary: TranscriptSummary,
        sub_session_parent: Option<SessionId>,
        cached_meta: Option<MetaSnapshot>,
    ) -> Listed {
        let init = self
            .load_init(&summary.session_id)
            .await
            .unwrap_or_else(|error| {
                agent_telemetry::event!(
                    Warn,
                    "session_init_unavailable",
                    session_id = summary.session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = summary.session_id.as_str(),
                    "error.type" = crate::diagnostics::session_error_type(&error),
                    "session_init_unavailable"
                );
                None
            });
        let metas = match cached_meta {
            Some(snapshot) => session_metas_from_snapshot(snapshot),
            None => self.session_metas(&summary.session_id).await,
        };
        Listed {
            summary,
            init,
            metas: metas.by_name,
            team: metas.team,
            sub_session_parent,
        }
    }

    /// 列出会话（AR-SE-36~38）：
    ///
    /// 1. 取全部转录摘要；扫描失败 → `Transcript`。
    /// 2. 逐个摘要富化：读 init 条目（失败视为没有 init，warn）与会话元数据（失败视为空，warn）。
    /// 3. 过滤：标题回退到 [`DEFAULT_TITLE`] 的会话（没有任何标题与用户消息）一律不列出；
    ///    `scope = Project` 而未给出 `directory` 时取当前目录；给出 `directory` 且 `scope`
    ///    不是 `All` 时只保留目录相同的会话（双方规范化后比较，规范化失败时比较原路径）；未指定
    ///    `include_archived = true` 时剔除 `tag = archived` 的会话；`search` 大小写不敏感地匹配
    ///    标题、tag、首条 prompt 或任一字符串元数据值；`start`/`end` 是 `updated_at` 的闭区间；
    ///    `workspace_id` 等于 init 条目记录的工作区。
    ///    `path` 是目录前缀、`roots` 只保留没有父会话的会话、`include_worktrees` 把目录所在仓库的
    ///    检出并入目录匹配、`exclude_team` 剔除带团队归属的会话，全部条件都在
    ///    [`ListFilter`] 里判定。
    /// 4. 按 `updated_at` 降序（相同时按会话 ID 升序）排列，先跳过 `offset` 个再取 `limit` 个。
    ///
    /// `exclude_current_session` 不在这里判定：会话服务不持有活跃会话，传输层取到当前会话后剔除
    /// （见 `session_http` 的列表处理）。
    pub(super) async fn list_sessions(
        &self,
        params: ListSessionsParams,
    ) -> Result<Vec<SessionResponse>, SessionError> {
        // 转录层只做扫描裁剪：分页由会话层在过滤、排序后统一执行，`exclude_current_session`
        // 由传输层处理；其余筛选条件原样透传给兼容插槽，避免它每次遍历全部历史会话。
        let scan_params = ListSessionsParams {
            limit: None,
            offset: None,
            exclude_current_session: None,
            ..params.clone()
        };
        let mut summaries = self
            .inner
            .transcript
            .api
            .list_transcripts(&scan_params)
            .await
            .map_err(map_session_error)?;
        // 子代理会话的转录不在主扫描里（它们落在父会话目录的 `subagents/` 下）；开关打开时并进来，
        // 与主会话一起过滤、排序、分页。扫描结果直接给出父会话。
        let mut sub_session_parents: HashMap<SessionId, SessionId> = HashMap::new();
        if params.with_sub_session == Some(true) {
            for listed in self
                .inner
                .transcript
                .api
                .list_sub_transcripts(&scan_params, None)
                .await
                .map_err(map_session_error)?
            {
                sub_session_parents
                    .insert(listed.summary.session_id.clone(), listed.parent_session_id);
                summaries.push(listed.summary);
            }
        }
        let filter = ListFilter::resolve(&params)?;
        let mut cached_metas = self.cached_list_metas(&summaries).await;
        let work: Vec<(usize, TranscriptSummary, Option<MetaSnapshot>)> = summaries
            .into_iter()
            .enumerate()
            .map(|(index, summary)| {
                let cached = cached_metas.remove(&summary.session_id);
                (index, summary, cached)
            })
            .collect();
        let mut enriched: Vec<(usize, Listed)> =
            futures_util::stream::iter(work.into_iter().map(|(index, summary, cached)| {
                let sub_session_parent = sub_session_parents.get(&summary.session_id).cloned();
                async move {
                    let listed = self
                        .enrich_listed(summary, sub_session_parent, cached)
                        .await;
                    (index, listed)
                }
            }))
            .buffer_unordered(16)
            .collect()
            .await;
        enriched.sort_by_key(|(index, _)| *index);
        let mut sessions: Vec<Listed> = enriched.into_iter().map(|(_, listed)| listed).collect();
        sessions.retain(|session| filter.matches(session));
        sessions.sort_by(|a, b| {
            b.summary
                .updated_at
                .cmp(&a.summary.updated_at)
                .then_with(|| a.summary.session_id.cmp(&b.summary.session_id))
        });
        let page = sessions.into_iter().skip(params.offset.unwrap_or(0));
        let page: Vec<Listed> = match params.limit {
            Some(limit) => page.take(limit).collect(),
            None => page.collect(),
        };
        Ok(page
            .into_iter()
            .map(|listed| {
                let Listed {
                    summary,
                    init,
                    metas,
                    team: _,
                    sub_session_parent,
                } = listed;
                assemble(
                    &summary.session_id,
                    Facts::from_init(init, metas, Some(summary.created_at), sub_session_parent),
                    Some(&summary),
                )
            })
            .collect())
    }

    /// 只读访问当前视图日志：仅对已登记会话生效，不触发开会话/恢复等副作用。
    pub(crate) fn view_log_snapshot(
        &self,
        session_id: &SessionId,
    ) -> Result<ViewLogSnapshot, SessionError> {
        if self.registered(session_id)?.is_none() {
            return Err(SessionError::NotFound);
        }
        let (slots, store) = self.with_entry(session_id, |entry| {
            (
                Arc::<[SlotId]>::from(entry.log.view_slots()),
                entry.log.store(),
            )
        })?;
        Ok(ViewLogSnapshot { slots, store })
    }

    /// 为 `/message` 构造槽位快照；未登记会话先按断言打开，不物化消息正文。
    pub(crate) async fn message_stream_snapshot(
        &self,
        session_id: &SessionId,
        parent_session_id: Option<&SessionId>,
    ) -> Result<MessageStreamSnapshot, SessionError> {
        if self.registered(session_id)?.is_none() {
            self.open(session_id, None, parent_session_id).await?;
        }
        let (slots, store, has_compact_boundary) = self.with_entry(session_id, |entry| {
            let slots: Arc<[SlotId]> = entry.log.view_slots().into();
            let has_compact_boundary = slots.iter().any(|slot| {
                entry
                    .log
                    .slot(*slot)
                    .is_some_and(|meta| meta.flags.has_compact_boundary())
            });
            (slots, entry.log.store(), has_compact_boundary)
        })?;
        Ok(MessageStreamSnapshot {
            slots,
            store,
            has_compact_boundary,
        })
    }

    /// 读取单个会话（AR-SE-40）：目录、父会话与创建时刻取注册表，未登记时取 init 条目；注册表、
    /// init 条目与转录摘要三处都没有才是 `NotFound`。其余字段同 [`Session::list_sessions`]。
    pub(super) async fn get_session(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionResponse, SessionError> {
        self.ensure_exists(session_id).await?;
        let registered = self.registered(session_id)?;
        let init = if registered.is_none() {
            self.load_init(session_id).await?
        } else {
            None
        };
        // 已登记会话优先使用恢复期缓存摘要，避免 get_session/hook 触发整份转录二次扫描；
        // 未登记、写入后失效或文件大小已变（例如元数据追加）时回退原有摘要路径。
        let cached_summary = match registered
            .as_ref()
            .and_then(|registered| registered.summary.clone())
        {
            Some(summary) => {
                let stale = match self
                    .inner
                    .transcript
                    .api
                    .get_transcript_path(session_id)
                    .await
                {
                    Ok(Some(path)) => std::fs::metadata(&path)
                        .map(|metadata| metadata.len() != summary.file_size)
                        .unwrap_or(false),
                    _ => false,
                };
                (!stale).then_some(summary)
            }
            None => None,
        };
        let (summary, sub_session_parent) = match cached_summary {
            Some(summary) => {
                let parent = registered.as_ref().and_then(|registered| {
                    (registered.parent_type == Some(ParentType::Parent))
                        .then(|| registered.parent_id.clone().unwrap_or_default())
                });
                (Some(summary), parent)
            }
            None => match self.transcript_summary(session_id).await? {
                Some(summary) => (Some(summary), None),
                None => match self.sub_session_summary(session_id).await? {
                    Some((parent, summary)) => (Some(summary), Some(parent)),
                    None => (None, None),
                },
            },
        };
        if registered.is_none() && init.is_none() && summary.is_none() {
            return Err(SessionError::NotFound);
        }
        let metas = self.session_metas(session_id).await;
        let facts = match registered {
            Some(registered) => Facts {
                directory: registered.cwd,
                parent_id: registered.parent_id,
                parent_type: sub_session_parent.map(|_| ParentType::Parent),
                version: None,
                created: Some(registered.created_at_ms),
                metas: metas.by_name,
            },
            None => Facts::from_init(init, metas.by_name, None, sub_session_parent),
        };
        Ok(assemble(session_id, facts, summary.as_ref()))
    }

    /// 按父会话读取子代理会话（`SessionApi::get_sub_session` 的实现）。
    ///
    /// 父会话是**事实断言**：`SubSession` 目标只按 `{父会话目录}/subagents/agent-{id}.jsonl` 定位，
    /// 不回落到全局扫描；定位不到就是 `NotFound`。父子关系由路径本身给出，不需要再读 init 校验。
    pub(super) async fn get_sub_session(
        &self,
        session_id: &SessionId,
        parent_session_id: &SessionId,
    ) -> Result<SessionResponse, SessionError> {
        self.ensure_exists(session_id).await?;
        let registered = self.registered(session_id)?;
        let init = match &registered {
            Some(_) => None,
            None => {
                self.load_init_at(TranscriptTarget::SubSession {
                    session_id: session_id.clone(),
                    parent_session_id: parent_session_id.clone(),
                })
                .await?
            }
        };
        let summary = self.sub_session_summary(session_id).await?;
        // 父会话对不上就当作不存在：路径（磁盘上就是父会话目录）是最强的证据。
        if let Some((found_parent, _)) = summary.as_ref()
            && found_parent != parent_session_id
        {
            return Err(SessionError::NotFound);
        }
        if registered.is_none() && init.is_none() && summary.is_none() {
            return Err(SessionError::NotFound);
        }
        let summary = summary.map(|(_, summary)| summary);
        let metas = self.session_metas(session_id).await;
        let facts = match registered {
            Some(registered) => Facts {
                directory: registered.cwd,
                parent_id: Some(parent_session_id.clone()),
                parent_type: Some(ParentType::Parent),
                version: None,
                created: Some(registered.created_at_ms),
                metas: metas.by_name,
            },
            None => Facts::from_init(init, metas.by_name, None, Some(parent_session_id.clone())),
        };
        Ok(assemble(session_id, facts, summary.as_ref()))
    }

    /// 会话是否存在（`SessionApi::session_exists` 的实现）：进程内登记的会话（含禁用持久化的
    /// 会话）直接存在；未登记的会话交给转录端口判定，只存在于兼容插槽里的历史会话此时被翻译
    /// 并导入主后端。注册表锁不跨 `await`：查表只取是否存在，读转录在锁释放之后进行。
    pub(super) async fn session_exists(
        &self,
        session_id: &SessionId,
    ) -> Result<bool, SessionError> {
        if self.registered(session_id)?.is_some() {
            return Ok(true);
        }
        self.inner
            .transcript
            .api
            .session_exists(session_id)
            .await
            .map_err(SessionError::Transcript)
    }

    /// 会话必须存在；未登记的会话在这里触发存在性检查（兼容插槽会话在此完成翻译导入）。
    pub(super) async fn ensure_exists(&self, session_id: &SessionId) -> Result<(), SessionError> {
        if self.session_exists(session_id).await? {
            Ok(())
        } else {
            Err(SessionError::NotFound)
        }
    }

    /// 会话必须存在且已登记：存在但尚未登记时打开并恢复一次，后续按登记会话操作。
    pub(super) async fn ensure_open(&self, session_id: &SessionId) -> Result<(), SessionError> {
        if self.registered(session_id)?.is_some() {
            return Ok(());
        }
        if !self.session_exists(session_id).await? {
            return Err(SessionError::NotFound);
        }
        self.open(session_id, None, None).await?;
        Ok(())
    }

    /// 跨项目恢复判定（AR-SE-19）：原目录取注册表里的原目录，未登记的会话取 init 条目记录的
    /// 目录，两处都没有 → `NotFound`。新目录与原目录双方规范化后比较（规范化失败时用原路径）：
    /// 相同 → `SameProject`；不同 → `DifferentProject { directory: 原目录, resume_command }`，其中
    /// 原目录是去掉 Windows verbatim 前缀的规范路径（[`simplify_verbatim`]），`cmd` 能直接 `cd`。
    ///
    /// 契约把本方法定义为同步方法，而 init 条目只能经异步的转录端口读取，所以未登记的会话在这里
    /// 阻塞当前线程等一次 [`Session::load_init`]：读取 future 不得依赖当前线程上的执行器继续推进
    /// （定时器、同一线程上尚未运行的任务），否则会一直等下去。注册表锁在读转录之前已经释放。
    pub(super) fn check_cross_project_resume(
        &self,
        session_id: &SessionId,
        new_cwd: &Path,
    ) -> Result<CrossProjectResumeResult, SessionError> {
        if self.registered(session_id)?.is_none() {
            block_on(self.ensure_exists(session_id))?;
        }
        let original = match self.registered(session_id)? {
            Some(registered) => registered.original_cwd,
            None => recorded_directory(block_on(self.load_init(session_id))?)?,
        };
        if same_directory(new_cwd, &original) {
            return Ok(CrossProjectResumeResult::SameProject);
        }
        // 比较用规范形式；交给调用方的目录与命令用普通写法。
        let directory = simplify_verbatim(&canonical_or_self(&original));
        Ok(CrossProjectResumeResult::DifferentProject {
            resume_command: resume_command(&self.inner.config.brand, &directory, session_id),
            directory,
        })
    }

    /// 导出会话为纯文本（AR-SE-45/46/47）：定位输出目录后交给 `session-export` 组件渲染与发布。
    ///
    /// 1. 定位会话与输出目录：已登记取注册表里的工作目录，未登记交给组件按 init 条目记录的目录
    ///    解析，都没有 → `NotFound`；禁用持久化的会话 → `PersistenceDisabled`。
    /// 2. 其余由 [`SessionExport::export`] 完成：显式文件名在任何查找与 I/O 之前校验（调用方不能
    ///    借此写到会话目录之外）；按文件顺序读取全部条目并逐条渲染；文件名缺省取标题回退链；
    ///    以独占创建方式发布，文件已存在 → `FileAlreadyExists`，其他 I/O 失败 → `Internal`。
    ///    是否追加子代理转录由环境变量 `CODEAGENT3_EXPORT_SUBAGENTS` 决定。
    pub(super) async fn export_session(
        &self,
        session_id: &SessionId,
        filename: Option<&str>,
    ) -> Result<ExportResponse, SessionError> {
        let directory = match self.registered(session_id)? {
            Some(registered) if registered.disable_persistence => {
                return Err(SessionError::PersistenceDisabled);
            }
            Some(registered) => Some(registered.cwd),
            None => None,
        };
        let exporter = SessionExport::new(Arc::clone(&self.inner.transcript))
            .with_metas(Arc::clone(&self.inner.meta));
        let receipt = exporter
            .export(
                ExportRequest {
                    session_id: session_id.clone(),
                    revision: ExportRevision::Latest,
                    directory,
                    workspace_id: None,
                    filename: filename.map(str::to_owned),
                    include_subagents: subagents_enabled(),
                },
                None,
            )
            .await
            .map_err(export_error)?;
        Ok(ExportResponse {
            file_path: receipt.file_path,
            filename: receipt.filename,
            message_count: receipt.message_count,
            byte_size: receipt.byte_size,
        })
    }

    /// 已登记会话的身份；未登记为 `None`。
    fn registered(&self, session_id: &SessionId) -> Result<Option<Registered>, SessionError> {
        match self.with_entry(session_id, |entry| Registered {
            // 当前工作目录取工作区 `cwd`；登记值缺席时回退创建时的工作目录
            // （`NOTE(workspace-reserved)` 见 `SessionEntry::workspace_cwd`）。
            cwd: entry.workspace_cwd().to_path_buf(),
            summary: entry.summary.clone(),
            parent_type: entry.parent_type,
            original_cwd: entry.context.original_cwd.clone(),
            parent_id: entry.context.parent_session_id.clone(),
            created_at_ms: entry.created_at_ms,
            disable_persistence: entry.disable_persistence,
        }) {
            Ok(registered) => Ok(Some(registered)),
            Err(SessionError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// 会话的转录摘要；全部摘要里没有它时为 `None`。
    async fn transcript_summary(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<TranscriptSummary>, SessionError> {
        let params = ListSessionsParams::default();
        Ok(self
            .inner
            .transcript
            .api
            .list_transcripts(&params)
            .await
            .map_err(map_session_error)?
            .into_iter()
            .find(|summary| &summary.session_id == session_id))
    }

    /// 子代理会话的摘要与父会话：扫描 `projects/*/{父}/subagents/` 的结果里找它，其余情况为 `None`。
    async fn sub_session_summary(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<(SessionId, TranscriptSummary)>, SessionError> {
        let params = ListSessionsParams::default();
        Ok(self
            .inner
            .transcript
            .api
            .list_sub_transcripts(&params, None)
            .await
            .map_err(map_session_error)?
            .into_iter()
            .find(|listed| &listed.summary.session_id == session_id)
            .map(|listed| (listed.parent_session_id, listed.summary)))
    }

    /// 会话的全部元数据与列表过滤要用的归属标记；读取失败视为空并记 warn。
    ///
    /// 元数据按 `(plugin_name, name)` 保存，这里按字段名展开供会话查询使用：写入方名按字典序
    /// 展开，同名时后者覆盖前者（同一字段通常只有一个写入方）。团队标记在读同一份快照时顺手取，
    /// 不为列表多读一次元数据。
    async fn session_metas(&self, session_id: &SessionId) -> SessionMetas {
        match self.inner.meta.api.get_session_metas(session_id).await {
            Ok(snapshot) => session_metas_from_snapshot(snapshot),
            Err(error) => {
                Self::log_meta_read_failure(session_id, &error);
                SessionMetas::default()
            }
        }
    }

    pub(super) fn log_meta_read_failure(session_id: &SessionId, error: &MetaError) {
        agent_telemetry::event!(
            Warn,
            "session_meta_read_failed",
            session_id = session_id.as_str(),
        );
        tracing::warn!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            "error.type" = crate::diagnostics::meta_error_type(error),
            "session_meta_read_failed"
        );
    }
}

fn session_metas_from_snapshot(mut snapshot: MetaSnapshot) -> SessionMetas {
    let team = snapshot
        .keys()
        .any(|(plugin, _)| is_team_meta_plugin(plugin));
    // 响应里的 `metadata` 只承载用户 metadata（`(session, metadata)` 的 JSON 对象）；
    // 其它插件字段留在内部快照，不得借由同名字段混入这个槽位。
    let user_metadata = snapshot.remove(&(
        crate::codeagent::session_meta::SESSION_METADATA_PLUGIN.to_owned(),
        crate::codeagent::session_meta::SESSION_METADATA_FIELD.to_owned(),
    ));
    let mut by_name = crate::codeagent::session_meta::flatten_by_name(snapshot);
    by_name.remove(crate::codeagent::session_meta::SESSION_METADATA_FIELD);
    if let Some(value) = user_metadata.filter(Value::is_object) {
        by_name.insert(
            crate::codeagent::session_meta::SESSION_METADATA_FIELD.to_owned(),
            value,
        );
    }
    SessionMetas { by_name, team }
}

/// 会话元数据读取结果：按字段名展开的投影，外加列表过滤要用的归属标记。
#[derive(Default)]
struct SessionMetas {
    /// 按字段名展开的投影。
    by_name: HashMap<String, MetaValue>,
    /// 会话是否带团队归属：登记过 [`TEAM_META_PLUGIN`] 命名空间下的字段。
    team: bool,
}

/// 团队成员归属的写入方前缀：agent-team 把归属指针、信箱游标都写在 `codeagent.team` 下
/// （见其 `team/identity` 的 `POINTER_PLUGIN`）。带这个写入方任何字段的会话都算团队会话。
const TEAM_META_PLUGIN: &str = "codeagent.team";

/// 写入方是否属于团队：`codeagent.team` 本身或其子命名空间。
fn is_team_meta_plugin(plugin: &str) -> bool {
    plugin
        .strip_prefix(TEAM_META_PLUGIN)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}
/// 导出组件的错误 → 会话错误：入参与未找到原样对应，落盘失败分为「文件已存在」与其他 I/O 失败。
fn export_error(error: ExportError) -> SessionError {
    match error {
        ExportError::InvalidInput(detail) => SessionError::InvalidInput(detail),
        ExportError::NotFound => SessionError::NotFound,
        ExportError::FileAlreadyExists(path) => SessionError::FileAlreadyExists(path),
        ExportError::Cancelled => SessionError::Internal("session export cancelled".to_owned()),
        ExportError::Transcript(error) => SessionError::Transcript(error),
        ExportError::Write(detail) => {
            SessionError::Internal(format!("session export failed: {detail}"))
        }
    }
}

/// 未登记会话的当前目录：元数据里的非空 `cwd` 字符串（`cd` 的投影）优先，回退 init 条目记录的
/// 目录；都没有时为空路径。
///
/// 已登记会话不走这里——注册表保存当前目录。列表与详情共用这一份口径。
pub(super) fn current_directory(
    init: Option<&InitInfo>,
    metas: &HashMap<String, MetaValue>,
) -> PathBuf {
    meta_text(metas, CWD_META_FIELD)
        .filter(|cwd| !cwd.is_empty())
        .map(PathBuf::from)
        .or_else(|| init.map(|init| init.cwd.clone()))
        .unwrap_or_default()
}

/// init 条目记录的目录；没有 init 条目，或 init 条目没有目录时为 `NotFound`。
fn recorded_directory(init: Option<InitInfo>) -> Result<PathBuf, SessionError> {
    init.map(|init| init.cwd)
        .filter(|cwd| !cwd.as_os_str().is_empty())
        .ok_or(SessionError::NotFound)
}

/// 组装 [`SessionResponse`]：标题与 tag 取自元数据（标题回退到元数据里的首条 prompt），版本与
/// 创建时刻缺省取当前版本与摘要的 `created_at`；大小、消息数与修改时间取摘要，会话没有转录
/// 时为 `None`。
fn assemble(
    session_id: &SessionId,
    facts: Facts,
    summary: Option<&TranscriptSummary>,
) -> SessionResponse {
    let Facts {
        directory,
        parent_id,
        parent_type,
        version,
        created,
        metas,
    } = facts;
    // 归档是标签语义：带 `archived` 标签的会话以转录的修改时间作为归档时间。
    let archived = (meta_text(&metas, META_TAG) == Some(ARCHIVED_TAG))
        .then_some(summary.map(|summary| summary.updated_at))
        .flatten()
        .map(|millis| millis.to_string());
    SessionResponse {
        info: SessionInfo {
            id: session_id.clone(),
            directory,
            project_id: PROJECT_ID.into(),
            version: version.or_else(|| Some(APP_VERSION.to_owned())),
            time: SessionTime {
                created: created.or_else(|| summary.map(|summary| summary.created_at)),
                updated: summary.map(|summary| summary.updated_at),
                archived,
            },
            parent_id,
            parent_type,
        },
        title: Some(resolve_title(&metas, None)),
        tag: meta_text(&metas, META_TAG).map(str::to_owned),
        metadata: metas.into_iter().collect(),
        file_size: summary.map(|summary| summary.file_size),
        message_count: summary.map(|summary| summary.message_count),
    }
}

/// 元数据里名为 `name` 的字符串值；缺失或不是字符串时为 `None`。
pub(crate) fn meta_text<'a>(metas: &'a HashMap<String, MetaValue>, name: &str) -> Option<&'a str> {
    metas.get(name).and_then(Value::as_str)
}

/// 文本是否含有非空白字符。
fn non_blank(text: &str) -> bool {
    !text.trim().is_empty()
}

/// 把 Windows 规范路径的 verbatim 前缀去掉，得到 `cmd` 能用的普通路径（dunce 的规则）：盘符路径
/// `\\?\C:\…` → `C:\…`，UNC 路径 `\\?\UNC\server\share` → `\\server\share`。其余路径原样返回：本来
/// 就是普通路径、非 Windows 路径，或去掉前缀就不再指向同一位置的 verbatim 路径（如
/// `\\?\Volume{…}`）。
pub(crate) fn simplify_verbatim(path: &Path) -> PathBuf {
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return path.to_path_buf();
    };
    let is_unc = matches!(prefix.kind(), Prefix::VerbatimUNC(..));
    let mut plain = match prefix.kind() {
        Prefix::VerbatimDisk(drive) => PathBuf::from(format!("{}:", char::from(drive))),
        Prefix::VerbatimUNC(server, share) => PathBuf::from(format!(
            r"\\{}\{}",
            server.to_string_lossy(),
            share.to_string_lossy()
        )),
        _ => return path.to_path_buf(),
    };
    // 前缀之后是根目录分隔符与各路径段。共享根 `\\server\share` 本身已完整，后面那个分隔符不再
    // 需要；盘符则必须带（`C:` 单独出现指的是该盘的当前目录）。
    let segments: Vec<_> = components.map(|component| component.as_os_str()).collect();
    if !(is_unc && segments.len() == 1) {
        for segment in segments {
            plain.push(segment);
        }
    }
    plain
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/queries/tests.rs"]
mod tests;
