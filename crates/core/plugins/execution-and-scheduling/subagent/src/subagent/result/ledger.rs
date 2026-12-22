//! 跨重启派发台账的落盘存储。
//!
//! 每个子代理一个文件，落在**父会话自己的会话目录**下、与子代理元数据和转录同一个
//! `subagents/` 目录：
//!
//! ```text
//! {session_data_dir(parent_session)}/subagents/agent-{agent_id}.ledger.json
//! ```
//!
//! 目录由会话服务回答
//! （[`SessionApi::get_session_data_dir`](context_management_contracts::session::SessionApi::get_session_data_dir)，
//! 返回 `{config_home}/projects/{sanitize(cwd)}/{session_id}`），因此台账与转录、元数据一起随项目
//! 目录迁移：父会话标识决定目录，子代理标识决定文件名，同名子代理标识在不同父会话下互不影响。
//! 两个标识都先过单段路径名校验再拼接：它们来自调用方与磁盘，`..` 与路径分隔符不能混进数据目录。
//!
//! 按父会话过滤（候选/列表/淘汰）只列举这个父会话的 `subagents/` 目录，不跨会话扫描；目录不存在
//! 时 `read` 得 `Ok(None)`、`list` 得空——"这个父会话还没派发过"不是错误。
//!
//! # 职责边界
//!
//! 本层只做“记录 ↔ 文件”的转换与目录操作：写入是整体替换（[`FsWriteIntent::Unconditional`]），
//! 读取不建目录，淘汰只删文件。内存台账、状态判断、首终态生效与恢复投影都在结果层/恢复层，
//! 本层不持有 `DispatchGate`。
//!
//! # 不落盘的内容
//!
//! `system_prompt` 与 `task_prompt` 不落盘：恢复依赖子会话转录，台账只保存“怎么把它重新跑起来”的
//! 身份与执行选项。读回的 `DispatchPlan` 因此是**部分计划**：`task_prompt` 为空、`system_prompt`
//! 为空，其余字段与首次派发一致。
//!
//! # 为什么用 `std::fs` 建目录
//!
//! 读写走契约（`resolve`/`stat`/`read_text`/`write_text`/`list_dir`/`delete_file`），沙箱与权限规则
//! 因此对台账文件同样生效。只有**建目录**必须用 `std::fs`：契约没有建目录能力（与子代理元数据
//! 同一取舍，见 [`crate::subagent::result::metadata`] 的模块文档）。
//!
//! # 写失败
//!
//! 目录建不出来、序列化失败、解析失败与文件读写失败一律映射为 [`SubagentError::Meta`]，
//! `detail` 只保留稳定错误码，不带本机路径与文件内容。是否把失败升级为派发/终止失败由调用方
//! 决定（结果层只记 WARN）。
//!
//! 会话服务回答不出数据目录时也有一个例外：原因是 `SessionError::NotFound`（父会话不存在或
//! 未登记）就映射为 [`SubagentError::SessionNotFound`]，而不是 `Meta`。恢复路由把父会话标识
//! 暴露给调用方，目标不存在必须能回 404；压进 `Meta` 会让调用方看到 500，分不清“会话没了”
//! 和“台账坏了”。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_runtime_contracts::execution_and_scheduling::{
    AgentPresenter, ModelRef as RuntimeModelRef,
};
use agent_runtime_contracts::runtime::ToolPolicy;
use chrono::{DateTime, Utc};
use context_management_contracts::session::SessionError;
use context_management_contracts::session::service::SessionService;
use core_contracts::{AgentId, ModelRef, SessionId};
use fs_contracts::{FileSystemService, FsError, FsMutationGuard, FsWriteIntent};
use subagent_contracts::SubagentError;
use subagent_contracts::ports::TaskId;
use subagent_contracts::subagent::{CallerContext, DispatchInput, SubagentForm, SubagentStatus};
use tokio::sync::{Mutex, MutexGuard};

use crate::subagent::result::metadata::{invalid_segment, is_single_segment, session_error};
use crate::subagent::types::{DispatchPlan, DispatchRecord};

/// 台账文件名的前缀。
const FILE_PREFIX: &str = "agent-";
/// 台账文件名的后缀；文件名因此是 `agent-<id>.ledger.json`。
const SUFFIX: &str = ".ledger.json";
/// 子代理产物所在的目录名：挂在父会话的会话目录下（与元数据、转录同一布局）。
const SUBAGENTS_DIR: &str = "subagents";

/// “进程中断”的稳定失败分类：重启时把本进程没有的 `Pending`/`Running` 投影成它。
pub(crate) const PROCESS_CRASHED: &str = "process_crashed";

/// 台账单文件格式版本。
const FORMAT_VERSION: u32 = 1;

/// 一个父会话允许保留的终态台账记录数。
pub(crate) const LEDGER_CAP_PER_SESSION: usize = 20;

/// 派发台账的落盘存储。
///
/// 用一个全局异步写锁串行化“读状态 → 判断 → 写文件”的多步操作；读路径不需要这把锁：写入是
/// 原子替换，读者只会看到旧文件或新文件。
pub(crate) struct LedgerStoreLayer {
    /// 文件系统服务：读写、列举、删除都经它（沙箱与权限规则同样生效）。
    fs: Arc<FileSystemService>,
    /// 会话服务：回答父会话的数据目录（`SessionApi::get_session_data_dir`）。
    session: Arc<SessionService>,
    /// 域内取消信号：代次退出时取消，在途读写返回取消错误。
    signal: core_contracts::CancellationToken,
    /// 全局写锁：各层在做“读内存/读盘 → 判断 → 写盘 → 改内存”时持有。
    write_lock: Mutex<()>,
}

impl LedgerStoreLayer {
    /// 用文件系统服务、会话服务与域内取消信号构造存储层。
    ///
    /// 装配方在 `apply` 时把三者一次性交给这里；测试按同样的形状注入替身会话与替身 fs。
    pub(crate) fn new(
        fs: Arc<FileSystemService>,
        session: Arc<SessionService>,
        signal: core_contracts::CancellationToken,
    ) -> Self {
        Self {
            fs,
            session,
            signal,
            write_lock: Mutex::new(()),
        }
    }

    /// 取全局写锁；所有台账变更都必须持有它。
    pub(crate) async fn lock(&self) -> MutexGuard<'_, ()> {
        self.write_lock.lock().await
    }

    /// 一条记录的文件名：`agent-{agent}.ledger.json`。
    fn file_name(agent_id: &AgentId) -> String {
        format!("{FILE_PREFIX}{}{SUFFIX}", agent_id.as_str())
    }

    /// 台账所在目录：`{session_data_dir(父会话)}/subagents`。
    ///
    /// 父会话标识来自调用方，先确认它是单段路径名再交给会话服务：`..` 与路径分隔符都不该混进
    /// 数据目录的拼接。会话服务回答不了目录时按 [`SubagentError::Meta`] 报出，`detail`
    /// 只带稳定错误码（见模块文档）。
    ///
    /// `SessionError::NotFound` 是那个规则里唯一的例外：它表示父会话不存在（或未登记），是
    /// 调用方可以修正的目标缺失，不是台账内部故障；压进 `Meta` 会让恢复路由对不存在的会话回
    /// 500（见模块文档“写失败”）。
    fn subagents_dir(&self, parent: &SessionId) -> Result<PathBuf, SubagentError> {
        if !is_single_segment(parent.as_str()) {
            return Err(invalid_segment("session id"));
        }
        let directory =
            self.session
                .api
                .get_session_data_dir(parent)
                .map_err(|error| match error {
                    SessionError::NotFound => SubagentError::SessionNotFound {
                        session_id: parent.as_str().to_owned(),
                    },
                    other => session_error(&other),
                })?;
        Ok(directory.join(SUBAGENTS_DIR))
    }

    /// 一条记录的绝对路径：`{session_data_dir(父会话)}/subagents/agent-{agent}.ledger.json`。
    ///
    /// 子代理标识同样先过单段校验：它来自派发层铸造的标识或磁盘上的文件名，但 `../..` 会写到
    /// 会话目录之外。
    fn record_path(
        &self,
        parent: &SessionId,
        agent_id: &AgentId,
    ) -> Result<PathBuf, SubagentError> {
        if !is_single_segment(agent_id.as_str()) {
            return Err(invalid_segment("subagent id"));
        }
        Ok(self.subagents_dir(parent)?.join(Self::file_name(agent_id)))
    }

    /// 解析一个路径；失败按 [`SubagentError::Meta`] 报出。
    async fn resolve(&self, path: PathBuf) -> Result<fs_contracts::FsTarget, SubagentError> {
        self.fs
            .resolve(&path, None, &self.signal)
            .await
            .map_err(|error| meta_fs(&error))
    }

    /// 覆盖写一条记录（创建或整体替换）。
    ///
    /// 父会话取 `record.plan.parent_session_id`：盘上的文档正文里也留着它，但**目录**由它决定。
    /// 写入前先建出 `subagents/`（`create_dir_all`，幂等）：真实 provider 在整体替换路径上要求
    /// 父目录存在，而 fs 契约没有建目录能力（见模块文档）。
    pub(crate) async fn write(&self, record: &DispatchRecord) -> Result<(), SubagentError> {
        let parent = &record.plan.parent_session_id;
        create_directory(&self.subagents_dir(parent)?)?;
        let target = self
            .resolve(self.record_path(parent, &record.plan.agent_id)?)
            .await?;
        let text = serialise(record)?;
        self.fs
            .write_text(&target, &text, FsWriteIntent::Unconditional, &self.signal)
            .await
            .map(|_| ())
            .map_err(|error| meta_fs(&error))
    }

    /// 读一条记录；文件不存在返回 `Ok(None)`，解析失败按损坏报错。
    ///
    /// 只读：不建目录、不创建空文件。父会话决定去哪个会话目录找，子代理标识决定文件名。
    pub(crate) async fn read(
        &self,
        parent: &SessionId,
        agent_id: &AgentId,
    ) -> Result<Option<DispatchRecord>, SubagentError> {
        let path = self.record_path(parent, agent_id)?;
        self.read_path(&path).await
    }

    /// 列出某个父会话名下的全部台账记录；损坏的文件跳过并记一条固定 WARN。
    ///
    /// 只列举这个父会话的 `subagents/` 目录：目录不存在（还没派发过）时返回空列表。
    pub(crate) async fn list(
        &self,
        parent: &SessionId,
    ) -> Result<Vec<DispatchRecord>, SubagentError> {
        let mut records = Vec::new();
        for name in self.names(parent).await? {
            let Some(agent) = parse_file_name(&name) else {
                continue;
            };
            match self.read(parent, &AgentId::from(agent)).await {
                Ok(Some(record)) => records.push(record),
                Ok(None) => {}
                Err(error) => {
                    agent_telemetry::event!(
                        Warn,
                        "a dispatch ledger file was skipped because it could not be read",
                    );
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        agent_id = agent,
                        code = error.code(),
                        "a dispatch ledger file was skipped because it could not be read"
                    );
                }
            }
        }
        Ok(records)
    }

    /// 删除一条记录；文件不存在视为已达成目标。
    pub(crate) async fn delete(
        &self,
        parent: &SessionId,
        agent_id: &AgentId,
    ) -> Result<(), SubagentError> {
        let path = self.record_path(parent, agent_id)?;
        let target = self.resolve(path).await?;
        match self
            .fs
            .delete_file(&target, FsMutationGuard::Any, &self.signal)
            .await
        {
            Ok(_) => Ok(()),
            Err(error) if error.code == fs_contracts::FsErrorCode::NotFound => Ok(()),
            Err(error) => Err(meta_fs(&error)),
        }
    }

    /// 淘汰一个父会话下最老的多余终态记录，返回被删掉的 agent id。
    ///
    /// 计数与排序都按**投影后的有效状态**：本进程内存里的活记录（`live`）不计数、不淘汰；
    /// 磁盘上非本进程、仍为 `Pending`/`Running` 的记录先投影成 `Terminated` + `process_crashed`
    /// 再参与淘汰——否则崩溃留下的文件永远不会被回收。排序见 [`eviction_key`]：先丢
    /// `Completed`，再 `Terminated`（含进程中断），最后 `Failed`；同档按 `updated_at` 从老到新。
    ///
    /// 上限按父会话计：另一个父会话的终态文件既不计数也不被淘汰。
    pub(crate) async fn prune(
        &self,
        parent: &SessionId,
        cap: usize,
        live: &HashSet<AgentId>,
    ) -> Result<Vec<AgentId>, SubagentError> {
        let mut records = Vec::new();
        for name in self.names(parent).await? {
            let Some(agent) = parse_file_name(&name) else {
                continue;
            };
            match self.read(parent, &AgentId::from(agent)).await {
                Ok(Some(record)) => {
                    if live.contains(&record.plan.agent_id) {
                        continue;
                    }
                    records.push(project_restart(&record, false));
                }
                Ok(None) => {}
                Err(error) => {
                    agent_telemetry::event!(
                        Warn,
                        "a dispatch ledger file was skipped during eviction",
                    );
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        code = error.code(),
                        "a dispatch ledger file was skipped during eviction"
                    );
                }
            }
        }
        records.retain(|record| is_terminal(record.status));
        if records.len() <= cap {
            return Ok(Vec::new());
        }
        records.sort_by(|left, right| eviction_key(left).cmp(&eviction_key(right)));
        let excess = records.len().saturating_sub(cap);
        let mut removed = Vec::new();
        for record in records.into_iter().take(excess) {
            let agent_id = record.plan.agent_id.clone();
            match self.delete(parent, &agent_id).await {
                Ok(()) => removed.push(agent_id),
                Err(error) => {
                    agent_telemetry::event!(Warn, "a dispatch ledger record could not be evicted");
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        agent_id = %agent_id,
                        code = error.code(),
                        "a dispatch ledger record could not be evicted"
                    );
                }
            }
        }
        Ok(removed)
    }

    /// 目录下全部文件名；目录不存在时返回空。
    ///
    /// 读路径**不建目录**：父会话还没派发过时 `subagents/` 本就不存在，把“没有记录”变成“建了
    /// 一个空目录”会让一次读操作留下副作用。
    async fn names(&self, parent: &SessionId) -> Result<Vec<String>, SubagentError> {
        let target = self.resolve(self.subagents_dir(parent)?).await?;
        match self.fs.list_dir(&target, &self.signal).await {
            Ok(entries) => Ok(entries
                .into_iter()
                .filter_map(|entry| entry.name.to_str().map(str::to_owned))
                .collect()),
            Err(error) if error.code == fs_contracts::FsErrorCode::NotFound => Ok(Vec::new()),
            Err(error) => Err(meta_fs(&error)),
        }
    }

    /// 读一个具体路径；不存在返回 `Ok(None)`，解析失败按损坏报错。
    async fn read_path(&self, path: &Path) -> Result<Option<DispatchRecord>, SubagentError> {
        let target = self.resolve(path.to_path_buf()).await?;
        match self.fs.stat(&target, &self.signal).await {
            Ok(None) => Ok(None),
            Ok(Some(_)) => {
                let read = self
                    .fs
                    .read_text(&target, &self.signal)
                    .await
                    .map_err(|error| meta_fs(&error))?;
                parse_record(&read.text).map(Some)
            }
            Err(error) => Err(meta_fs(&error)),
        }
    }
}

/// 建出 `subagents/` 目录；建不出来按 [`SubagentError::Meta`] 报出。
///
/// `std::io::Error` 的 `Display` 在部分平台会带上路径，因此只保留 `io::ErrorKind` 的调试名。
fn create_directory(directory: &Path) -> Result<(), SubagentError> {
    std::fs::create_dir_all(directory).map_err(|error| SubagentError::Meta {
        detail: format!(
            "the dispatch ledger directory could not be created: {:?}",
            error.kind()
        ),
    })
}

/// 解析台账文件名：`agent-{agent}.ledger.json`。
///
/// 前缀与后缀之外的标识必须仍是单段路径名：磁盘上的文件名同样不可信。
fn parse_file_name(name: &str) -> Option<&str> {
    let stem = name.strip_prefix(FILE_PREFIX)?.strip_suffix(SUFFIX)?;
    (!stem.is_empty() && is_single_segment(stem)).then_some(stem)
}

/// 把磁盘记录投影成“重启后的有效记录”。
///
/// `live` 表示这条记录当前在本进程内存里（正在跑或刚登记）。只有非 live、状态仍为
/// `Pending`/`Running` 的记录才可能来自上一个进程：投影成 `Terminated` + `process_crashed`，
/// 让候选列表能列出它、续命也能接受它。投影只改副本，不回写文件。
pub(crate) fn project_restart(record: &DispatchRecord, live: bool) -> DispatchRecord {
    let mut projected = record.clone();
    if !live
        && matches!(
            record.status,
            SubagentStatus::Pending | SubagentStatus::Running
        )
    {
        projected.status = SubagentStatus::Terminated;
        projected.error_type = Some(PROCESS_CRASHED.to_owned());
        projected.terminal_at = Some(record.updated_at);
    }
    projected
}

/// 一条记录是否终态。
fn is_terminal(status: SubagentStatus) -> bool {
    matches!(
        status,
        SubagentStatus::Completed | SubagentStatus::Failed | SubagentStatus::Terminated
    )
}

/// 淘汰排序键：先 Completed、再 Terminated、最后 Failed；同档按 `updated_at` 从老到新。
fn eviction_key(record: &DispatchRecord) -> (u8, DateTime<Utc>) {
    let rank = match record.status {
        SubagentStatus::Completed => 0,
        SubagentStatus::Terminated => 1,
        SubagentStatus::Failed => 2,
        SubagentStatus::Pending | SubagentStatus::Running => 3,
    };
    (rank, record.updated_at)
}

/// 按稳定错误码构造一个不含路径的 [`SubagentError::Meta`]。
fn meta(detail: impl Into<String>) -> SubagentError {
    SubagentError::Meta {
        detail: detail.into(),
    }
}

/// 把上游 fs 失败压成一句**路径无关**的诊断。
fn meta_fs(error: &FsError) -> SubagentError {
    meta(format!(
        "the dispatch ledger operation failed: {}",
        error.code.as_str()
    ))
}

/// 序列化一条记录。
fn serialise(record: &DispatchRecord) -> Result<String, SubagentError> {
    serde_json::to_string_pretty(&LedgerDocument::from_record(record))
        .map_err(|_| meta("the dispatch ledger record could not be serialised"))
}

/// 解析一条记录。
fn parse_record(text: &str) -> Result<DispatchRecord, SubagentError> {
    let document: LedgerDocument = serde_json::from_str(text)
        .map_err(|_| meta("the dispatch ledger record is not a valid document"))?;
    document.into_record()
}

/// 台账文件的正文。
///
/// 这是**显式 DTO**，不直接序列化内部类型：内部 `DispatchPlan` 的字段变更不应悄悄改变盘上
/// 格式；新增字段走 `#[serde(default)]` 保持向后兼容。
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LedgerDocument {
    /// 格式版本。
    version: u32,
    /// 子代理标识（等于子会话标识）。
    agent_id: String,
    /// 父会话标识。
    parent_session_id: String,
    /// 父代理标识。
    parent_agent_id: String,
    /// 嵌套深度。
    depth: u32,
    /// 执行形态。
    form: SubagentForm,
    /// 定义是否声明了 `permissionMode: bubble`；旧记录缺字段时按未声明处理。
    #[serde(default)]
    bubbles_asks: bool,
    /// 解析到的定义名。
    definition_name: String,
    /// 请求的代理类型。
    #[serde(default)]
    agent_type: Option<String>,
    /// 模型快照（模型域形状：接入标识 + 模型名）。
    #[serde(default)]
    model: Option<ModelRef>,
    /// 模型快照里的推理强度；与模型一起构成运行期请求旋钮。
    #[serde(default)]
    reasoning_effort: Option<String>,
    /// 模型快照里的单次输出上限。
    #[serde(default)]
    max_tokens: Option<u64>,
    /// 工具策略快照。
    #[serde(default)]
    tool_policy: Option<ToolPolicy>,
    /// 任务描述。
    description: String,
    /// 当前状态。
    status: SubagentStatus,
    /// 失败分类。
    #[serde(default)]
    error_type: Option<String>,
    /// 终态摘要。
    #[serde(default)]
    summary: Option<String>,
    /// 最近一次 submission 标识。
    #[serde(default)]
    submission_id: Option<String>,
    /// 任务编号。
    #[serde(default)]
    task_id: Option<TaskId>,
    /// 创建时间（RFC3339）。
    created_at: String,
    /// 最后更新时间（RFC3339）。
    updated_at: String,
    /// 终态时间（RFC3339）。
    #[serde(default)]
    terminal_at: Option<String>,
}

impl LedgerDocument {
    /// 从内部记录构造落盘文档。
    fn from_record(record: &DispatchRecord) -> Self {
        Self {
            version: FORMAT_VERSION,
            agent_id: record.plan.agent_id.as_str().to_owned(),
            parent_session_id: record.plan.parent_session_id.as_str().to_owned(),
            parent_agent_id: record
                .plan
                .parent_agent_id
                .as_ref()
                .map_or_else(String::new, |id| id.as_str().to_owned()),
            depth: record.plan.depth,
            form: record.plan.form,
            bubbles_asks: record.plan.bubbles_asks,
            definition_name: record.plan.definition_name.clone(),
            agent_type: record.plan.input.agent_type.clone(),
            // 落盘用模型域形状：运行期引用里的空接入标识在盘上写成缺省，读回时还原。
            model: record.plan.presenter.model.as_ref().map(|model| ModelRef {
                provider_id: (!model.provider.is_empty()).then(|| model.provider.clone()),
                model_id: model.model.clone(),
            }),
            reasoning_effort: record
                .plan
                .presenter
                .model
                .as_ref()
                .and_then(|model| model.reasoning_effort.clone()),
            max_tokens: record
                .plan
                .presenter
                .model
                .as_ref()
                .and_then(|model| model.max_tokens),
            tool_policy: record.plan.presenter.tool_policy.clone(),
            description: record.plan.input.description.clone(),
            status: record.status,
            error_type: record.error_type.clone(),
            summary: record.summary.clone(),
            submission_id: record.submission_id.clone(),
            task_id: record.task_id.clone(),
            created_at: record.created_at.to_rfc3339(),
            updated_at: record.updated_at.to_rfc3339(),
            terminal_at: record.terminal_at.map(|time| time.to_rfc3339()),
        }
    }

    /// 把落盘文档还原成内部记录；缺失/非法字段按损坏报错。
    fn into_record(self) -> Result<DispatchRecord, SubagentError> {
        if self.version != FORMAT_VERSION {
            return Err(meta(
                "the dispatch ledger record has an unsupported format version",
            ));
        }
        let parent_session_id = SessionId::from(self.parent_session_id);
        let parent_agent_id = AgentId::from(self.parent_agent_id);
        let agent_id = AgentId::from(self.agent_id);
        let created_at = parse_time(&self.created_at)?;
        let updated_at = parse_time(&self.updated_at)?;
        let terminal_at = self.terminal_at.as_deref().map(parse_time).transpose()?;
        let plan = DispatchPlan {
            agent_id,
            caller: CallerContext {
                session_id: parent_session_id.clone(),
                agent_id: parent_agent_id.clone(),
                agent_type: None,
            },
            parent_session_id,
            parent_agent_id: Some(parent_agent_id),
            depth: self.depth,
            form: self.form,
            bubbles_asks: self.bubbles_asks,
            definition_name: self.definition_name,
            // 系统提示与任务说明不落盘：恢复依赖子会话转录，这两个字段读回时为空。
            // 其余展示字段也不落盘，读回的是只带模型与工具策略的部分快照。
            system_prompt: String::new(),
            presenter: AgentPresenter {
                tool_policy: self.tool_policy,
                model: self.model.map(|model| RuntimeModelRef {
                    provider: model.provider_id.unwrap_or_default(),
                    model: model.model_id,
                    reasoning_effort: self.reasoning_effort,
                    max_tokens: self.max_tokens,
                }),
                ..AgentPresenter::default()
            },
            isolation: None,
            // 工作目录是进程级事实，恢复时跟随宿主默认，不从台账还原。
            cwd: None,
            input: DispatchInput {
                description: self.description,
                task_prompt: String::new(),
                agent_type: self.agent_type,
                run_mode: None,
                register_name: None,
                isolation: None,
                ..DispatchInput::default()
            },
        };
        Ok(DispatchRecord {
            plan,
            status: self.status,
            terminating: false,
            submission_id: self.submission_id,
            task_id: self.task_id,
            summary: self.summary,
            error_type: self.error_type,
            created_at,
            updated_at,
            terminal_at,
        })
    }
}

/// 解析 RFC3339 时间。
fn parse_time(text: &str) -> Result<DateTime<Utc>, SubagentError> {
    DateTime::parse_from_rfc3339(text)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|_| meta("the dispatch ledger record carries an invalid timestamp"))
}

#[cfg(test)]
#[path = "../../../tests/unit/subagent/result/ledger/tests.rs"]
mod tests;
