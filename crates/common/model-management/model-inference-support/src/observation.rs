//! 请求作用域内的协议观测数据。只携带日志需要的标识、计数和时间。

use std::{
    future::Future,
    sync::{Arc, Mutex},
    time::Instant,
};

/// 最近一次请求尝试在协议层记录的观测数据。
#[derive(Clone, Default)]
pub struct WireObservation {
    /// 发给服务端的实际模型 ID。
    pub model: Option<String>,
    /// 请求是否使用流式响应。
    pub streaming: Option<bool>,
    /// 请求中的思考模式开关。未指定时为 `None`。
    pub enable_thinking: Option<bool>,
    /// 首次观测到流式响应内容的时刻，用于计算首 token 延迟。
    pub first_token: Option<Instant>,
    /// 协议层记录的模型停止原因。
    pub stop_reason: Option<&'static str>,
    /// 服务端报告的缓存写入 token 数。
    pub cache_create: Option<u64>,
}

/// 将请求作用域内的协议观测数据汇集到同一份快照。
#[derive(Clone, Default)]
pub struct ObserveWire(Arc<Mutex<WireObservation>>);

tokio::task_local! {
    static MODEL_WIRE: ObserveWire;
}

impl ObserveWire {
    /// 在轮询 `future` 时，将协议层的观测数据写入此记录器。
    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        MODEL_WIRE.scope(self.clone(), future).await
    }

    /// 复制当前请求的观测数据。
    pub fn snapshot(&self) -> WireObservation {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

fn record(update: impl FnOnce(&mut WireObservation)) {
    let _ = MODEL_WIRE.try_with(|wire| {
        update(&mut wire.0.lock().unwrap_or_else(|error| error.into_inner()));
    });
}

/// 记录新一次请求尝试的模型 ID、流式模式和思考开关，并重置上一尝试的观测数据。
pub fn record_model_request(model: &str, streaming: bool, enable_thinking: Option<bool>) {
    record(|wire| {
        *wire = WireObservation {
            model: Some(model.to_owned()),
            streaming: Some(streaming),
            enable_thinking,
            ..Default::default()
        };
    });
}

/// 记录首次观测到流式响应内容的时刻，后续观测保留首次记录。
pub fn record_first_model_token() {
    record(|wire| {
        wire.first_token.get_or_insert_with(Instant::now);
    });
}

/// 记录当前请求在协议层观测到的模型停止原因。
pub fn record_model_stop(reason: &'static str) {
    record(|wire| wire.stop_reason = Some(reason));
}

/// 记录服务端报告的缓存写入 token 数，未报告时传入 `None`。
pub fn record_model_cache_creation(tokens: Option<u64>) {
    record(|wire| wire.cache_create = tokens);
}
