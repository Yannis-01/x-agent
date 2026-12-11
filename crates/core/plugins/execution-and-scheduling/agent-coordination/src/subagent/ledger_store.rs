//! 跨重启派发台账的落盘存储。
//!
//! 每个子代理一个文件，统一放在**全局台账目录**（`{session_data_root}/_ledger`）下：
//!
//! ```text
//! {session_data_root}/_ledger/agent-{agent_id}@{parent_session_id}.ledger.json
//! ```
//!
//! 文件名同时承载两个标识：按 agent id 直接定位（续命/查询），按父会话过滤（候选/列表/淘汰）
//! 只需要读目录名，不必先解析文件内容。两者都是 UUID 形状，`@` 与 `.` 不会出现在标识里；
//! 写入前仍做单段校验，非法标识按 [`AgentCoordinationError::Meta`] 拒绝。
//!
//! # 职责边界
//!
//! 本层只做“记录 ↔ 文件”的转换与目录操作：写入是整体替换（[`FsWriteIntent::Unconditional`]），
//! 读取不建目录，淘汰只删文件。内存台账、状态判断、首终态生效与恢复投影都在结果层/恢复层，
//! 本层不持有 `DispatchGate`。
//!
//! # 不落盘的内容
//!
//! `system_prompt` 与 `task_prompt` 不落盘：恢复依赖子会话转录，台账只保存“怎么把它重新跑起来”
//! 的身份与执行选项。读回的 `DispatchPlan` 因此是**部分计划**：`task_prompt` 为空、`system_prompt`
//! 为空，其余字段与首次派发一致。
//!
//! # 写失败
//!
//! 目录建不出来、序列化失败、解析失败与文件读写失败一律映射为 [`AgentCoordinationError::Meta`]，
//! `detail` 只保留稳定错误码，不带本机路径与文件内容。是否把失败升级为派发/终止失败由调用方决定
//! （结果层只记 WARN）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::ports::TaskId;
use agent_coordination_contracts::subagent::{
    CallerContext, DispatchInput, SubagentForm, SubagentStatus,
};
use agent_runtime_contracts::execution_and_scheduling::ModelRef as RuntimeModelRef;
use agent_runtime_contracts::runtime::ToolPolicy;
use chrono::{DateTime, Utc};
use core_contracts::{AgentId, ModelRef, SessionId};
use fs_contracts::{FileSystemService, FsError, FsMutationGuard, FsWriteIntent};
use tokio::sync::{Mutex, MutexGuard};

use crate::subagent::types::{DispatchPlan, DispatchRecord};

/// 台账文件名的前缀。
const FILE_PREFIX: &str = "agent-";
/// 台账文件名的后缀。
const FILE_SUFFIX: &str = ".ledger.json";
/// 标识之间的分隔符：两个标识都是 UUID 形状，不会包含这个字符。
const ID_SEPARATOR: char = '@';
/// 台账目录名：挂在会话数据根下，`_` 开头不会与会话 ID 冲突。
pub(crate) const LEDGER_DIR: &str = "_ledger";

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
    /// 台账根目录：`{session_data_root}/_ledger`。
    root: PathBuf,
    /// 域内取消信号：代次退出时取消，在途读写返回取消错误。
    signal: core_contracts::CancellationToken,
    /// 全局写锁：各层在做“读内存/读盘 → 判断 → 写盘 → 改内存”时持有。
    write_lock: Mutex<()>,
}

impl LedgerStoreLayer {
    /// 用文件系统服务、台账根目录与域内取消信号构造存储层。
    pub(crate) fn new(
        fs: Arc<FileSystemService>,
        root: PathBuf,
        signal: core_contracts::CancellationToken,
    ) -> Self {
        Self {
            fs,
            root,
            signal,
            write_lock: Mutex::new(()),
        }
    }

    /// 取全局写锁；所有台账变更都必须持有它。
    pub(crate) async fn lock(&self) -> MutexGuard<'_, ()> {
        self.write_lock.lock().await
    }

    /// 一条记录的文件名：`agent-{agent}@{parent}.ledger.json`。
    fn file_name(agent_id: &AgentId, parent_session: &SessionId) -> String {
        format!(
            "{FILE_PREFIX}{}{ID_SEPARATOR}{}{FILE_SUFFIX}",
            agent_id.as_str(),
            parent_session.as_str()
        )
    }

    /// 一条记录的绝对路径；标识不合法或含分隔符时返回 [`AgentCoordinationError::Meta`]。
    fn path_for(
        &self,
        agent_id: &AgentId,
        parent_session: &SessionId,
    ) -> Result<PathBuf, AgentCoordinationError> {
        if !is_file_segment(agent_id.as_str()) || !is_file_segment(parent_session.as_str()) {
            return Err(meta("the ledger record identifiers are not path-safe"));
        }
        Ok(self.root.join(Self::file_name(agent_id, parent_session)))
    }

    /// 一条记录的绝对路径。
    fn record_path(&self, record: &DispatchRecord) -> Result<PathBuf, AgentCoordinationError> {
        self.path_for(&record.plan.agent_id, &record.plan.parent_session_id)
    }

    /// 建出台账根目录；建不出来按固定说明报错。
    fn ensure_root(&self) -> Result<(), AgentCoordinationError> {
        std::fs::create_dir_all(&self.root).map_err(|error| AgentCoordinationError::Meta {
            detail: format!(
                "the dispatch ledger directory could not be created: {:?}",
                error.kind()
            ),
        })
    }

    /// 解析一个路径；失败按 [`AgentCoordinationError::Meta`] 报出。
    async fn resolve(
        &self,
        path: PathBuf,
    ) -> Result<fs_contracts::FsTarget, AgentCoordinationError> {
        self.fs
            .resolve(&path, None, &self.signal)
            .await
            .map_err(|error| meta_fs(&error))
    }

    /// 覆盖写一条记录（创建或整体替换）。
    pub(crate) async fn write(
        &self,
        record: &DispatchRecord,
    ) -> Result<(), AgentCoordinationError> {
        self.ensure_root()?;
        let path = self.record_path(record)?;
        let target = self.resolve(path).await?;
        let text = serialise(record)?;
        self.fs
            .write_text(&target, &text, FsWriteIntent::Unconditional, &self.signal)
            .await
            .map(|_| ())
            .map_err(|error| meta_fs(&error))
    }

    /// 只按 agent id 读一条记录；靠文件名前缀扫描定位，不解析其它文件。
    pub(crate) async fn read_any(
        &self,
        agent_id: &AgentId,
    ) -> Result<Option<DispatchRecord>, AgentCoordinationError> {
        for name in self.names().await? {
            let Some((file_agent, _parent)) = parse_file_name(&name) else {
                continue;
            };
            if file_agent == agent_id.as_str() {
                return self.read_path(&self.root.join(name)).await;
            }
        }
        Ok(None)
    }

    /// 列出某个父会话名下的全部台账记录；损坏的文件跳过并记一条固定 WARN。
    pub(crate) async fn list(
        &self,
        parent_session: &SessionId,
    ) -> Result<Vec<DispatchRecord>, AgentCoordinationError> {
        let mut records = Vec::new();
        for name in self.names().await? {
            let Some((agent, parent)) = parse_file_name(&name) else {
                continue;
            };
            if parent != parent_session.as_str() {
                continue;
            }
            match self.read_path(&self.root.join(&name)).await {
                Ok(Some(record)) => records.push(record),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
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
        agent_id: &AgentId,
        parent_session: &SessionId,
    ) -> Result<(), AgentCoordinationError> {
        let path = self.path_for(agent_id, parent_session)?;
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
    pub(crate) async fn prune(
        &self,
        parent_session: &SessionId,
        cap: usize,
        live: &std::collections::HashSet<AgentId>,
    ) -> Result<Vec<AgentId>, AgentCoordinationError> {
        let mut records = Vec::new();
        for name in self.names().await? {
            let Some((_, parent)) = parse_file_name(&name) else {
                continue;
            };
            if parent != parent_session.as_str() {
                continue;
            }
            match self.read_path(&self.root.join(&name)).await {
                Ok(Some(record)) => {
                    if live.contains(&record.plan.agent_id) {
                        continue;
                    }
                    records.push(project_restart(&record, false));
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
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
            let parent = record.plan.parent_session_id.clone();
            match self.delete(&agent_id, &parent).await {
                Ok(()) => removed.push(agent_id),
                Err(error) => {
                    tracing::warn!(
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
    async fn names(&self) -> Result<Vec<String>, AgentCoordinationError> {
        // 台账根目录可能还没建出来：先建，避免把“还没有任何记录”当成错误。
        self.ensure_root()?;
        let target = self.resolve(self.root.clone()).await?;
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
    async fn read_path(
        &self,
        path: &Path,
    ) -> Result<Option<DispatchRecord>, AgentCoordinationError> {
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

/// 按稳定错误码构造一个不含路径的 [`AgentCoordinationError::Meta`]。
fn meta(detail: impl Into<String>) -> AgentCoordinationError {
    AgentCoordinationError::Meta {
        detail: detail.into(),
    }
}

/// 把上游 fs 失败压成一句**路径无关**的诊断。
fn meta_fs(error: &FsError) -> AgentCoordinationError {
    meta(format!(
        "the dispatch ledger operation failed: {}",
        error.code.as_str()
    ))
}

/// 序列化一条记录。
fn serialise(record: &DispatchRecord) -> Result<String, AgentCoordinationError> {
    serde_json::to_string_pretty(&LedgerDocument::from_record(record))
        .map_err(|_| meta("the dispatch ledger record could not be serialised"))
}

/// 解析一条记录。
fn parse_record(text: &str) -> Result<DispatchRecord, AgentCoordinationError> {
    let document: LedgerDocument = serde_json::from_str(text)
        .map_err(|_| meta("the dispatch ledger record is not a valid document"))?;
    document.into_record()
}

/// 判断一个标识能否作为文件名的一段：非空、不是 `.`/`..`、不含路径分隔符、冒号与分隔符。
fn is_file_segment(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
        && !name.contains("..")
        && !name.contains(ID_SEPARATOR)
}

/// 解析台账文件名：`agent-{agent}@{parent}.ledger.json`。
fn parse_file_name(name: &str) -> Option<(&str, &str)> {
    let stem = name.strip_prefix(FILE_PREFIX)?.strip_suffix(FILE_SUFFIX)?;
    let (agent, parent) = stem.split_once(ID_SEPARATOR)?;
    (!agent.is_empty() && !parent.is_empty()).then_some((agent, parent))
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
            definition_name: record.plan.definition_name.clone(),
            agent_type: record.plan.input.agent_type.clone(),
            // 落盘用模型域形状：运行期引用里的空接入标识在盘上写成缺省，读回时还原。
            model: record.plan.model.as_ref().map(|model| ModelRef {
                provider_id: (!model.provider.is_empty()).then(|| model.provider.clone()),
                model_id: model.model.clone(),
            }),
            reasoning_effort: record
                .plan
                .model
                .as_ref()
                .and_then(|model| model.reasoning_effort.clone()),
            max_tokens: record
                .plan
                .model
                .as_ref()
                .and_then(|model| model.max_tokens),
            tool_policy: record.plan.tool_policy.clone(),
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
    fn into_record(self) -> Result<DispatchRecord, AgentCoordinationError> {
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
            definition_name: self.definition_name,
            // 系统提示与任务说明不落盘：恢复依赖子会话转录，这两个字段读回时为空。
            system_prompt: String::new(),
            tool_policy: self.tool_policy,
            model: self.model.map(|model| RuntimeModelRef {
                provider: model.provider_id.unwrap_or_default(),
                model: model.model_id,
                reasoning_effort: self.reasoning_effort,
                max_tokens: self.max_tokens,
            }),
            permission_mode: None,
            isolation: None,
            max_turns: None,
            // 工作目录是进程级事实，恢复时跟随宿主默认，不从台账还原。
            cwd: None,
            input: DispatchInput {
                description: self.description,
                task_prompt: String::new(),
                agent_type: self.agent_type,
                run_mode: None,
                inherit_context: false,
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
fn parse_time(text: &str) -> Result<DateTime<Utc>, AgentCoordinationError> {
    DateTime::parse_from_rfc3339(text)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|_| meta("the dispatch ledger record carries an invalid timestamp"))
}

#[cfg(test)]
#[path = "../../tests/unit/subagent/ledger_store/tests.rs"]
mod tests;
