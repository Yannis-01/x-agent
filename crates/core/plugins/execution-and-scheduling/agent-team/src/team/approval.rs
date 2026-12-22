//! 审批桥接层：把宿主侧的审批服务接到团队成员的审批卡片上。
//!
//! # 它做什么，不做什么
//!
//! 本层只做两件事：
//!
//! 1. **解析询问身份**（[`ApprovalBridge::resolve_ask_identity`]）：由成员会话反查它在团队里的
//!    身份，拼成审批卡片要填的 [`AskIdentity`]（`id` 为 `member@team`）。
//! 2. **转交答复**（[`ApprovalBridge::reply_ask`]）：把 leader 的选择原样交给
//!    [`ApprovalReplyPort`]。
//!
//! 它**从不**决定 Allow/Deny：本层没有"这个请求该不该批准"的判断，也不比较权限模式、历史答复
//! 或成员角色。选择由调用方（leader）给出，批准语义由审批服务落地；桥接层只回答"是谁在问"与
//! "把答复送到哪里"。
//!
//! 它同样**不做校验**：`request_id` 是否属于这个成员、选择是否与卡片匹配、请求是否过期，都由
//! 审批服务判断。本层把 [`ApprovalReplyError::InvalidInput`] 也压成一条固定的内部失败，正是为了
//! 不在这里复制一份校验规则——桥接层与审批服务对"什么算合法答复"只能有一个答案。
//!
//! # 身份不匹配即"没有身份"
//!
//! 反查得到的成员的 `member_agent_id` 必须等于调用方给出的 `agent_id`，否则按
//! [`AgentTeamError::AgentNotFound`] 拒绝：不匹配意味着调用方对"谁在问"说了谎（或拿着
//! 过期的卡片），此时给出一个身份比说"我不知道"更危险。没有 membership 指针的会话同样按
//! `AgentNotFound` 处理——它不属于任何团队，也就没有可填充的审批身份。
//!
//! # 错误文案
//!
//! 审批侧的失败压成固定句子（[`ApprovalReplyError::NotFound`] 的 `request_id` 与
//! [`ApprovalReplyError::InvalidInput`] 的 `detail` 都不转发）：错误对象会进入工具载荷与日志，
//! 而上游自由文本可能带上本机路径或请求内容。日志同样只记稳定错误码。

use std::sync::Arc;

use agent_team_contracts::AgentTeamError;
use agent_team_contracts::approval::{ApprovalChoice, ApprovalReplyError, ApprovalReplyPort};
use core_contracts::{AgentId, SessionId};
use subagent_contracts::BoxFuture;

use super::identity::IdentityResolver;

/// 审批请求不存在时的固定说明：不转发 `request_id`（原因见模块文档）。
const REPLY_NOT_FOUND: &str = "the approval request was not found";
/// 审批请求被并发处理时的固定说明。
const REPLY_CONFLICT: &str = "the approval request changed concurrently";
/// 审批服务拒收答复时的固定说明；桥接层不复制审批侧的校验规则。
const REPLY_REJECTED: &str = "the approval reply was rejected";
/// 审批侧未来新增失败变体时的兜底说明（`ApprovalReplyError` 是 `#[non_exhaustive]`）。
const REPLY_FAILED: &str = "the approval reply failed";

/// 询问发起时的成员身份，用于填充 `PendingPermission.agent_id/agent_name/agent_color`。
///
/// 三个字段逐项对应审批卡片的展示：`id` 是团队内唯一的 `member@team`，`name` 是成员名，`color`
/// 是分配到的识别色（`None` 表示尚未分配）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AskIdentity {
    /// 审批卡片上的身份标识，形如 `member@team`。
    pub id: String,
    /// 成员名。
    pub name: String,
    /// 成员的识别色；`None` 表示尚未分配。
    pub color: Option<String>,
}

/// 审批桥接端口：解析询问身份、转交答复。
///
/// 两个方法都返回 [`BoxFuture`]，因此实现可以放进 `Arc<dyn ApprovalBridge>`；端口不缓存身份，
/// 每次询问都重新反查——成员可能已经被移出团队。
///
/// 端口不提供"批准/拒绝"的语义：它只把选择转交出去（见模块文档）。
pub trait ApprovalBridge: Send + Sync {
    /// 由 (成员会话, 成员 agent 标识) 解析审批卡片身份，`id` 为 `member@team`。
    ///
    /// # 错误
    ///
    /// - 会话没有 membership 指针（不属于任何团队）：[`AgentTeamError::AgentNotFound`]。
    /// - 反查得到的成员标识与 `agent_id` 不一致：[`AgentTeamError::AgentNotFound`]。
    /// - 身份层自身的失败（指针读不出来、档案读不出来）按身份层的错误返回。
    fn resolve_ask_identity<'a>(
        &'a self,
        session_id: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<AskIdentity, AgentTeamError>>;

    /// 把 leader 的答复转交给审批服务。
    ///
    /// 只做一次转交：调用一次 `reply`，不重试、不补默认值、不根据历史答复改写选择。
    ///
    /// # 错误
    ///
    /// - 审批服务缺席：[`AgentTeamError::ApprovalUnavailable`]。
    /// - 请求不存在、请求被并发处理、答复被拒收：`Internal` 与固定说明（见模块文档）。
    fn reply_ask<'a>(
        &'a self,
        request_id: &'a str,
        choice: ApprovalChoice,
    ) -> BoxFuture<'a, Result<(), AgentTeamError>>;
}

/// 审批桥接层的实现：一份身份层加一份审批答复端口。
///
/// 句柄可克隆（内部只有两个 `Arc`）：装配可以把它交给审批卡片渲染与答复两条路径，而不必让某
/// 一方持有唯一所有权。
#[derive(Clone)]
pub struct ApprovalBridgeLayer {
    /// 身份层：由成员会话反查团队身份。
    identity: Arc<dyn IdentityResolver>,
    /// 审批答复端口：把选择转交给宿主里的审批服务。
    reply: Arc<dyn ApprovalReplyPort>,
}

impl ApprovalBridgeLayer {
    /// 用身份层与审批答复端口构造桥接层。
    ///
    /// 宿主没有审批服务时注入
    /// [`UnavailableApprovalReply`](agent_team_contracts::UnavailableApprovalReply)：
    /// 一切答复按 `ApprovalUnavailable` 拒绝，装配方不必写可选分支。
    pub fn new(identity: Arc<dyn IdentityResolver>, reply: Arc<dyn ApprovalReplyPort>) -> Self {
        Self { identity, reply }
    }
}

impl ApprovalBridge for ApprovalBridgeLayer {
    /// 见 [`ApprovalBridge::resolve_ask_identity`]：身份层反查 + 标识交叉校验。
    fn resolve_ask_identity<'a>(
        &'a self,
        session_id: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<AskIdentity, AgentTeamError>> {
        Box::pin(async move {
            let Some(identity) = self.identity.resolve(session_id).await? else {
                return Err(agent_not_found(agent_id));
            };
            // 标识不匹配意味着调用方对"谁在问"说了谎：拒绝给出身份，而不是拿反查结果顶替。
            if identity.member_agent_id.as_str() != agent_id.as_str() {
                return Err(agent_not_found(agent_id));
            }
            Ok(AskIdentity {
                id: format!("{}@{}", identity.member_name, identity.team_name),
                name: identity.member_name,
                color: identity.color,
            })
        })
    }

    /// 见 [`ApprovalBridge::reply_ask`]：一次调用一次转交，失败按固定句子映射。
    fn reply_ask<'a>(
        &'a self,
        request_id: &'a str,
        choice: ApprovalChoice,
    ) -> BoxFuture<'a, Result<(), AgentTeamError>> {
        Box::pin(async move {
            match self.reply.reply(request_id, choice) {
                Ok(()) => Ok(()),
                Err(error) => {
                    let mapped = reply_error(error);
                    if matches!(mapped, AgentTeamError::ApprovalUnavailable) {
                        // 宿主没有审批插件是已记录的降级，不是故障：INFO 足够，WARN 会把它
                        // 伪装成本次答复出了问题。
                        agent_telemetry::event!(
                            Info,
                            "the approval reply was not forwarded because the approval service is unavailable",
                        );
                        tracing::info!(
                            target: crate::LOG_TARGET,
                            code = mapped.code(),
                            "the approval reply was not forwarded because the approval service is unavailable"
                        );
                    } else {
                        agent_telemetry::event!(
                            Warn,
                            "the approval reply could not be forwarded to the approval service",
                        );
                        tracing::warn!(
                            target: crate::LOG_TARGET,
                            code = mapped.code(),
                            "the approval reply could not be forwarded to the approval service"
                        );
                    }
                    Err(mapped)
                }
            }
        })
    }
}

/// 标识不可确证时的固定错误：没有指针与标识不匹配共用同一个变体与同一个标识值。
fn agent_not_found(agent_id: &AgentId) -> AgentTeamError {
    AgentTeamError::AgentNotFound {
        agent_id: agent_id.as_str().to_owned(),
    }
}

/// 把审批侧的失败压成协同层的结构化错误。
///
/// `NotFound` 与 `InvalidInput` 都**不**转发载荷（请求编号与上游原因可能含路径或内容）；
/// `Unavailable` 保留为专门的变体，调用方据此走"审批服务缺席"的降级路径。未知变体（审批服务
/// 后续可能补充）落到固定的内部失败，不猜一个更具体的语义。
fn reply_error(error: ApprovalReplyError) -> AgentTeamError {
    match error {
        ApprovalReplyError::Unavailable => AgentTeamError::ApprovalUnavailable,
        ApprovalReplyError::NotFound { .. } => AgentTeamError::Internal {
            detail: REPLY_NOT_FOUND.to_owned(),
        },
        ApprovalReplyError::Conflict => AgentTeamError::Internal {
            detail: REPLY_CONFLICT.to_owned(),
        },
        ApprovalReplyError::InvalidInput { .. } => AgentTeamError::Internal {
            detail: REPLY_REJECTED.to_owned(),
        },
        _ => AgentTeamError::Internal {
            detail: REPLY_FAILED.to_owned(),
        },
    }
}

#[cfg(test)]
#[path = "../../tests/unit/team/approval/tests.rs"]
mod tests;
