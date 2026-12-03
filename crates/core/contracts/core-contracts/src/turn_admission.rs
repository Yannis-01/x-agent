//! Turn 接纳命令的中立存储协议，应用协调器仍然拥有内存队列。

use crate::{SubmitTurn, TurnState, model::ModelRef};
use std::error::Error;

/// 来源于服务端已验证的身份。所有者约束必须由存储在同一快照内核对。
#[derive(Clone, Copy)]
pub enum TurnAdmissionScope<'a> {
    Launcher,
    Owner(&'a str),
}

#[derive(Clone, Copy)]
pub struct TurnAdmissionRequest<'a> {
    pub scope: TurnAdmissionScope<'a>,
    pub branch_id: &'a str,
    pub submission: &'a SubmitTurn,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct AdmissionVersion {
    pub state: TurnState,
    pub version: i64,
}

#[derive(Clone, Copy)]
pub struct AdmissionPromotion<'a> {
    pub turn_id: &'a str,
    pub session_id: &'a str,
    pub before: AdmissionVersion,
    pub after: AdmissionVersion,
}

#[derive(Clone, Copy)]
pub struct AdmissionProvider<'a> {
    pub plugin_id: &'a str,
    pub plugin_version: &'a str,
    pub config_digest: [u8; 32],
}

#[derive(Clone, Copy)]
pub struct AdmissionModel<'a> {
    /// 在接纳时解析出的具体模型，包括会话无显式选择时的部署默认。
    pub selected: &'a ModelRef,
    /// 解析时读取的显式会话选择，由存储在同一写事务内复核。
    pub expected: Option<&'a ModelRef>,
    /// ABA-safe selection revision, absent for sessions without an explicit selection.
    pub expected_revision: Option<i64>,
}

pub struct TurnAdmissionPlan<'a> {
    pub request: TurnAdmissionRequest<'a>,
    pub turn_id: &'a str,
    pub version: AdmissionVersion,
    pub promotion: Option<AdmissionPromotion<'a>>,
    pub model_credential_scope: Option<&'a str>,
    pub provider: Option<AdmissionProvider<'a>>,
    pub model: Option<AdmissionModel<'a>>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct TurnAdmissionReceipt {
    pub turn_id: String,
    pub session_id: String,
    pub branch_id: String,
    pub queue_sequence: i64,
    pub version: AdmissionVersion,
}

pub type AdmissionBackendError = Box<dyn Error + Send + Sync>;

#[derive(Debug)]
pub enum TurnAdmissionWrite {
    Committed {
        receipt: TurnAdmissionReceipt,
        /// 与主事务分离的快照错误。接纳已经生效，客户端仍应收到成功回执。
        snapshot_error: Option<AdmissionBackendError>,
    },
    Replayed(TurnAdmissionReceipt),
}

#[derive(Debug)]
pub enum TurnAdmissionError {
    SessionNotFound,
    BranchNotFound,
    IdempotencyConflict,
    Conflict,
    RecoveryRequired,
    QueueFull,
    Busy,
    MaintenanceRequired,
    Unavailable(Option<AdmissionBackendError>),
}

/// 同步命令在持久协调临界区内调用。储存实现负责完整的原子事务。
pub trait TurnAdmissionStore: Send + Sync {
    fn queue_capacity(&self) -> usize;

    fn check_admission_health(&self) -> Result<(), TurnAdmissionError> {
        Ok(())
    }

    /// 在同一读快照核对归属，再按请求标识、分支、输入、客户端能力和单次选模读取原始回执。
    fn inspect_admission(
        &self,
        request: TurnAdmissionRequest<'_>,
    ) -> Result<Option<TurnAdmissionReceipt>, TurnAdmissionError>;

    /// 在写事务内重新核对归属和幂等，并一起提交消息、Turn、队列、能力绑定、回执与事实。
    /// 已规划的队首提升必须在同一事务内完成。
    fn commit_admission(
        &self,
        plan: TurnAdmissionPlan<'_>,
    ) -> Result<TurnAdmissionWrite, TurnAdmissionError>;
}
