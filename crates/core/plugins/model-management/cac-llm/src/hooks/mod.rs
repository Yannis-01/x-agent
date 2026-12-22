//! 模型请求的 waterfall 派发。
//!
//! 事件本身由 `cac-llm-contracts` 定义；本模块只负责把模型适配器各阶段的
//! 载荷交给 Cordis 根上下文，并把决策归约成继续、改写或失败。

#![allow(clippy::result_large_err)]

mod request;
mod stream;
mod terminal;

pub(crate) use stream::{chunk_hook_flags, filter_chunk};
pub(crate) use terminal::TerminalOutcome;

use cac_llm_contracts::{MODEL_HOOK_ABORTED, MODEL_HOOK_FAILED, ModelHookError};
use configuration_and_feature_flags_contracts::FeatureFlagSdk;
use cordis_plugin_sdk::{Context, Event, ServiceRef};
use core_contracts::ErrorCategory;
use model_access_contracts::inference::CallFailure;
use std::{
    sync::{Arc, RwLock},
    time::Instant,
};

static INSTALLED: RwLock<Option<Arc<ModelHookBus>>> = RwLock::new(None);

/// 一次插件代次内的模型 hook 入口。
pub(crate) struct ModelHookBus {
    context: Context,
    flags: Option<ServiceRef<FeatureFlagSdk>>,
}

impl ModelHookBus {
    #[cfg(test)]
    pub(crate) fn new(context: Context) -> Self {
        Self {
            context,
            flags: None,
        }
    }

    pub(crate) fn reasoning_models(&self) -> serde_json::Value {
        self.flags
            .as_ref()
            .and_then(|flags| {
                flags
                    .call(|sdk, _| {
                        sdk.get_feature_value(
                            agent_model_inference_support::reasoning_history::FEATURE,
                            serde_json::Value::Null,
                        )
                    })
                    .ok()
            })
            .unwrap_or_default()
    }

    /// 当前事件命名空间里是否有订阅方；没有时保持原载荷，不派发也不重复编码。
    fn has_listeners<E: Event>(&self) -> bool {
        self.context
            .event_listeners()
            .iter()
            .any(|listener| listener.event_name() == E::NAME)
    }
}

/// 安装当前插件代次的 hook 入口，返回的句柄由调用方持有到退役。
pub(crate) fn install(
    context: Context,
    flags: Option<ServiceRef<FeatureFlagSdk>>,
) -> Arc<ModelHookBus> {
    let bus = Arc::new(ModelHookBus { context, flags });
    let mut installed = lock();
    *installed = Some(bus.clone());
    bus
}

/// 退役时清除本代次的入口；已被更新代次替换时保持现状。
pub(crate) fn uninstall(bus: &Arc<ModelHookBus>) {
    let mut installed = lock();
    if installed
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, bus))
    {
        *installed = None;
    }
}

/// 读取当前代次的入口。
pub(crate) fn current() -> Option<Arc<ModelHookBus>> {
    lock().clone()
}

fn lock() -> std::sync::RwLockWriteGuard<'static, Option<Arc<ModelHookBus>>> {
    match INSTALLED.write() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 把订阅方给出的自定义失败映射成调用失败。
pub(crate) fn failure_from_hook(error: &ModelHookError) -> CallFailure {
    let mut failure = CallFailure::from(error.category.unwrap_or(ErrorCategory::Unavailable));
    failure.error_code = Some(
        error
            .code
            .clone()
            .unwrap_or_else(|| MODEL_HOOK_FAILED.to_owned()),
    );
    failure.raw_error = (!error.reason.is_empty()).then(|| error.reason.clone());
    failure.retry_after = error
        .retry_after
        .and_then(|wait| Instant::now().checked_add(wait));
    failure.status_code = error.status_code;
    failure
}

/// 订阅方只要求中止时使用的失败。
pub(crate) fn aborted_failure() -> CallFailure {
    let mut failure = CallFailure::from(ErrorCategory::Cancelled);
    failure.error_code = Some(MODEL_HOOK_ABORTED.to_owned());
    failure.raw_error = Some("model request aborted by hook".to_owned());
    failure
}
