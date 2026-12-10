//! 请求作用域内的协议观测数据。只携带日志需要的标识、计数和时间。

use std::{
    future::Future,
    sync::{Arc, Mutex},
    time::Instant,
};

#[derive(Clone, Default)]
pub struct WireObservation {
    pub model: Option<String>,
    pub streaming: Option<bool>,
    pub enable_thinking: Option<bool>,
    pub first_token: Option<Instant>,
    pub stop_reason: Option<&'static str>,
    pub cache_create: Option<u64>,
}

#[derive(Clone, Default)]
pub struct ObserveWire(Arc<Mutex<WireObservation>>);

tokio::task_local! {
    static MODEL_WIRE: ObserveWire;
}

impl ObserveWire {
    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        MODEL_WIRE.scope(self.clone(), future).await
    }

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

pub fn record_first_model_token() {
    record(|wire| {
        wire.first_token.get_or_insert_with(Instant::now);
    });
}

pub fn record_model_stop(reason: &'static str) {
    record(|wire| wire.stop_reason = Some(reason));
}

pub fn record_model_cache_creation(tokens: Option<u64>) {
    record(|wire| wire.cache_create = tokens);
}
