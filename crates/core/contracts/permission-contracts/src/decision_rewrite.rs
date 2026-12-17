//! 权限结论改写事件：其他插件在权限插件得出原始结论后，基于它生成新的结论。
//!
//! 事件是 waterfall：每个监听器拿到上游给出的结论（第一个监听器拿到权限插件的原始结论），
//! 返回改写后的结论；没有监听器或监听器原样返回时，结论保持不变。
use cordis_plugin_sdk::Event;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 改写请求里的调用资料：与权限插件内部使用的 `FrozenToolCall` 字段一致，只保留改写需要的部分。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionRewriteCall {
    /// 发起调用的主体。
    pub subject: String,
    /// 调用所属的工作区。
    pub workspace: Option<String>,
    /// 调用所属的会话。
    pub session: String,
    /// 调用所属的运行；不在运行内发起时为空。
    pub run: Option<String>,
    /// 调用所属的 Turn；事件里没有时为空。
    pub turn_id: String,
    /// 工具调用 ID。
    pub tool_use_id: String,
    /// 工具名。
    pub tool_name: String,
    /// 工具定义版本；来源没有提供时为 `unknown`。
    pub tool_version: String,
    /// 工具入参。
    pub input: Value,
}

/// 三态权限结论，字段与权限插件内部的 `PermissionDecision` 一致。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionRewriteValue {
    /// 允许执行。
    Allow {
        /// 解释。
        reasons: Vec<String>,
    },
    /// 拒绝执行。
    Deny {
        /// 解释。
        reasons: Vec<String>,
        /// 稳定的拒绝分类码。
        code: Option<String>,
    },
    /// 需要用户确认。
    Ask {
        /// 确认标题。
        title: String,
        /// 确认消息。
        message: String,
        /// 结构化展示数据。
        details: Value,
        /// 业务原因。
        reasons: Vec<String>,
    },
}

/// `permission.evaluate.decision` 的参数：本次调用资料和当前结论。
///
/// `call` 只读，监听器不能借改写结论替换成另一次调用；`decision` 是上游当前给出的结论。
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionDecisionRewriteRequest {
    call: DecisionRewriteCall,
    decision: DecisionRewriteValue,
}

impl PermissionDecisionRewriteRequest {
    /// 用调用资料和当前结论构造请求。
    pub fn new(call: DecisionRewriteCall, decision: DecisionRewriteValue) -> Self {
        Self { call, decision }
    }

    /// 本次调用资料。
    pub fn call(&self) -> &DecisionRewriteCall {
        &self.call
    }

    /// 上游当前给出的结论；第一个监听器看到的是权限插件的原始结论。
    pub fn decision(&self) -> &DecisionRewriteValue {
        &self.decision
    }
}

/// `permission.evaluate.decision`：基于原始权限结论生成新结论的 waterfall 事件。
pub struct PermissionDecisionRewriteEvent;

impl Event for PermissionDecisionRewriteEvent {
    const NAME: &'static str = "permission.evaluate.decision";
    type Args = PermissionDecisionRewriteRequest;
    type Output = DecisionRewriteValue;
}
