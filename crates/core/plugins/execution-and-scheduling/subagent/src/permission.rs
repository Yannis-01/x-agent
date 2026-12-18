//! 无人值守子代理的权限结论改写：把后台与 fork 运行里的 `Ask` 改成拒绝。
//!
//! # 为什么在这插件里
//!
//! "这个会话里的子代理能不能等到审批答复"是派发形态的事实：同步形态在父回合里阻塞等待，后台与
//! 两种 fork 在 `execute` 返回之后继续跑（[`SubagentForm::is_detached`]）。权限插件只看见一次调用
//! 和它的会话，不知道会话背后的形态；把策略放在派发方，权限插件的规则与模式因此不需要认识子代理。
//!
//! # 判定
//!
//! 监听 `permission.evaluate.decision`（waterfall），先让下游给出最终结论，再只看一种情况：结论是
//! [`DecisionRewriteValue::Ask`]，且在途运行表说这个会话无人值守
//! （[`SubagentProgress::denies_asks`]）。此时把结论改成 [`DecisionRewriteValue::Deny`]，保留原 ask
//! 的原因并追加一句固定说明，`code` 取 [`DENIAL_CODE`]。
//!
//! - `Allow` / `Deny` 一律原样返回：别的受信插件明确允许或拒绝的结论不被覆盖。
//! - 没登记在表里的会话（主会话、团队成员、已经收场的运行）返回 `Ask` 不变。
//! - 定义声明了 `permissionMode: bubble` 的运行在表里记为"照常询问"，因此同样不改写。
//!
//! # 为什么 prepend
//!
//! [`Listener::around`] 的 `next.run` 返回下游（含其他监听器）的结论；用
//! [`ListenerOptions::prepend`] 让本监听位于同优先级链的最外层，"最终仍是询问"因此包含了别人的
//! 改写结果，且本插件给出的拒绝不会被内层监听覆盖。
//!
//! # 失败关闭
//!
//! 登记监听失败让装配失败，而不是降级成"没有策略"：策略缺席时后台子代理可能永久停在一条无人
//! 答复的审批上。表查询只加一次锁、没有 I/O；读不到条目按"没有子代理在等"处理。
//!
//! # 拒绝码
//!
//! [`DENIAL_CODE`] 是本插件写进 `DecisionRewriteValue::Deny.code` 的稳定类别，会贯通到
//! `ToolOutcome::Denied.code` 与事件载荷；它不是权限插件 `denial_code` 列表里的码——那组码描述
//! 权限插件自己按来源写出的拒绝，这一条来自改写方。取值登记在 `docs/permission-framework.md`。
//!
//! [`SubagentForm::is_detached`]: subagent_contracts::subagent::SubagentForm::is_detached

use std::io;
use std::sync::Arc;

use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use core_contracts::SessionId;
use permission_contracts::{
    DecisionRewriteValue, PermissionDecisionRewriteEvent, PermissionDecisionRewriteRequest,
};

use crate::subagent::execution::task::progress::SubagentProgress;

/// 无人值守子代理拒绝的稳定分类码。
pub(crate) const DENIAL_CODE: &str = "subagent_unattended_denied";

/// 追加到原 ask 原因之后的一句固定说明：模型据此知道为什么被拒。
pub(crate) const DENIED_REASON: &str = "a detached subagent cannot ask for approval";

/// 一次运行里的 `Ask` 结论怎么处理。
///
/// 记录在 [`SubagentProgress`] 的在途运行表里：`Deny` 表示运行脱离父回合、没有实时答复方，权限
/// 改写把它改成拒绝；`Ask` 表示照常询问（同步形态，或定义声明了 `permissionMode: bubble`）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AskPolicy {
    /// 照常发起询问。
    Ask,
    /// 没有答复方：把最终结论里的 `Ask` 改写成拒绝。
    Deny,
}

/// 把权限结论改写监听挂到本次代次上。
///
/// # 错误
///
/// 监听登记失败返回 [`io::Error`]；装配方按失败关闭处理，不让一个没有策略的代次上线。
pub(crate) fn register(
    context: &PluginRunContext,
    progress: Arc<SubagentProgress>,
) -> Result<(), io::Error> {
    context
        .on::<PermissionDecisionRewriteEvent>(
            Listener::around(move |_, request: PermissionDecisionRewriteRequest, next| {
                let progress = Arc::clone(&progress);
                Box::pin(async move {
                    // 会话标识先取出来：请求要交给下游，交出去之后就不能再读它。
                    let session = SessionId::from(request.call().session.as_str());
                    let downstream = next.run(request).await?;
                    Ok(rewrite(downstream, progress.denies_asks(&session)))
                })
            })
            .options(ListenerOptions::global().prepend()),
        )
        .map(|_| ())
        .map_err(|_| {
            io::Error::other("the permission decision rewrite listener could not be registered")
        })
}

/// 对最终结论做一次改写：只有"无人值守 + 询问"改成拒绝，其余原样返回。
fn rewrite(decision: DecisionRewriteValue, denies_asks: bool) -> DecisionRewriteValue {
    match decision {
        DecisionRewriteValue::Ask { mut reasons, .. } if denies_asks => {
            reasons.push(DENIED_REASON.to_owned());
            DecisionRewriteValue::Deny {
                reasons,
                code: Some(DENIAL_CODE.to_owned()),
            }
        }
        other => other,
    }
}

#[cfg(test)]
#[path = "../tests/unit/permission/tests.rs"]
mod tests;
