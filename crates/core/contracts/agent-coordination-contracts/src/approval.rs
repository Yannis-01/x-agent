//! 审批答复的契约：选择、失败原因与转交给审批服务的端口。
//!
//! 协同层本身不决定 Allow/Deny，也不保存审批状态：团队成员的审批卡片身份由宿主填充，leader
//! 的答复原样转交给审批服务。因此这里只有三样东西——答复选择（[`ApprovalChoice`]）、转交时
//! 可能出现的失败（[`ApprovalReplyError`]）与转交端口（[`ApprovalReplyPort`]）。
//!
//! [`UnavailableApprovalReply`] 是默认实现：宿主没有把 permission-approval 适配进来时，一切
//! 答复一律按“审批服务不可用”拒绝。它让装配不必为“没有审批服务”写一个可选分支，也让缺失
//! 能力变成一条明确的失败而不是静默成功。

/// 审批答复的选择，与授权/审批契约的 `ReplyChoice` 一一对应。
///
/// 序列化取 `snake_case`（`once`/`always`/`reject`），与审批卡片上的三个按钮一一对应。
/// 是否允许“总是批准”由调用方决定：本类型只表达选择，不做政策判断。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalChoice {
    /// 只批准这一次。
    Once,
    /// 总是批准同一类请求；只在调用方明确选择时使用。
    Always,
    /// 拒绝这次请求。
    Reject,
}

/// 答复审批请求时可能出现的失败。
///
/// 变体按“哪一步失败”划分，`Display` 只写人能读的说明，不包含文件内容、提示词或本机路径。
/// 枚举标记为 `#[non_exhaustive]`：审批服务落地后可能补出更细的失败原因，消费方必须写通配
/// 分支。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum ApprovalReplyError {
    /// 宿主没有可用的审批服务（permission-approval 插件缺席，或本代次已退出）。
    #[error("the approval service is unavailable")]
    Unavailable,

    /// 审批请求不存在：已被处理、已过期，或进程重启后丢失。`request_id` 是请求的编号。
    #[error("approval request {request_id} was not found")]
    NotFound {
        /// 请求的编号。
        request_id: String,
    },

    /// 审批请求在此期间被别的调用方处理过；调用方重新观察一次再决定动作，不要原样重试。
    #[error("the approval request changed concurrently")]
    Conflict,

    /// 答复本身不合法（例如请求已过期、选择与卡片不匹配）。`detail` 是具体原因。
    #[error("invalid approval reply: {detail}")]
    InvalidInput {
        /// 答复不合法的具体原因。
        detail: String,
    },
}

/// 把一次答复转交给审批服务的端口；由宿主把 permission-approval 适配到它。
///
/// 实现方只做转发：收到什么选择就转交什么选择，不替调用方补默认值，也不根据历史答复推断
/// “总是批准”。方法带 `request_id` 与 [`ApprovalChoice`]，因此一次调用对应一次明确答复。
///
/// 对象安全：方法不带泛型，`Self` 不出现在签名里，因此可以放进
/// `Arc<dyn ApprovalReplyPort>` 由协同层持有。
pub trait ApprovalReplyPort: Send + Sync {
    /// 把 `choice` 作为对 `request_id` 的答复转交给审批服务。
    ///
    /// # 错误
    ///
    /// - [`ApprovalReplyError::Unavailable`]：宿主没有审批服务。
    /// - [`ApprovalReplyError::NotFound`]：请求不存在或已过期。
    /// - [`ApprovalReplyError::Conflict`]：请求已被别处处理。
    /// - [`ApprovalReplyError::InvalidInput`]：答复本身不合法。
    fn reply(&self, request_id: &str, choice: ApprovalChoice) -> Result<(), ApprovalReplyError>;
}

/// 默认实现：审批服务缺席时一律拒绝。
///
/// 它让“没有审批服务”的宿主不必构造 `Option<Arc<dyn ApprovalReplyPort>>`：装配直接注入这个
/// 实现，本体就把缺席表达为 [`ApprovalReplyError::Unavailable`]，调用方据此走
/// `ApprovalUnavailable` 的降级路径。
#[derive(Clone, Copy, Debug, Default)]
pub struct UnavailableApprovalReply;

impl ApprovalReplyPort for UnavailableApprovalReply {
    /// 恒定返回 [`ApprovalReplyError::Unavailable`]：本实现没有可转交的审批服务。
    fn reply(&self, _request_id: &str, _choice: ApprovalChoice) -> Result<(), ApprovalReplyError> {
        Err(ApprovalReplyError::Unavailable)
    }
}
