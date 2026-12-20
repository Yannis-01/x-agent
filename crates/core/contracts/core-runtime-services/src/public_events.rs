//! 公开事件注册器契约：领域插件声明映射，传输适配器负责订阅与发布。
//!
//! 映射只声明「这个 Cordis 事件要发 SSE、发送范围是什么」，不持有 SSE 连接，
//! 不访问业务存储，也不做载荷投影——登记即声明；信封原样交给发布口，路由由
//! 信封外层推导，对外字段整形在读侧的 conversions 表完成。

use cordis_rs::{CallbackError, Event, Listener, ListenerOptions, PluginRunContext};
use core_contracts::sse_event::EventAppendError;
use core_domain_events::{EventEnvelope, EventVisibility as EnvelopeVisibility};
use std::{future::Future, marker::PhantomData, pin::Pin, sync::Arc};

/// 公开事件的可见范围。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventVisibility {
    /// 只发给工作区（会话）客户端。
    Workspace,
    /// 只发给进程级客户端。
    Process,
    /// 工作区与进程级客户端都可以收到。
    WorkspaceOrProcess,
}

impl EventVisibility {
    pub fn allows(self, workspace: bool) -> bool {
        match self {
            Self::Workspace => workspace,
            Self::Process => !workspace,
            Self::WorkspaceOrProcess => true,
        }
    }
}

/// 注册时声明的发送范围。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventDelivery {
    /// 实例级：只按信封外层路由（会话或工作区）。
    Instance,
    /// 全局发：全局客户端收一份，每个实例（工作区）客户端也各收一份。
    Global,
}

impl EventDelivery {
    /// 按发送范围推导目录可见性：全局发对工作区与进程级客户端都可见。
    fn catalog_visibility(self) -> EventVisibility {
        match self {
            Self::Instance => EventVisibility::Workspace,
            Self::Global => EventVisibility::WorkspaceOrProcess,
        }
    }
}

/// 传输适配器提供的发布口：统一信封连同登记的发送范围写入已绑定的作用域。
///
/// 这是第五入口的发布面：注册器映射收到公开信封后原样交给这里，路由完全由
/// 信封外层推导；旧的 Notification 投影路径已随旧闭包迁移删除。
pub trait PublicEventPublisher: Send + Sync + 'static {
    fn publish_envelope<'a>(
        &'a self,
        envelope: EventEnvelope<serde_json::Value>,
        delivery: EventDelivery,
    ) -> Pin<Box<dyn Future<Output = Result<(), EventAppendError>> + Send + 'a>>;
}

/// 登记时已装好的订阅闭包（信封原样发布）。
type Subscribe = Arc<
    dyn Fn(&PluginRunContext, &Arc<dyn PublicEventPublisher>) -> std::io::Result<()> + Send + Sync,
>;

/// 已擦除事件类型的映射，供适配器在运行时登记。
pub struct ErasedMapping {
    outputs: &'static [&'static str],
    visibility: EventVisibility,
    subscribe: Subscribe,
}

impl ErasedMapping {
    /// 这条映射可能发出的公开事件名。
    pub fn outputs(&self) -> &'static [&'static str] {
        self.outputs
    }

    /// 这条映射发出的公开事件可见范围。
    pub fn visibility(&self) -> EventVisibility {
        self.visibility
    }

    /// 把映射订阅到调用方这一代次的上下文。
    pub fn subscribe(
        &self,
        context: &PluginRunContext,
        publisher: &Arc<dyn PublicEventPublisher>,
    ) -> std::io::Result<()> {
        (self.subscribe)(context, publisher)
    }
}

/// 一条 Cordis 事件到公开事件的注册器映射：登记即声明这个事件要发 SSE。
pub struct EventMapping<E: Event<Output = ()>> {
    outputs: &'static [&'static str],
    visibility: EventVisibility,
    subscribe: Subscribe,
    event: PhantomData<fn() -> E>,
}

impl<E: Event<Output = ()>> EventMapping<E> {
    fn subscribe(
        &self,
        context: &PluginRunContext,
        publisher: &Arc<dyn PublicEventPublisher>,
    ) -> Result<(), std::io::Error> {
        (self.subscribe)(context, publisher)
    }
}

impl<E: Event<Args = EventEnvelope<serde_json::Value>, Output = ()>> EventMapping<E> {
    /// 注册器形态：登记即声明这个事件要发 SSE，发送范围一并声明。
    ///
    /// `Args` 必须是统一信封；路由完全由信封外层推导，插件不再提供投影或路由闭包。
    pub fn envelope(delivery: EventDelivery) -> Self {
        let subscribe: Subscribe = Arc::new(move |context: &PluginRunContext,
                                                  publisher: &Arc<dyn PublicEventPublisher>|
              -> std::io::Result<()> {
            let publisher = publisher.clone();
            let name = E::NAME;
            context
                .on(
                    Listener::<E>::observer(move |_, args| {
                        let publisher = publisher.clone();
                        async move {
                            // 对内可见的信封不是公开事件：静默跳过，不报错。
                            if args.visibility != EnvelopeVisibility::Public {
                                return Ok(());
                            }
                            if let Err(error) = publisher.publish_envelope(args, delivery).await {
                                tracing::warn!(adapter = name, "public_event_adapter_failed");
                                return Err(CallbackError::with_source(error));
                            }
                            Ok(())
                        }
                    })
                    .options(ListenerOptions::global()),
                )
                .map_err(std::io::Error::other)?;
            Ok(())
        });
        Self {
            outputs: &[E::NAME],
            visibility: delivery.catalog_visibility(),
            subscribe,
            event: PhantomData,
        }
    }
}

impl<E, P> EventMapping<E>
where
    E: Event<Args = EventEnvelope<P>, Output = ()>,
    P: serde::Serialize + Send + Sync + 'static,
{
    /// 注册器形态（typed 信封）：映射内把载荷擦除为 JSON，外层原样透传。
    ///
    /// 与 [`EventMapping::envelope`] 语义一致：登记即声明，路由由信封外层推导，
    /// 插件不再提供投影或路由闭包。
    pub fn envelope_typed(delivery: EventDelivery) -> Self {
        let subscribe: Subscribe = Arc::new(move |context: &PluginRunContext,
                                                  publisher: &Arc<dyn PublicEventPublisher>|
              -> std::io::Result<()> {
            let publisher = publisher.clone();
            let name = E::NAME;
            context
                .on(
                    Listener::<E>::observer(move |_, args| {
                        let publisher = publisher.clone();
                        async move {
                            // 对内可见的信封不是公开事件：静默跳过，不报错。
                            if args.visibility != EnvelopeVisibility::Public {
                                return Ok(());
                            }
                            // 载荷擦除为 JSON：序列化失败按不可发布处理，静默跳过。
                            let Some(envelope) = erase_envelope(&args) else {
                                tracing::warn!(adapter = name, "envelope_payload_not_serializable");
                                return Ok(());
                            };
                            if let Err(error) = publisher.publish_envelope(envelope, delivery).await
                            {
                                tracing::warn!(adapter = name, "public_event_adapter_failed");
                                return Err(CallbackError::with_source(error));
                            }
                            Ok(())
                        }
                    })
                    .options(ListenerOptions::global()),
                )
                .map_err(std::io::Error::other)?;
            Ok(())
        });
        Self {
            outputs: &[E::NAME],
            visibility: delivery.catalog_visibility(),
            subscribe,
            event: PhantomData,
        }
    }
}

/// typed 信封擦除为通用信封：外层逐项复制，载荷序列化为 JSON。
fn erase_envelope<P: serde::Serialize>(
    envelope: &EventEnvelope<P>,
) -> Option<EventEnvelope<serde_json::Value>> {
    let properties = serde_json::to_value(&envelope.properties).ok()?;
    let mut erased = EventEnvelope::new(
        envelope.uuid.clone(),
        envelope.r#type.clone(),
        envelope.timestamp.clone(),
        properties,
    );
    erased.visibility = envelope.visibility;
    erased.source = envelope.source.clone();
    erased.session_id = envelope.session_id.clone();
    erased.workspace = envelope.workspace.clone();
    erased.meta = envelope.meta.clone();
    erased.version = envelope.version.clone();
    Some(erased)
}

impl<E: Event<Output = ()>> From<EventMapping<E>> for ErasedMapping {
    fn from(mapping: EventMapping<E>) -> Self {
        Self {
            outputs: mapping.outputs,
            visibility: mapping.visibility,
            subscribe: Arc::new(move |context, publisher| mapping.subscribe(context, publisher)),
        }
    }
}

/// 领域插件用来登记公开事件映射的服务槽。
pub struct PublicEventMappingService(pub Arc<dyn PublicEventMappingRegistrar>);

impl cordis_rs::Service for PublicEventMappingService {
    const NAME: &'static str = "codeagent.public-event-mappings";
}

#[cfg(test)]
#[path = "../tests/unit/public_events.rs"]
mod tests;

impl PublicEventMappingService {
    /// 登记一组映射；映射随调用方上下文退役。
    pub fn register(
        &self,
        context: &PluginRunContext,
        mappings: Vec<ErasedMapping>,
    ) -> std::io::Result<()> {
        self.0.register(context, mappings)
    }
}

/// 传输适配器实现的登记入口。
pub trait PublicEventMappingRegistrar: Send + Sync + 'static {
    fn register(
        &self,
        context: &PluginRunContext,
        mappings: Vec<ErasedMapping>,
    ) -> std::io::Result<()>;
}
