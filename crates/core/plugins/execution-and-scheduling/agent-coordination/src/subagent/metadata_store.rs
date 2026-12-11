//! 子代理元数据存储层：把一次派发的元数据落到父会话的 `subagents/agent-<id>.meta.json`。
//!
//! 元数据是派发台账的**落盘副本**：台账活在进程里，重启即消失；元数据文件按子代理标识
//! 一个文件，进程重启后仍能回答"这个子代理是谁派发的、什么类型、多深、最后怎么了"。
//!
//! # 落点
//!
//! ```text
//! {session_data_dir(父会话)}/subagents/agent-{子代理标识}.meta.json
//! ```
//!
//! 与子代理转录 `subagents/agent-{id}.jsonl` 同一套布局：`subagents/` 目录属于**父会话**的
//! 会话目录，子代理标识决定文件名。写入前先建出 `subagents/` 目录（`create_dir_all`，幂等），
//! 因此调用方不必预先建目录；读取路径**不**建目录——读一份不存在的元数据就该得到 `Ok(None)`，
//! 建目录会把"没有记录"变成"有一个空文件"。
//!
//! # 两次写入
//!
//! 同一份文件在生命周期里被整体替换**两次**，两次的职责不同：
//!
//! 1. **派发时**（[`record_metadata`]）：写身份字段与 `startTime`，不写终态——运行中的子代理
//!    没有终态可言；
//! 2. **收场时**（[`record_terminal_metadata`]）：结果层在首次写入台账终态时读回文件，补
//!    `status` 与 `endTime`。第二次写入失败只记告警，元数据是展示用的落盘副本，不改写台账里
//!    已经成立的终态。
//!
//! 读取方因此必须把 `status`/`endTime` 的缺失理解为"尚未收场或旧版本文件"，而不是"成功但为空"。
//!
//! # `get_session_data_dir` 还是 mock
//!
//! 契约侧已经有 `SessionApi::get_session_data_dir`（`CodeAgentContracts` ≥ `f49163b1`，返回
//! `{data-dir}/projects/{sanitize(工作目录)}/{session_id}/`），但本仓 `Cargo.lock` 仍钉在
//! `4a5c9a5c`——那个版本没有这个方法。升级依赖要先完成两件与本模块无关的迁移
//! （`configuration-and-feature-flags` 的 settings 契约重构、`observability-service` 的导入迁移），
//! 并且 Core 的 `session-management` 需要实现该方法（当前会走契约默认实现、返回 `Internal`）。
//!
//! 因此本层先用"配置里的会话数据根 + 会话标识"拼出路径（[`MockSessionDataDirectory`]）。它只在
//! **一处**被替换：把 [`SessionDataDirectory`] 的实现换成对 `SessionService::api.get_session_data_dir`
//! 的转发即可，存储层与三种执行形态的调用点都不用动。
//!
//! # 失败约定
//!
//! 取目录、建目录、写入与解析失败一律映射为 [`AgentCoordinationError::Meta`]，`detail` 只保留
//! 上游的稳定错误码（fs 插件的 `Display` 会带上本机绝对路径，而错误对象可能进入工具载荷与
//! 日志，禁止把路径带出去）。**写入失败不改变派发结果**：元数据是诊断与恢复用的旁路事实，
//! 调用方拿到的是执行结果，写不进去只记一条固定告警（见 [`record_metadata`]）。
//!
//! # 为什么用 `FileSystemService` 而不是 `std::fs`
//!
//! 读写走契约（`resolve`/`stat`/`read_text`/`write_text`），沙箱与权限规则因此对元数据文件
//! 同样生效。只有**建目录**必须用 `std::fs`：契约没有建目录能力（与团队目录布局同一取舍，见
//! [`crate::team::types`] 的模块文档）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::{
    BoxFuture, SubagentMetadata, SubagentMetadataLocation, SubagentMetadataStore, SubagentStatus,
};
use chrono::{DateTime, Utc};
use core_contracts::{CancellationToken, SessionId};
use fs_contracts::{FileSystemService, FsError, FsTarget, FsWriteIntent};

use crate::subagent::types::DispatchPlan;

/// 子代理产物所在的目录名：挂在会话目录下。
const SUBAGENTS_DIR: &str = "subagents";
/// 元数据文件的扩展名；文件名是 `agent-<id>.meta.json`。
const METADATA_EXTENSION: &str = "meta.json";

/// 会话数据目录端口：回答"一个会话把它的数据保存在哪儿"。
///
/// 端口只有一个方法，且**同步**：它只做路径运算，不读写文件。真实宿主接入时若接口是异步的，
/// 换实现的同时把这里改成 `BoxFuture` 即可，存储层与调用点不受影响。
// TODO(session-data-dir): 换成 `SessionService::api.get_session_data_dir` 的转发；替换时删除本
// 端口、[`MockSessionDataDirectory`] 与插件配置里的 `session_data_root` 三个临时件。前置条件见
// 模块文档：本仓的 `CodeAgentContracts` 版本要先跟上（含 settings 契约迁移），且 session-management
// 要实现该方法。
pub trait SessionDataDirectory: Send + Sync {
    /// 返回一个会话的数据目录：`{会话数据根}/{会话标识}`。
    ///
    /// # 错误
    ///
    /// 会话标识不能作为单段路径名时返回 [`AgentCoordinationError::Meta`]（`detail` 是固定说明，
    /// 不带本机路径）。
    fn session_data_dir(&self, session_id: &SessionId) -> Result<PathBuf, AgentCoordinationError>;
}

/// `get_session_data_dir` 的 mock 实现：`{session_data_root}/{session_id}`。
///
/// 根目录由装配方经 [`crate::AgentCoordinationConfig::session_data_root`] 给出（生产是
/// `{config_home}/projects`，测试是临时目录），因此本层不读环境变量、不猜工作目录。
/// **已知差异**：真实接口会再补一段净化后的工作目录（`projects/{sanitize(cwd)}/{session_id}`），
/// mock 只到 `projects/{session_id}`——与磁盘上的会话目录不同层，接入真实接口后自动对齐。
#[derive(Clone, Debug)]
pub struct MockSessionDataDirectory {
    /// 会话目录的父目录；其下每个子目录是一个会话。
    session_data_root: PathBuf,
}

impl MockSessionDataDirectory {
    /// 用给定的会话数据根目录构造 mock。
    pub fn new(session_data_root: PathBuf) -> Self {
        Self { session_data_root }
    }
}

impl SessionDataDirectory for MockSessionDataDirectory {
    /// 见 [`SessionDataDirectory::session_data_dir`]。
    fn session_data_dir(&self, session_id: &SessionId) -> Result<PathBuf, AgentCoordinationError> {
        // 会话标识来自调用方，先确认它是单段路径名再拼：`..` 与路径分隔符都会逃出会话目录。
        if !is_single_segment(session_id.as_str()) {
            return Err(invalid_segment("session id"));
        }
        Ok(self.session_data_root.join(session_id.as_str()))
    }
}

/// 元数据存储层的实现：文件系统服务 + 会话数据目录端口 + 域内取消信号。
///
/// 三个字段在构造之后不再变化，因此本结构内部没有可变状态，可以安全地放进 `Arc` 供三种执行
/// 形态共享。
pub struct MetadataStoreLayer {
    /// 文件系统服务：元数据文件的解析、读取与写入都经它（沙箱与权限规则同样生效）。
    fs: Arc<FileSystemService>,
    /// 会话数据目录端口：回答父会话的目录在哪儿。
    directories: Arc<dyn SessionDataDirectory>,
    /// 域内取消信号：装配在代次退出时取消它，在途读写随之返回 `Aborted`。
    signal: CancellationToken,
}

impl MetadataStoreLayer {
    /// 用上游服务、会话数据目录端口与域内取消信号构造存储层。
    ///
    /// 装配方在 `apply` 时把三者一次性交给这里；测试按同样的形状注入临时目录与替身 fs。
    pub fn new(
        fs: Arc<FileSystemService>,
        directories: Arc<dyn SessionDataDirectory>,
        signal: CancellationToken,
    ) -> Self {
        Self {
            fs,
            directories,
            signal,
        }
    }

    /// 元数据所在目录：`{session_data_dir(父会话)}/subagents`。
    fn subagents_dir(
        &self,
        location: &SubagentMetadataLocation,
    ) -> Result<PathBuf, AgentCoordinationError> {
        Ok(self
            .directories
            .session_data_dir(&location.parent_session_id)?
            .join(SUBAGENTS_DIR))
    }

    /// 元数据文件路径：`{session_data_dir(父会话)}/subagents/agent-{子代理标识}.meta.json`。
    ///
    /// 子代理标识同样先过单段校验：它来自派发层新铸的 UUID，但不是类型系统保证的事，而
    /// `../..` 会写到会话目录之外。
    fn metadata_path(
        &self,
        location: &SubagentMetadataLocation,
    ) -> Result<PathBuf, AgentCoordinationError> {
        if !is_single_segment(location.agent_id.as_str()) {
            return Err(invalid_segment("subagent id"));
        }
        Ok(self.subagents_dir(location)?.join(format!(
            "agent-{}.{METADATA_EXTENSION}",
            location.agent_id.as_str()
        )))
    }

    /// 解析一个绝对路径；失败按 [`AgentCoordinationError::Meta`] 报出。
    async fn resolve(&self, path: PathBuf) -> Result<FsTarget, AgentCoordinationError> {
        self.fs
            .resolve(&path, None, &self.signal)
            .await
            .map_err(|error| meta_error(&error))
    }
}

impl SubagentMetadataStore for MetadataStoreLayer {
    /// 见 [`SubagentMetadataStore::write_metadata`]。
    ///
    /// 先建出 `subagents/` 目录再写：真实 provider 在 `CreateIfAbsent` 路径上会顺手建父目录，
    /// 在整体替换路径上则要求父目录存在，两种行为不应该决定调用方要不要建目录。
    fn write_metadata<'a>(
        &'a self,
        location: &'a SubagentMetadataLocation,
        metadata: SubagentMetadata,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        Box::pin(async move {
            let path = self.metadata_path(location)?;
            let directory = self.subagents_dir(location)?;
            create_directory(&directory)?;
            let target = self.resolve(path).await?;
            let text = serialise(&metadata)?;
            // 整体替换：一份元数据对应一个子代理，重复写入说明它的投影被刷新（派发时身份、
            // 收场时终态），后者才是当前取值。
            self.fs
                .write_text(&target, &text, FsWriteIntent::Unconditional, &self.signal)
                .await
                .map(|_| ())
                .map_err(|error| meta_error(&error))
        })
    }

    /// 见 [`SubagentMetadataStore::read_metadata`]。
    ///
    /// 先 `stat` 再读：`stat` 说没有就是 `Ok(None)`，文件在但读不出来才是错误。解析失败同样
    /// 报 [`AgentCoordinationError::Meta`]——损坏的元数据不能静默当成"没有记录"。
    fn read_metadata<'a>(
        &'a self,
        location: &'a SubagentMetadataLocation,
    ) -> BoxFuture<'a, Result<Option<SubagentMetadata>, AgentCoordinationError>> {
        Box::pin(async move {
            let path = self.metadata_path(location)?;
            let target = self.resolve(path).await?;
            match self.fs.stat(&target, &self.signal).await {
                Ok(None) => Ok(None),
                Ok(Some(_)) => {
                    let read = self
                        .fs
                        .read_text(&target, &self.signal)
                        .await
                        .map_err(|error| meta_error(&error))?;
                    serde_json::from_str::<SubagentMetadata>(&read.text)
                        .map(Some)
                        .map_err(|_| corrupt_metadata())
                }
                Err(error) => Err(meta_error(&error)),
            }
        })
    }
}

/// 按派发计划拼出要落盘的元数据。
///
/// 字段来源一一对应：`agent_type` 取请求的原始类型（未声明时为 `None`，不填通用代理名）；
/// `nested_agent_depth` 取计划里的深度；`description` 取请求的任务描述（空描述按"没有"处理）；
/// `parent_session_id` 取计划里的父会话；`start_time` 取调用方给出的本次派发开始时刻。
///
/// `status` 与 `end_time` **不在这一步写**：运行中的子代理没有终态，终态由
/// [`record_terminal_metadata`] 在结果层首次写入终态时回写。
pub(crate) fn metadata_for(plan: &DispatchPlan, started_at: DateTime<Utc>) -> SubagentMetadata {
    SubagentMetadata {
        agent_type: plan.input.agent_type.clone(),
        // TODO(worktree-isolation): 隔离工作区（`session-worktree`）落地后写真实路径；当前
        // 派发计划里没有工作区，未请求隔离时该字段恒为 `None`（与 `InheritedResult` 一致）。
        worktree_path: None,
        nested_agent_depth: Some(plan.depth),
        description: Some(plan.input.description.clone()).filter(|text| !text.is_empty()),
        parent_session_id: Some(plan.parent_session_id.clone()),
        status: None,
        start_time: Some(started_at),
        end_time: None,
    }
}

/// 把这次派发的元数据落盘；失败只记一条固定告警。
///
/// 三种执行形态共用：元数据是旁路事实，写不进去**不**改写派发结果——调用方要的是执行结果，
/// 元数据缺失属于诊断问题。告警只带子代理标识与稳定错误码，不带路径与文件内容。
pub(crate) async fn record_metadata(
    metadata_store: &dyn SubagentMetadataStore,
    plan: &DispatchPlan,
) {
    let location = SubagentMetadataLocation {
        parent_session_id: plan.parent_session_id.clone(),
        agent_id: plan.agent_id.clone(),
    };
    if let Err(error) = metadata_store
        .write_metadata(&location, metadata_for(plan, Utc::now()))
        .await
    {
        tracing::warn!(
            agent_id = %plan.agent_id,
            code = error.code(),
            "the subagent metadata could not be persisted"
        );
    }
}

/// 把子代理的终态回写到元数据：读回现有文件，补上 `status` 与 `end_time` 后整体替换。
///
/// 只由结果层在**首次**写入终态时调用（幂等：第二次终态通知不会再走到这里）。文件不存在说明
/// 派发时那次写入没成功或子代理还没建出会话，这里什么也不做——凭空造一份只有终态的元数据
/// 会让读方以为身份字段"已知为空"。
///
/// 读取或写入失败只记一条固定告警：终态在派发台账里已经成立，元数据是展示用的落盘副本，
/// 写不进去不该把一次成功的结算报成失败。告警只带子代理标识与稳定错误码，不带路径与内容。
pub(crate) async fn record_terminal_metadata(
    metadata_store: &dyn SubagentMetadataStore,
    location: &SubagentMetadataLocation,
    status: SubagentStatus,
    end_time: DateTime<Utc>,
) {
    let existing = match metadata_store.read_metadata(location).await {
        Ok(Some(metadata)) => metadata,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(
                agent_id = %location.agent_id,
                code = error.code(),
                "the subagent metadata could not be read before recording its terminal state"
            );
            return;
        }
    };
    let updated = SubagentMetadata {
        status: Some(status),
        end_time: Some(end_time),
        ..existing
    };
    if let Err(error) = metadata_store.write_metadata(location, updated).await {
        tracing::warn!(
            agent_id = %location.agent_id,
            code = error.code(),
            "the subagent terminal state could not be persisted in its metadata"
        );
    }
}

/// 建出 `subagents/` 目录；建不出来按 [`AgentCoordinationError::Meta`] 报出。
///
/// `std::io::Error` 的 `Display` 在部分平台会带上路径，因此只保留 `io::ErrorKind` 的调试名。
fn create_directory(directory: &Path) -> Result<(), AgentCoordinationError> {
    std::fs::create_dir_all(directory).map_err(|error| AgentCoordinationError::Meta {
        detail: format!(
            "the subagent metadata directory could not be created: {:?}",
            error.kind()
        ),
    })
}

/// 序列化一份元数据；失败时的 `detail` 是固定说明，不带文件内容。
fn serialise(metadata: &SubagentMetadata) -> Result<String, AgentCoordinationError> {
    serde_json::to_string_pretty(metadata).map_err(|_| AgentCoordinationError::Meta {
        detail: "the subagent metadata could not be serialised".to_owned(),
    })
}

/// 把上游 fs 失败压成一句**路径无关**的诊断：只保留稳定错误码（见模块文档）。
fn meta_error(error: &FsError) -> AgentCoordinationError {
    AgentCoordinationError::Meta {
        detail: format!(
            "the subagent metadata operation failed: {}",
            error.code.as_str()
        ),
    }
}

/// 元数据文件解析失败：固定说明，不转发 serde 的自由文本（可能含文件片段）。
fn corrupt_metadata() -> AgentCoordinationError {
    AgentCoordinationError::Meta {
        detail: "the subagent metadata is not a valid metadata document".to_owned(),
    }
}

/// 标识不能作为单段路径名时的固定错误。
fn invalid_segment(name: &str) -> AgentCoordinationError {
    AgentCoordinationError::Meta {
        detail: format!("the {name} is not a single path segment"),
    }
}

/// 判断一个标识能否作为单段路径：非空、不是 `.`、不含 `/`、`\`、`:`、`..`。
///
/// 与团队路径层的同名校验同规则：标识来自调用方或磁盘，拼进路径之前必须确认它不会越界。
fn is_single_segment(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
        && !name.contains("..")
}

#[cfg(test)]
#[path = "../../tests/unit/subagent/metadata_store/tests.rs"]
mod tests;
