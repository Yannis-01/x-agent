//! 用户轮次提交端口：把一条已展开的输入交给宿主的 Turn 接纳协调。
//!
//! 斜杠命令的 `Submit` 结果不直接调用会话运行时，而是走与手动输入相同的接纳
//! 路径，由宿主完成幂等回放、排队、模型裁决与凭据作用域校验。端口只暴露这一
//! 个操作；接纳协调本身仍由组合根实现。

use cordis_rs::Service;
use std::{future::Future, pin::Pin, sync::Arc};

/// 提交主体：宿主已经鉴别的调用者。
///
/// 接纳协调按数据所有者限制访问：启动器可以提交到任意会话，设备只能提交到
/// 所属用户的会话。设备标识不参与接纳裁决，因此端口只要求所有者。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UserTurnSubject {
    /// 本机启动器，或未配置鉴权的服务。
    Launcher,
    /// 已校验的设备请求；`owner_id` 是设备所属的用户。
    Device { owner_id: String },
}

/// 一次用户轮次提交。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserTurnRequest {
    /// 已鉴别的调用者。
    pub subject: UserTurnSubject,
    /// 提交所属的会话。
    pub session_id: String,
    /// 幂等键；用同一个键重试会返回首次提交的回执，不重复提交 Turn。
    pub idempotency_key: String,
    /// 已经展开、准备作为本轮输入的文本。
    pub input: String,
}

/// 接纳协调对一次提交的回答。
#[derive(Clone, Debug)]
pub enum UserTurnReceipt {
    /// 已接纳；`turn_id` 用于跟进后续结果。
    Accepted {
        /// 接纳层给出的 Turn 标识；旧回执缺少该字段时为空。
        turn_id: Option<String>,
    },
    /// 接纳协调拒绝；`status` 与 `body` 是它已经生成的 HTTP 回答，调用方原样
    /// 返回，以保持错误类别与响应形状。
    Rejected {
        /// HTTP 状态码。
        status: u16,
        /// 接纳层生成的 JSON 错误体。
        body: serde_json::Value,
    },
}

/// 用户轮次提交端口。
///
/// 对象安全：方法不带泛型，`Self` 不出现在参数位置，因此可以放进
/// `Arc<dyn UserTurnSubmission>`，由 [`UserTurnSubmissionService`] 转发。
pub trait UserTurnSubmission: Send + Sync + 'static {
    /// 提交一条用户轮次并返回接纳回执。
    fn submit(
        &self,
        request: UserTurnRequest,
    ) -> Pin<Box<dyn Future<Output = UserTurnReceipt> + Send + '_>>;
}

/// 发布到服务总线上的用户轮次提交端口。
#[derive(Clone)]
pub struct UserTurnSubmissionService(Arc<dyn UserTurnSubmission>);

impl UserTurnSubmissionService {
    /// 用给定的后端创建服务。
    pub fn new(backend: impl UserTurnSubmission) -> Self {
        Self(Arc::new(backend))
    }

    /// 提交一条用户轮次并返回接纳回执。
    pub async fn submit(&self, request: UserTurnRequest) -> UserTurnReceipt {
        self.0.submit(request).await
    }
}

impl Service for UserTurnSubmissionService {
    const NAME: &'static str = "codeagent.turn.submission";
}
