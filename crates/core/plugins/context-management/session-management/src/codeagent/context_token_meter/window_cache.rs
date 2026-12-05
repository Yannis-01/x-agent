//! 模型声明窗口的进程内只读缓存。
//!
//! `ContextTokenMeterApi::get_effective_context_window_size` 是同步接口，而模型窗口查询
//! 必须经过异步的 `LlmRuntimeService`；compact-auto 在轮次起点查到窗口后写入本缓存，
//! 后续同步调用点即可读取权威值。缓存未命中时才回退到按模型族估算。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use cordis_plugin_sdk::Service;
use core_contracts::ModelRef;

#[derive(Clone, Default)]
pub struct ModelWindowCache {
    windows: Arc<Mutex<HashMap<(String, String), u64>>>,
}

impl ModelWindowCache {
    pub fn set(&self, model: &ModelRef, window: u64) {
        if window == 0 {
            return;
        }
        self.windows
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert((model.provider_id.clone(), model.model_id.clone()), window);
    }

    pub fn get(&self, model: &ModelRef) -> Option<u64> {
        self.windows
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&(model.provider_id.clone(), model.model_id.clone()))
            .copied()
    }
}

impl Service for ModelWindowCache {
    const NAME: &'static str = "codeagent.context.model-window-cache";
}
