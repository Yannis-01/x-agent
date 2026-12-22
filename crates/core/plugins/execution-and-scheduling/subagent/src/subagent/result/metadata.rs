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
//! # 会话数据目录的来源
//!
//! 父会话的数据目录由会话服务回答
//! （[`SessionApi::get_session_data_dir`](context_management_contracts::session::SessionApi::get_session_data_dir)）：
//! `{data-dir}/projects/{sanitize(工作目录)}/{session_id}/`。它与转录落在同一处，因此 `cd` 迁移
//! 转录后跟着搬到新项目目录；worktree 的临时切换只改当前工作目录，不改变数据目录。
//!
//! 接口只做路径运算：既不创建目录、也不校验目录是否存在。建出 `subagents/`、把文件写进去都是
//! 本层的事；会话未登记等失败按 [`SubagentError::Meta`] 报出。
//!
//! # 失败约定
//!
//! 取目录、建目录、写入与解析失败一律映射为 [`SubagentError::Meta`]，`detail` 只保留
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

use chrono::{DateTime, Utc};
use context_management_contracts::session::SessionError;
use context_management_contracts::session::service::SessionService;
use core_contracts::CancellationToken;
use fs_contracts::{FileSystemService, FsError, FsTarget, FsWriteIntent};
use subagent_contracts::SubagentError;
use subagent_contracts::subagent::{
    BoxFuture, SubagentMetadata, SubagentMetadataLocation, SubagentMetadataStore, SubagentStatus,
};

use crate::subagent::types::DispatchPlan;

/// 子代理产物所在的目录名：挂在会话目录下。
const SUBAGENTS_DIR: &str = "subagents";
/// 元数据文件的扩展名；文件名是 `agent-<id>.meta.json`。
const METADATA_EXTENSION: &str = "meta.json";

/// 元数据存储层的实现：文件系统服务 + 会话服务 + 域内取消信号。
///
/// 三个字段在构造之后不再变化，因此本结构内部没有可变状态，可以安全地放进 `Arc` 供执行实现
/// 共享。
pub struct MetadataStoreLayer {
    /// 文件系统服务：元数据文件的解析、读取与写入都经它（沙箱与权限规则同样生效）。
    fs: Arc<FileSystemService>,
    /// 会话服务：回答父会话的数据目录在哪儿（`SessionApi::get_session_data_dir`）。
    session: Arc<SessionService>,
    /// 域内取消信号：装配在代次退出时取消它，在途读写随之返回 `Aborted`。
    signal: CancellationToken,
}

impl MetadataStoreLayer {
    /// 用上游服务、会话服务与域内取消信号构造存储层。
    ///
    /// 装配方在 `apply` 时把三者一次性交给这里；测试按同样的形状注入替身会话与替身 fs。
    pub fn new(
        fs: Arc<FileSystemService>,
        session: Arc<SessionService>,
        signal: CancellationToken,
    ) -> Self {
        Self {
            fs,
            session,
            signal,
        }
    }

    /// 元数据所在目录：`{session_data_dir(父会话)}/subagents`。
    fn subagents_dir(&self, location: &SubagentMetadataLocation) -> Result<PathBuf, SubagentError> {
        // 会话标识来自调用方，先确认它是单段路径名再交给会话服务：`..` 与路径分隔符都不该
        // 混进数据目录的拼接。
        if !is_single_segment(location.parent_session_id.as_str()) {
            return Err(invalid_segment("session id"));
        }
        let directory = self
            .session
            .api
            .get_session_data_dir(&location.parent_session_id)
            .map_err(|error| session_error(&error))?;
        Ok(directory.join(SUBAGENTS_DIR))
    }

    /// 元数据文件路径：`{session_data_dir(父会话)}/subagents/agent-{子代理标识}.meta.json`。
    ///
    /// 子代理标识同样先过单段校验：它来自派发层新铸的 UUID，但不是类型系统保证的事，而
    /// `../..` 会写到会话目录之外。
    fn metadata_path(&self, location: &SubagentMetadataLocation) -> Result<PathBuf, SubagentError> {
        if !is_single_segment(location.agent_id.as_str()) {
            return Err(invalid_segment("subagent id"));
        }
        Ok(self.subagents_dir(location)?.join(format!(
            "agent-{}.{METADATA_EXTENSION}",
            location.agent_id.as_str()
        )))
    }

    /// 解析一个绝对路径；失败按 [`SubagentError::Meta`] 报出。
    async fn resolve(&self, path: PathBuf) -> Result<FsTarget, SubagentError> {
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
    ) -> BoxFuture<'a, Result<(), SubagentError>> {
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
    /// 报 [`SubagentError::Meta`]——损坏的元数据不能静默当成"没有记录"。
    fn read_metadata<'a>(
        &'a self,
        location: &'a SubagentMetadataLocation,
    ) -> BoxFuture<'a, Result<Option<SubagentMetadata>, SubagentError>> {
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
/// `worktree_path` 取本次运行实际建立的工作副本路径（未请求隔离时为 `None`，不写假的路径）；
/// `nested_agent_depth` 取计划里的深度；`description` 取请求的任务描述（空描述按"没有"处理）；
/// `parent_session_id` 取计划里的父会话；`start_time` 取调用方给出的本次派发开始时刻。
///
/// `status` 与 `end_time` **不在这一步写**：运行中的子代理没有终态，终态由
/// [`record_terminal_metadata`] 在结果层首次写入终态时回写。
pub(crate) fn metadata_for(
    plan: &DispatchPlan,
    started_at: DateTime<Utc>,
    worktree: Option<&Path>,
) -> SubagentMetadata {
    SubagentMetadata {
        agent_type: plan.input.agent_type.clone(),
        // 隔离工作副本由执行层在建出子会话之后建立：路径是这一次运行的事实，不是计划里的字段。
        worktree_path: worktree.map(Path::to_path_buf),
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
/// 写元数据的执行实现共用（同步、后台与继承型；静默 fork 不写）：元数据是旁路事实，写不进去
/// **不**改写派发结果——调用方要的是执行结果，元数据缺失属于诊断问题。告警只带子代理标识与
/// 稳定错误码，不带路径与文件内容。`worktree` 是本次运行实际建立的工作副本路径，未请求隔离时为
/// `None`。
pub(crate) async fn record_metadata(
    metadata_store: &dyn SubagentMetadataStore,
    plan: &DispatchPlan,
    worktree: Option<&Path>,
) {
    let location = SubagentMetadataLocation {
        parent_session_id: plan.parent_session_id.clone(),
        agent_id: plan.agent_id.clone(),
    };
    if let Err(error) = metadata_store
        .write_metadata(&location, metadata_for(plan, Utc::now(), worktree))
        .await
    {
        agent_telemetry::event!(Warn, "the subagent metadata could not be persisted");
        tracing::warn!(
            target: crate::LOG_TARGET,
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
            agent_telemetry::event!(
                Warn,
                "the subagent metadata could not be read before recording its terminal state",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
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
        agent_telemetry::event!(
            Warn,
            "the subagent terminal state could not be persisted in its metadata",
        );
        tracing::warn!(
            target: crate::LOG_TARGET,
            agent_id = %location.agent_id,
            code = error.code(),
            "the subagent terminal state could not be persisted in its metadata"
        );
    }
}

/// 建出 `subagents/` 目录；建不出来按 [`SubagentError::Meta`] 报出。
///
/// `std::io::Error` 的 `Display` 在部分平台会带上路径，因此只保留 `io::ErrorKind` 的调试名。
fn create_directory(directory: &Path) -> Result<(), SubagentError> {
    std::fs::create_dir_all(directory).map_err(|error| SubagentError::Meta {
        detail: format!(
            "the subagent metadata directory could not be created: {:?}",
            error.kind()
        ),
    })
}

/// 序列化一份元数据；失败时的 `detail` 是固定说明，不带文件内容。
fn serialise(metadata: &SubagentMetadata) -> Result<String, SubagentError> {
    serde_json::to_string_pretty(metadata).map_err(|_| SubagentError::Meta {
        detail: "the subagent metadata could not be serialised".to_owned(),
    })
}

/// 把上游 fs 失败压成一句**路径无关**的诊断：只保留稳定错误码（见模块文档）。
fn meta_error(error: &FsError) -> SubagentError {
    SubagentError::Meta {
        detail: format!(
            "the subagent metadata operation failed: {}",
            error.code.as_str()
        ),
    }
}

/// 把会话服务的失败压成一句**路径无关**的诊断：只保留变体的稳定名字。
///
/// 会话服务的若干变体带着本机路径或转录错误的原文，而错误对象可能进入工具载荷与日志；这里只
/// 保留"哪一类失败"，不转发原文。派发台账存储层回答会话目录时用同一份映射，但先把
/// `SessionError::NotFound` 单独映射为 [`SubagentError::SessionNotFound`]（恢复路由要据此回
/// 404，见 `subagent::result::ledger` 的模块文档）。
pub(crate) fn session_error(error: &SessionError) -> SubagentError {
    let code = match error {
        SessionError::InvalidInput(_) => "invalid_input",
        SessionError::AlreadyExists => "already_exists",
        SessionError::NotFound => "not_found",
        SessionError::StaleRevision { .. } => "stale_revision",
        SessionError::PersistenceDisabled => "persistence_disabled",
        SessionError::PersistenceFenced => "persistence_fenced",
        SessionError::FileAlreadyExists(_) => "file_already_exists",
        SessionError::Transcript(_) => "transcript",
        SessionError::CloseIncomplete(_) => "close_incomplete",
        SessionError::Internal(_) => "internal",
    };
    SubagentError::Meta {
        detail: format!("the session data directory is unavailable: {code}"),
    }
}

/// 元数据文件解析失败：固定说明，不转发 serde 的自由文本（可能含文件片段）。
fn corrupt_metadata() -> SubagentError {
    SubagentError::Meta {
        detail: "the subagent metadata is not a valid metadata document".to_owned(),
    }
}

/// 标识不能作为单段路径名时的固定错误。
///
/// 派发台账存储层用同一句说明：两处拒绝的是同一种输入。
pub(crate) fn invalid_segment(name: &str) -> SubagentError {
    SubagentError::Meta {
        detail: format!("the {name} is not a single path segment"),
    }
}

/// 判断一个标识能否作为单段路径：非空、不是 `.`、不含 `/`、`\`、`:`、`..`。
///
/// 与团队路径层的同名校验同规则：标识来自调用方或磁盘，拼进路径之前必须确认它不会越界。
/// 派发台账存储层（父会话目录与文件名）与元数据存储层共用这一份判断。
pub(crate) fn is_single_segment(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
        && !name.contains("..")
}

#[cfg(test)]
#[path = "../../../tests/unit/subagent/result/metadata/tests.rs"]
mod tests;
