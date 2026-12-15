//! 隔离工作副本的领域端口：子代理按需在临时 git worktree 里运行。
//!
//! 谁用：`Subagent` 的四种执行形态。派发显式请求隔离（[`crate::subagent::DispatchInput::isolation`]）
//! 时，执行层在子会话建好之后为它建立一份工作副本，并把子会话的工作目录切进去；运行收场时再把
//! 副本收掉——没有未提交变更就删除，有变更就保留，交由父级或用户处理。未请求隔离时本端口完全
//! 不被调用。
//!
//! 为什么是端口而不是直接依赖某个插件：隔离的**建立方式**属于宿主能力（会话的 worktree 服务），
//! 协同层只关心“建出来、拿到路径、收尾”。实现方是宿主侧的适配器；宿主没有这项能力时注入
//! [`DisabledWorkspace`]，派发在**任何会话动作之前**按不可用拒绝，而不是静默地退回共享工作目录。
//!
//! 端口是异步的：建立副本要跑 git、切换会话工作目录，收尾要检查变更并可能删除目录，两者都不是
//! 台账写入。返回 [`BoxFuture`]，因此可以放进 `Arc<dyn SubagentWorkspacePort>` 由执行层共享。

use std::path::PathBuf;

use core_contracts::SessionId;

use crate::AgentCoordinationError;
use crate::subagent::BoxFuture;

/// 一次已建立的隔离工作副本。
///
/// 只有建立成功才有这个值：创建失败按派发失败报出，不存在“半个副本”的凭据。收尾时原样交回
/// [`SubagentWorkspacePort::release`]，因此路径与分支不需要再有别的副本。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceLease {
    /// 副本所属的子会话标识；它就是子代理标识（分叉形态是分叉出来的子会话）。
    pub session_id: SessionId,
    /// 副本的绝对路径：子会话的工作目录已经切到这里。
    pub path: PathBuf,
    /// 副本对应的分支名；重跑或合并时按它定位。
    pub branch: String,
}

/// 一次收尾的结局。
///
/// 只有两种：目录已经删除，或者因为有未提交/未合并的变更而保留。实现**不**把“检查失败”伪装成
/// 其中一种——那会上报一个与磁盘不符的事实；检查或删除失败走 [`AgentCoordinationError`]。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceRelease {
    /// 没有未提交变更：目录与分支已删除。
    Removed,
    /// 有未提交变更或未合并提交：目录与分支都保留，留给父级或用户处理。
    Kept,
}

/// 隔离工作副本端口。
///
/// 对象安全：方法不带泛型，`Self` 不出现在签名里，因此可以放进
/// `Arc<dyn SubagentWorkspacePort>` 由执行层持有。
///
/// # 调用约定
///
/// 1. 派发层产出带 `isolation` 的计划后，执行层**先**调 [`SubagentWorkspacePort::is_available`]，
///    不可用就按派发失败报出——这一步早于建会话与分叉，不能先造出会话再发现没有隔离能力；
/// 2. 子会话建好之后调 [`SubagentWorkspacePort::create`]，拿到 [`WorkspaceLease`]；
/// 3. 运行收场（无论完成、失败还是被终止）时调 [`SubagentWorkspacePort::release`]。运行没有开始的
///    失败路径（登记被拒、提交失败）同样要收尾，否则副本无人认领。
pub trait SubagentWorkspacePort: Send + Sync {
    /// 本宿主是否提供隔离工作副本。
    ///
    /// 只读探测，不建立任何东西。返回 `false` 表示请求隔离的派发必须被拒绝：本端口没有“不隔离
    /// 也能跑”的降级——那会把一次请求了隔离的运行悄悄放进共享工作目录。
    fn is_available(&self) -> bool;

    /// 为子会话建立工作副本，并把它切换为该会话的工作目录。
    ///
    /// 失败时不留下可用的副本，也不会回退到共享工作目录；调用方按派发失败处理。`session_id`
    /// 必须是已经存在的子会话：副本的基准目录由该会话当时的工作目录决定。
    fn create<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<WorkspaceLease, AgentCoordinationError>>;

    /// 收尾：没有未提交变更就删除目录与分支，有变更就保留。
    ///
    /// 成功返回实际结局；检查或删除失败返回错误，由调用方按“收尾失败”记诊断——收尾发生在运行
    /// 终态之后，不能反过来改写已经成立的派发结果。
    fn release<'a>(
        &'a self,
        lease: &'a WorkspaceLease,
    ) -> BoxFuture<'a, Result<WorkspaceRelease, AgentCoordinationError>>;
}

/// 宿主没有隔离能力时注入的实现：不可用，任何调用都按内部错误拒绝。
///
/// 它与任务运行时的不可用桩同形：能力缺席是装配期就确定的事实，调用方用
/// [`SubagentWorkspacePort::is_available`] 判断，不靠调用失败来发现。
pub struct DisabledWorkspace;

impl SubagentWorkspacePort for DisabledWorkspace {
    /// 永远不可用：派发层据此在请求隔离时拒绝，而不是退回共享工作目录。
    fn is_available(&self) -> bool {
        false
    }

    /// 永远拒绝：不可用的端口没有“建立失败时降级”的语义。
    fn create<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<WorkspaceLease, AgentCoordinationError>> {
        Box::pin(async move { Err(unavailable()) })
    }

    /// 永远拒绝：没有可用副本时不会有凭据，调用到这里说明装配有误。
    fn release<'a>(
        &'a self,
        _lease: &'a WorkspaceLease,
    ) -> BoxFuture<'a, Result<WorkspaceRelease, AgentCoordinationError>> {
        Box::pin(async move { Err(unavailable()) })
    }
}

/// 不可用端口的固定说明：稳定文案，便于调用方与日志对照。
fn unavailable() -> AgentCoordinationError {
    AgentCoordinationError::Internal {
        detail: "isolation workspaces are unavailable in this host".to_owned(),
    }
}
