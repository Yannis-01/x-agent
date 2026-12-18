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

use context_management_contracts::session::session::SessionScope;
use context_management_contracts::session::session_meta::MetaValue;
use context_management_contracts::session::{
    CrossProjectResumeResult, ExportResponse, ListSessionsParams, ParentType, SessionError,
    SessionInfo, SessionResponse, SessionTime,
};
use context_management_contracts::transcript::{
    ReadOptions, ReadParams, TranscriptError, TranscriptSummary, TranscriptTarget,
};
use core_contracts::SessionId;
use futures_executor::block_on;
use serde_json::Value;

use super::codec::{CWD_META_FIELD, InitInfo, Projected, is_placeholder_title, project};
use super::ids::APP_VERSION;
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

/// 标题回退链（AR-SE-39）：`custom_title` 非占位 → `ai_title` → 首条 prompt → [`DEFAULT_TITLE`]。
///
/// 占位降级只作用于 `custom_title`；`ai_title` 与首条 prompt 按原值使用，纯空白的视为没有。
/// 首条 prompt 优先取标题插件落盘的 `first_prompt`，缺失时再用转录摘要里的首条用户消息。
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
    /// 创建会话时的工作目录（恢复的会话取转录 init 条目记录的目录），`cd` 不影响它。
    original_cwd: PathBuf,
    /// 父会话。
    parent_id: Option<SessionId>,
    /// 登记时刻（epoch 毫秒）。
    created_at_ms: u64,
    /// 是否禁用持久化。
    disable_persistence: bool,
}

/// 转录摘要富化之后、过滤与组装响应之前的一个会话。
struct Listed {
    /// 转录摘要。
    summary: TranscriptSummary,
    /// init 条目记录的身份；读不到或链头不是 init 条目时为 `None`。
    init: Option<InitInfo>,
    /// 会话的全部元数据；读取失败时为空。
    metas: HashMap<String, MetaValue>,
    /// 子代理扫描给出的父会话：只有 `with_sub_session` 打开、且会话来自子代理扫描时才有值。
    sub_session_parent: Option<SessionId>,
}

impl Listed {
    /// 会话目录：元数据里的当前目录（`cd` 的投影），没有时取 init 条目记录的目录。
    fn directory(&self) -> PathBuf {
        current_directory(self.init.as_ref(), &self.metas)
    }

    /// 元数据里的 tag。
    fn tag(&self) -> Option<&str> {
        meta_text(&self.metas, META_TAG)
    }

    /// 标题回退链的结果。
    fn title(&self) -> String {
        resolve_title(&self.metas, self.summary.first_prompt.as_deref())
    }

    /// 是否通过全部过滤条件。`directory` 是目录过滤条件（`None` 表示不过滤），`query` 是已转
    /// 小写的关键词（`None` 表示不搜索）。
    fn passes(
        &self,
        params: &ListSessionsParams,
        directory: Option<&Path>,
        query: Option<&str>,
    ) -> bool {
        let archived = self.tag() == Some(ARCHIVED_TAG);
        let updated_at = self.summary.updated_at;
        !self.is_untitled()
            && directory.is_none_or(|filter| same_directory(&self.directory(), filter))
            && (params.include_archived == Some(true) || !archived)
            && query.is_none_or(|query| self.matches(query))
            && params.start.is_none_or(|start| updated_at >= start)
            && params.end.is_none_or(|end| updated_at <= end)
            && params.workspace_id.as_ref().is_none_or(|workspace_id| {
                self.init
                    .as_ref()
                    .and_then(|init| init.workspace_id.as_ref())
                    == Some(workspace_id)
            })
    }

    /// 是否没有标题：标题回退链落到 [`DEFAULT_TITLE`]，即既没有用户自定义标题、也没有 AI 标题、
    /// 也没有首条 prompt（任何用户消息）。这类会话等同于空会话，不进入列表，也不占分页名额。
    ///
    /// 会话文件在第一次真实写入时才创建（见 `PendingInits`），列表这条规则挡住的是更早版本或
    /// 显式元数据写入留下的、只有 init / 元数据的空会话。
    fn is_untitled(&self) -> bool {
        self.title() == DEFAULT_TITLE
    }

    /// 关键词（已转小写）是否出现在标题、首条 prompt 或任一字符串元数据值里。tag 也是元数据，
    /// 经最后一项匹配。
    fn matches(&self, query: &str) -> bool {
        self.title().to_lowercase().contains(query)
            || self
                .summary
                .first_prompt
                .as_deref()
                .is_some_and(|prompt| prompt.to_lowercase().contains(query))
            || self.metas.values().any(|value| {
                value
                    .as_str()
                    .is_some_and(|value| value.to_lowercase().contains(query))
            })
    }
}

/// 组装会话响应所需的事实：身份信息来自注册表或 init 条目，大小、消息数、首条 prompt 与修改
/// 时间另行取自转录摘要。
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

    /// 按给定读取目标取链头的 init 条目；语义同 [`Self::load_init`]。
    ///
    /// `SubSession` 目标只按父会话精确定位，因此「读不到」既表示文件不存在，也表示这条会话不在该
    /// 父会话目录下——调用方按 `NotFound` 处理。
    async fn load_init_at(
        &self,
        target: TranscriptTarget,
    ) -> Result<Option<InitInfo>, SessionError> {
        let params = ReadParams {
            limit: Some(1),
            opts: ReadOptions {
                keep_pre_compact: true,
                ..ReadOptions::default()
            },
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
    /// 4. 按 `updated_at` 降序（相同时按会话 ID 升序）排列，先跳过 `offset` 个再取 `limit` 个。
    ///
    /// `path`/`roots`/`include_worktrees`/`exclude_current_session`/`exclude_team` 接受但无效（D11）。
    pub(super) async fn list_sessions(
        &self,
        params: ListSessionsParams,
    ) -> Result<Vec<SessionResponse>, SessionError> {
        let mut summaries = self
            .inner
            .transcript
            .api
            .list_transcripts(None)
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
                .list_sub_transcripts(None)
                .await
                .map_err(map_session_error)?
            {
                sub_session_parents
                    .insert(listed.summary.session_id.clone(), listed.parent_session_id);
                summaries.push(listed.summary);
            }
        }
        let directory = filter_directory(&params)?;
        let mut sessions = Vec::with_capacity(summaries.len());
        for summary in summaries {
            let init = self
                .load_init(&summary.session_id)
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = summary.session_id.as_str(),
                        error = ?error,
                        "session_init_unavailable"
                    );
                    None
                });
            let metas = self.session_metas(&summary.session_id).await;
            let sub_session_parent = sub_session_parents.get(&summary.session_id).cloned();
            sessions.push(Listed {
                summary,
                init,
                metas,
                sub_session_parent,
            });
        }
        let query = params.search.as_ref().map(|search| search.to_lowercase());
        sessions.retain(|session| session.passes(&params, directory.as_deref(), query.as_deref()));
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

    /// 读取单个会话（AR-SE-40）：目录、父会话与创建时刻取注册表，未登记时取 init 条目；注册表、
    /// init 条目与转录摘要三处都没有才是 `NotFound`。其余字段同 [`Session::list_sessions`]。
    pub(super) async fn get_session(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionResponse, SessionError> {
        let registered = self.registered(session_id)?;
        let init = if registered.is_none() {
            self.load_init(session_id).await?
        } else {
            None
        };
        // 主扫描里没有时再看它是不是子代理会话（转录在父会话目录的 `subagents/` 下）。命中就按
        // `Parent` 报形态，大小与消息数也取自它自己的文件。
        let (summary, sub_session_parent) = match self.transcript_summary(session_id).await? {
            Some(summary) => (Some(summary), None),
            None => match self.sub_session_summary(session_id).await? {
                Some((parent, summary)) => (Some(summary), Some(parent)),
                None => (None, None),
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
                metas,
            },
            None => Facts::from_init(init, metas, None, sub_session_parent),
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
                metas,
            },
            None => Facts::from_init(init, metas, None, Some(parent_session_id.clone())),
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
            // 当前工作目录取工作区 `cwd`；工作区只有 `id` 时回退创建时的工作目录（此时为空路径），
            // `TODO(workspace-table)` 见 `SessionEntry::workspace_cwd`。
            cwd: entry.workspace_cwd().to_path_buf(),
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
        Ok(self
            .inner
            .transcript
            .api
            .list_transcripts(None)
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
        Ok(self
            .inner
            .transcript
            .api
            .list_sub_transcripts(None)
            .await
            .map_err(map_session_error)?
            .into_iter()
            .find(|listed| &listed.summary.session_id == session_id)
            .map(|listed| (listed.parent_session_id, listed.summary)))
    }

    /// 会话的全部元数据；读取失败视为空并记 warn。
    ///
    /// 元数据按 `(plugin_name, name)` 保存，这里按字段名展开供会话查询使用：写入方名按字典序
    /// 展开，同名时后者覆盖前者（同一字段通常只有一个写入方）。
    async fn session_metas(&self, session_id: &SessionId) -> HashMap<String, MetaValue> {
        match self.inner.meta.api.get_session_metas(session_id).await {
            Ok(snapshot) => crate::codeagent::session_meta::flatten_by_name(snapshot),
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    error = ?error,
                    "session_meta_read_failed"
                );
                HashMap::new()
            }
        }
    }
}

/// 目录过滤条件：`scope = All` 时不过滤；`scope = Project` 而未给出目录时取当前目录。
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

fn filter_directory(params: &ListSessionsParams) -> Result<Option<PathBuf>, SessionError> {
    match params.scope {
        Some(SessionScope::All) => Ok(None),
        Some(SessionScope::Project) if params.directory.is_none() => {
            std::env::current_dir().map(Some).map_err(|error| {
                SessionError::Internal(format!("current directory unavailable: {error}"))
            })
        }
        _ => Ok(params.directory.clone()),
    }
}

/// 未登记会话的当前目录：元数据里的非空 `cwd` 字符串（`cd` 的投影）优先，回退 init 条目记录的
/// 目录；都没有时为空路径。
///
/// 已登记会话不走这里——注册表保存当前目录。列表与详情共用这一份口径。
fn current_directory(init: Option<&InitInfo>, metas: &HashMap<String, MetaValue>) -> PathBuf {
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

/// 组装 [`SessionResponse`]：标题与 tag 取自元数据（标题回退到摘要的首条 prompt），版本与创建
/// 时刻缺省取当前版本与摘要的 `created_at`；大小、消息数与修改时间取摘要，会话没有转录时为 `None`。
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
    let first_prompt = summary.and_then(|summary| summary.first_prompt.as_deref());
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
        title: Some(resolve_title(&metas, first_prompt)),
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

/// 路径的规范形式：规范化成功取规范路径，目录不存在或无权限时用原路径。
fn canonical_or_self(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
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

/// 两个路径是否指向同一个目录：比较双方的规范形式，大小写、分隔符与相对写法的差异因此被抹平；
/// 只有一方能规范化（另一方不存在）时视为不同。
fn same_directory(left: &Path, right: &Path) -> bool {
    canonical_or_self(left) == canonical_or_self(right)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/queries/tests.rs"]
mod tests;
