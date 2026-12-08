//! `session` 插件的查询：会话列表、会话详情、跨项目恢复判定与导出，以及它们共用的 init 条目
//! 读取和标题回退链。
//!
//! `SessionApi` 的实现块只有一处（`session.rs`），那里把这四个方法逐行转发到本模块的固有方法
//! `Session::list_sessions` / `Session::get_session` / `Session::check_cross_project_resume` /
//! `Session::export_session`。
//!
//! 身份信息的来源按"注册表 → init 条目 → 转录摘要"回退：已登记的会话以注册表为准，未登记的会话
//! 只读转录链头的 init 条目（`Session::load_init`），不加载整个转录。注册表锁绝不跨 `await`
//! 持有：查表只取值的副本，读转录与读元数据都在锁释放之后进行。

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf, Prefix};

use context_management_contracts::session::session::SessionScope;
use context_management_contracts::session::session_meta::MetaValue;
use context_management_contracts::session::{
    CrossProjectResumeResult, ExportResponse, ListSessionsParams, Message, MessageBlock,
    MessageRole, SessionError, SessionInfo, SessionResponse, SessionTime,
};
use context_management_contracts::transcript::{
    ReadOptions, ReadParams, TranscriptError, TranscriptSummary, TranscriptTarget,
};
use core_contracts::SessionId;
use futures_executor::block_on;
use serde_json::Value;

use super::codec::{InitInfo, Projected, is_placeholder_title, project};
use super::export::{
    plain_filename, render_export, title_filename, with_txt_suffix, write_new_file,
};
use super::ids::APP_VERSION;
use super::session::{Session, map_session_error};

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
pub const META_TAG: &str = "tag";
/// 归档会话的标签值。
pub const ARCHIVED_TAG: &str = "archived";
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

/// 已登记会话的身份：注册表里的当前目录、原目录、父会话、登记时刻与持久化开关。
struct Registered {
    /// 当前工作目录。
    cwd: PathBuf,
    /// 创建（或恢复）时的项目目录，工作目录变更不影响它。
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
}

impl Listed {
    /// 会话目录：init 条目记录的目录，没有 init 条目时为空路径。
    fn directory(&self) -> PathBuf {
        self.init
            .as_ref()
            .map(|init| init.cwd.clone())
            .unwrap_or_default()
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
        directory.is_none_or(|filter| same_directory(&self.directory(), filter))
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
    /// 创建该会话的应用版本；`None` 表示取当前版本。
    version: Option<String>,
    /// 创建时刻（epoch 毫秒）；`None` 表示取转录摘要的 `created_at`。
    created: Option<u64>,
    /// 会话的全部元数据。
    metas: HashMap<String, MetaValue>,
}

impl Facts {
    /// 以 init 条目记录的身份组装：目录、父会话与版本取 init 条目，没有 init 条目时目录为空路径。
    fn from_init(
        init: Option<InitInfo>,
        metas: HashMap<String, MetaValue>,
        created: Option<u64>,
    ) -> Self {
        let directory = init
            .as_ref()
            .map(|init| init.cwd.clone())
            .unwrap_or_default();
        let parent_id = init
            .as_ref()
            .and_then(|init| init.parent_session_id.clone());
        Self {
            directory,
            parent_id,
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
            .read_events(&TranscriptTarget::Session(session_id.clone()), &params)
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
    /// 3. 过滤：`scope = Project` 而未给出 `directory` 时取当前目录；给出 `directory` 且 `scope`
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
        let summaries = self
            .inner
            .transcript
            .api
            .list_transcripts(None)
            .await
            .map_err(map_session_error)?;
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
            sessions.push(Listed {
                summary,
                init,
                metas,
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
                } = listed;
                assemble(
                    &summary.session_id,
                    Facts::from_init(init, metas, Some(summary.created_at)),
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
        let summary = self.transcript_summary(session_id).await?;
        if registered.is_none() && init.is_none() && summary.is_none() {
            return Err(SessionError::NotFound);
        }
        let metas = self.session_metas(session_id).await;
        let facts = match registered {
            Some(registered) => Facts {
                directory: registered.cwd,
                parent_id: registered.parent_id,
                version: None,
                created: Some(registered.created_at_ms),
                metas,
            },
            None => Facts::from_init(init, metas, None),
        };
        Ok(assemble(session_id, facts, summary.as_ref()))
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

    /// 导出会话为纯文本（AR-SE-45/46）：
    ///
    /// 1. 先校验文件名：显式给出的 `filename` 必须是纯文件名（非空，不含分隔符、`..`、盘符或根），
    ///    否则 `InvalidInput`——在任何查找与 I/O 之前拒绝，调用方不能借此写到会话目录之外。
    /// 2. 定位会话与输出目录：已登记取注册表里的工作目录，未登记取 init 条目记录的目录，都没有
    ///    → `NotFound`；禁用持久化的会话 → `PersistenceDisabled`。
    /// 3. 按文件顺序读取全部条目（含死分支）并投影消息，一条消息都没有 → `NotFound`。
    /// 4. 文件名：显式给出时原样使用（没有 `.txt` 则补上）；否则取标题回退链的结果净化后加
    ///    `.txt`，首条 prompt 取第一条 user 消息的首个文本块。
    /// 5. 以独占创建方式写入会话目录：文件已存在 → `FileAlreadyExists`，其他 I/O 失败 → `Internal`。
    pub(super) async fn export_session(
        &self,
        session_id: &SessionId,
        filename: Option<&str>,
    ) -> Result<ExportResponse, SessionError> {
        let filename = filename.map(plain_filename).transpose()?;
        let directory = match self.registered(session_id)? {
            Some(registered) if registered.disable_persistence => {
                return Err(SessionError::PersistenceDisabled);
            }
            Some(registered) => registered.cwd,
            None => recorded_directory(self.load_init(session_id).await?)?,
        };
        let params = ReadParams {
            opts: ReadOptions {
                keep_dead_branches: true,
                ..ReadOptions::default()
            },
            ..ReadParams::default()
        };
        let records = self
            .inner
            .transcript
            .api
            .read_events(&TranscriptTarget::Session(session_id.clone()), &params)
            .await
            .map_err(map_session_error)?;
        let messages: Vec<Message> = records
            .iter()
            .filter_map(|record| match project(&record.entry) {
                Projected::Message(message) => Some(message),
                Projected::Init(_) | Projected::Other => None,
            })
            .collect();
        if messages.is_empty() {
            return Err(SessionError::NotFound);
        }
        let filename = match filename {
            Some(filename) => with_txt_suffix(filename),
            None => {
                let metas = self.session_metas(session_id).await;
                let title = resolve_title(&metas, first_user_text(&messages).as_deref());
                title_filename(&title)
            }
        };
        let file_path = directory.join(&filename);
        let content = render_export(session_id, &directory, &messages);
        let byte_size =
            write_new_file(&file_path, &content).map_err(|error| match error.kind() {
                ErrorKind::AlreadyExists => SessionError::FileAlreadyExists(file_path.clone()),
                _ => SessionError::Internal(format!("session export failed: {error}")),
            })?;
        Ok(ExportResponse {
            file_path,
            filename,
            message_count: messages.len(),
            byte_size,
        })
    }

    /// 已登记会话的身份；未登记为 `None`。
    fn registered(&self, session_id: &SessionId) -> Result<Option<Registered>, SessionError> {
        match self.with_entry(session_id, |entry| Registered {
            cwd: entry.context.cwd.clone(),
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
        version,
        created,
        metas,
    } = facts;
    let first_prompt = summary.and_then(|summary| summary.first_prompt.as_deref());
    SessionResponse {
        info: SessionInfo {
            id: session_id.clone(),
            directory,
            project_id: PROJECT_ID.into(),
            version: version.or_else(|| Some(APP_VERSION.to_owned())),
            time: SessionTime {
                created: created.or_else(|| summary.map(|summary| summary.created_at)),
                updated: summary.map(|summary| summary.updated_at),
                archived: None,
            },
            parent_id,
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

/// 消息列表里第一条 user 消息的首个文本块。
fn first_user_text(messages: &[Message]) -> Option<String> {
    messages
        .iter()
        .filter(|message| message.role == MessageRole::User)
        .find_map(|message| {
            message.content.iter().find_map(|block| match block {
                MessageBlock::Text(text) => Some(text.clone()),
                _ => None,
            })
        })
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
