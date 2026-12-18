//! Product compatibility construction for the pure execution kernel.
use super::LoopSpawner;
use crate::CommittedFactProjection;
pub use agent_core_kernel::r#loop::{AgentKernel, KernelHandle, run_id_for};
use agent_runtime_contracts::agent_kernel::{
    ContextAssembler, EventSink, ModelPort, PolicyService, RunStore, ToolPort,
};
use std::sync::Arc;

/// 构造 AgentKernel 所需的端口集合。
pub struct KernelPorts {
    /// 必需模型端口。
    pub model: Arc<dyn ModelPort>,
    /// 必需工具端口。
    pub tools: Arc<dyn ToolPort>,
    /// 必需事实存储端口。
    pub store: Arc<dyn RunStore>,
    /// 必需权限端口。
    pub policy: Arc<dyn PolicyService>,
    /// 可选装配器；缺省使用默认装配。
    pub assembler: Option<Arc<dyn ContextAssembler>>,
    /// 可选内部事件接缝；缺省使用内存 EventSink。
    pub events: Option<Arc<dyn EventSink>>,
    /// 可选任务派发接缝；缺省使用独立线程派发。
    pub spawner: Option<Arc<dyn LoopSpawner>>,
    /// v2 Loop 扩展触点；缺省不启用，Cordis 生产装配显式注入。
    pub hooks: Option<Arc<dyn super::LoopHooks>>,
    /// 旧 LoopPayload 的宿主会话与 Agent 上下文。
    pub host_context: Option<super::LoopHostContext>,
    /// Runtime-owned host contexts keyed by Turn; Cordis bootstrap fills them
    /// before starting a Run. They never enter durable model input.
    pub host_contexts: Option<Arc<dyn super::LoopHostContexts>>,
}

impl KernelPorts {
    /// 仅四必需端口；可选接缝使用内核缺省。
    pub fn required(
        model: Arc<dyn ModelPort>,
        tools: Arc<dyn ToolPort>,
        store: Arc<dyn RunStore>,
        policy: Arc<dyn PolicyService>,
    ) -> Self {
        Self {
            model,
            tools,
            store,
            policy,
            assembler: None,
            events: None,
            spawner: None,
            hooks: None,
            host_context: None,
            host_contexts: None,
        }
    }
}

impl From<KernelPorts> for agent_core_kernel::KernelPorts {
    fn from(ports: KernelPorts) -> Self {
        ports.with_projection(None)
    }
}

impl KernelPorts {
    pub(crate) fn with_projection(
        self,
        projection: Option<Arc<dyn CommittedFactProjection>>,
    ) -> agent_core_kernel::KernelPorts {
        let events = self
            .events
            .unwrap_or_else(|| Arc::new(super::MemoryEventSink::new()));
        agent_core_kernel::KernelPorts {
            model: self.model,
            tools: Arc::new(crate::plugin::kernel_adapters::GatedTools::new(
                self.tools,
                self.policy,
            )),
            store: self.store.clone(),
            events: Arc::new(crate::plugin::kernel_adapters::FactEvents::new(
                events, self.store, projection,
            )),
            assembler: self.assembler,
            spawner: self.spawner,
            hooks: Some(Arc::new(crate::plugin::kernel_adapters::HostHooks::new(
                self.hooks,
                self.host_context,
                self.host_contexts,
            ))),
        }
    }
}
