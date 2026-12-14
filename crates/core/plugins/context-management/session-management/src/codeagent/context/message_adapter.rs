//! `context` 的消息适配器登记表实现。
//!
//! 契约在 `context-management-contracts::context::message_adapter`；这里只放 Core 侧实现：
//! 按名字登记、同名覆盖，并在请求转换点后按登记顺序求值。插件随代次重启不会叠加副本。

use std::sync::{Arc, Mutex, MutexGuard};

use context_management_contracts::context::QuerySource;
use context_management_contracts::context::message_adapter::{
    MessageAdapter, MessageAdapterRegistration,
};
use context_management_contracts::session::Message;
use model_access_contracts::inference::AdapterMessage;

/// 以闭包形式登记的适配器：执行器只关心「会话 ID + 请求来源 + 会话消息 + 模型消息」。
pub struct FnMessageAdapter(
    pub  Arc<
        dyn Fn(&core_contracts::SessionId, &QuerySource, &Message, &mut AdapterMessage)
            + Send
            + Sync,
    >,
);

impl MessageAdapter for FnMessageAdapter {
    fn adapt(
        &self,
        session_id: &core_contracts::SessionId,
        query_source: &QuerySource,
        message: &Message,
        adapter: &mut AdapterMessage,
    ) {
        (self.0)(session_id, query_source, message, adapter);
    }
}

/// 消息适配器登记表：按名字登记，同名覆盖；求值顺序就是登记顺序。
#[derive(Default)]
pub struct MessageAdapters {
    adapters: Mutex<Vec<(String, Arc<dyn MessageAdapter>)>>,
}

impl MessageAdapters {
    /// 登记闭包形式的适配器；同名登记替换旧值并保留原位置。
    pub fn register_fn(
        &self,
        name: impl Into<String>,
        adapter: Arc<
            dyn Fn(&core_contracts::SessionId, &QuerySource, &Message, &mut AdapterMessage)
                + Send
                + Sync,
        >,
    ) {
        self.register(name.into(), Arc::new(FnMessageAdapter(adapter)));
    }

    /// 按登记顺序改写一条模型消息。
    ///
    /// 先把当前适配器快照出来再逐个调用，避免适配器内部再登记时持锁自锁。
    pub fn apply(
        &self,
        session_id: &core_contracts::SessionId,
        query_source: &QuerySource,
        message: &Message,
        adapter: &mut AdapterMessage,
    ) {
        let adapters: Vec<Arc<dyn MessageAdapter>> = self
            .adapters()
            .iter()
            .map(|(_, adapter)| Arc::clone(adapter))
            .collect();
        for message_adapter in adapters {
            message_adapter.adapt(session_id, query_source, message, adapter);
        }
    }

    fn adapters(&self) -> MutexGuard<'_, Vec<(String, Arc<dyn MessageAdapter>)>> {
        self.adapters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl MessageAdapterRegistration for MessageAdapters {
    fn register(&self, name: String, adapter: Arc<dyn MessageAdapter>) {
        let mut adapters = self.adapters();
        if let Some(existing) = adapters.iter_mut().find(|(key, _)| *key == name) {
            existing.1 = adapter;
        } else {
            adapters.push((name, adapter));
        }
    }

    fn unregister(&self, name: &str) {
        self.adapters().retain(|(key, _)| key != name);
    }
}
