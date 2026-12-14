use crate::control::{ModelHookControl, ModelHookError};
use cordis_rs::Event;
use core_contracts::{CancellationToken, ModelRef};
use model_access_contracts::inference::{AdapterCall, CallPurpose, EncodedRequest, HttpMethod};

/// 模型请求的线格式快照。
///
/// `headers` 是编解码器写出的请求头，不含 `Authorization`、`Accept` 等传输层
/// 受保护头；订阅方追加的受保护头会在构造 HTTP 请求时被拒绝。`body` 是编码后的
/// 请求正文，修改后按原长度重新发送。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelRequestView {
    /// 大写 HTTP 方法，支持 `POST`、`GET`、`DELETE`。
    pub method: String,
    /// 请求路径，不含查询串。
    pub path: String,
    /// 请求查询串。
    pub query: Option<String>,
    /// 请求头，顺序保持编码器输出顺序。
    pub headers: Vec<(String, String)>,
    /// 编码后的请求正文。
    pub body: Vec<u8>,
    /// 是否请求流式响应。
    pub streaming: bool,
}

impl ModelRequestView {
    /// 从编解码器的出站请求生成快照。
    pub fn from_encoded(request: &EncodedRequest) -> Self {
        Self {
            method: method_name(request.method).to_owned(),
            path: request.endpoint.path.clone(),
            query: request.endpoint.query.clone(),
            headers: request.headers.clone(),
            body: request.body.clone(),
            streaming: request.streaming,
        }
    }
}

fn method_name(method: HttpMethod) -> &'static str {
    match method {
        HttpMethod::Post => "POST",
        HttpMethod::Get => "GET",
        HttpMethod::Delete => "DELETE",
        _ => "UNKNOWN",
    }
}

/// 模型请求即将出站前发布的 `pre/model-request` waterfall。
///
/// 终值里的 `request` / `call` 是后续实际发送的请求；`None` 表示沿用原值。
/// 订阅方可以同时改写请求头与正文，也可以只改写结构化 [`AdapterCall`]。
pub struct ModelRequestBeforeEvent;

impl Event for ModelRequestBeforeEvent {
    const NAME: &'static str = "pre/model-request";
    type Args = ModelRequestBeforeArgs;
    type Output = ModelRequestBeforeOutput;
}

/// `pre/model-request` 的入参。
#[derive(Clone)]
pub struct ModelRequestBeforeArgs {
    /// 已解析的模型标识。
    pub model: ModelRef,
    /// 本次调用用途。
    pub purpose: CallPurpose,
    /// 本次逻辑调用的尝试序号，从 1 开始。
    pub attempt: u32,
    /// 已编码的出站请求。
    pub request: ModelRequestView,
    /// 结构化调用载荷；内核兼容路径为 `None`。
    pub call: Option<AdapterCall>,
    /// 本次模型请求的取消令牌，取消即打断当前请求。
    pub cancellation: CancellationToken,
}

/// `pre/model-request` 的决策。
#[derive(Clone, Default)]
pub struct ModelRequestBeforeOutput {
    /// 是否中止请求。
    pub abort: bool,
    /// 以自定义错误结束请求。
    pub error: Option<ModelHookError>,
    /// 改写后的出站请求。
    pub request: Option<ModelRequestView>,
    /// 改写后的结构化调用载荷。
    pub call: Option<AdapterCall>,
}

impl ModelHookControl for ModelRequestBeforeOutput {
    fn abort(&self) -> bool {
        self.abort
    }

    fn error(&self) -> Option<&ModelHookError> {
        self.error.as_ref()
    }
}

/// HTTP 请求发出时发布的 `model-request/started` 通知。
pub struct ModelRequestStartedEvent;

impl Event for ModelRequestStartedEvent {
    const NAME: &'static str = "model-request/started";
    type Args = ModelRequestStartedArgs;
    type Output = ();
}

/// `model-request/started` 的载荷；该事件只通知，不参与决策。
#[derive(Clone, Debug)]
pub struct ModelRequestStartedArgs {
    /// 已解析的模型标识。
    pub model: ModelRef,
    /// 本次逻辑调用的尝试序号，从 1 开始。
    pub attempt: u32,
    /// 实际发出的请求快照。
    pub request: ModelRequestView,
    /// 本次模型请求的取消令牌。
    pub cancellation: CancellationToken,
}

/// 订阅方要求以新请求体重试时发布的 `model-request/retried` 通知。
pub struct ModelRequestRetriedEvent;

impl Event for ModelRequestRetriedEvent {
    const NAME: &'static str = "model-request/retried";
    type Args = ModelRequestRetriedArgs;
    type Output = ();
}

/// `model-request/retried` 的载荷；该事件只通知下一次尝试即将开始。
#[derive(Clone, Debug)]
pub struct ModelRequestRetriedArgs {
    /// 已解析的模型标识。
    pub model: ModelRef,
    /// 即将开始的尝试序号。
    pub attempt: u32,
    /// 本次调用用途。
    pub purpose: CallPurpose,
    /// 即将重试的请求快照。
    pub request: ModelRequestView,
    /// 本次模型请求的取消令牌。
    pub cancellation: CancellationToken,
}
