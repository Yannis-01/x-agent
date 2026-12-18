//! 公开事件投影契约：领域插件声明映射，传输适配器负责订阅与发布。
//!
//! 映射只描述“某个 Cordis 事件如何投影成公开通知”，不持有 SSE 连接，也不访问
//! 业务存储。事件名、载荷与路由范围由映射给出，传输适配器只按已绑定的作用域发送。

use cordis_rs::{CallbackError, Event, Listener, ListenerOptions, PluginRunContext};
use core_contracts::sse_event::EventAppendError;
use core_domain_events::{EventEnvelope, EventVisibility as EnvelopeVisibility};
use std::{
    future::Future,
    marker::PhantomData,
    panic::{AssertUnwindSafe, catch_unwind},
    pin::Pin,
    sync::Arc,
};

use crate::event_scopes::EventScopeBinding;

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

/// 公开通知的发送范围。
pub enum NotificationScope {
    /// 进程级事实。
    Process,
    /// 已由业务方建立的作用域绑定。
    Binding(EventScopeBinding),
    /// 会话级事实，按会话标识路由。
    Session { session_id: String },
    /// 工作区级事实：发给这个工作区下当前已绑定的每个会话，各带自己的会话标识。
    /// 没有任何会话时不发。
    Workspace { workspace: String },
}

/// 一条待发布的公开通知。
pub struct Notification {
    pub event_type: &'static str,
    pub scope: NotificationScope,
    pub parent_session_id: Option<String>,
    pub payload: serde_json::Value,
}

/// 传输适配器提供的发布口：把通知写入已绑定的作用域。
pub trait PublicEventPublisher: Send + Sync + 'static {
    fn publish<'a>(
        &'a self,
        notification: Notification,
        visibility: EventVisibility,
    ) -> Pin<Box<dyn Future<Output = Result<(), EventAppendError>> + Send + 'a>>;

    /// 注册器形态的发布口：统一信封连同登记的发送范围原样交给适配器。
    ///
    /// 默认实现返回不可用：尚未实现信封路径的发布器（如各插件的测试桩）保持原行为。
    fn publish_envelope<'a>(
        &'a self,
        envelope: EventEnvelope<serde_json::Value>,
        delivery: EventDelivery,
    ) -> Pin<Box<dyn Future<Output = Result<(), EventAppendError>> + Send + 'a>> {
        let _ = (envelope, delivery);
        Box::pin(std::future::ready(Err(EventAppendError::Unavailable)))
    }
}

type Projection<E> = Arc<dyn Fn(&<E as Event>::Args) -> Vec<Notification> + Send + Sync>;

/// 映射的形态：旧的通知投影，或注册器形态的信封直通。
enum MappingForm<E: Event<Output = ()>> {
    /// 旧形态：闭包把领域事件投影成一批通知。
    Notifications(Projection<E>),
    /// 注册器形态：登记时已装好的订阅闭包（信封原样发布）。
    Envelope(Subscribe),
}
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

/// 一条 Cordis 事件到公开通知的映射。
pub struct EventMapping<E: Event<Output = ()>> {
    name: &'static str,
    outputs: &'static [&'static str],
    visibility: EventVisibility,
    form: MappingForm<E>,
    event: PhantomData<fn() -> E>,
}

impl<E: Event<Output = ()>> EventMapping<E> {
    pub fn new(
        name: &'static str,
        outputs: &'static [&'static str],
        visibility: EventVisibility,
        project: impl Fn(&E::Args) -> Option<Notification> + Send + Sync + 'static,
    ) -> Self {
        Self::many(name, outputs, visibility, move |args| {
            project(args).into_iter().collect()
        })
    }

    /// 在同一次回调内按顺序发布一批通知，先检查整批的事件名。
    pub fn many(
        name: &'static str,
        outputs: &'static [&'static str],
        visibility: EventVisibility,
        project: impl Fn(&E::Args) -> Vec<Notification> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name,
            outputs,
            visibility,
            form: MappingForm::Notifications(Arc::new(project)),
            event: PhantomData,
        }
    }

    fn subscribe(
        &self,
        context: &PluginRunContext,
        publisher: &Arc<dyn PublicEventPublisher>,
    ) -> Result<(), std::io::Error> {
        match &self.form {
            MappingForm::Envelope(subscribe) => subscribe(context, publisher),
            MappingForm::Notifications(project) => {
                let publisher = publisher.clone();
                let project = project.clone();
                let name = self.name;
                let outputs = self.outputs;
                let visibility = self.visibility;
                context
                    .on(
                        Listener::<E>::observer(move |_, args| {
                            let publisher = publisher.clone();
                            let project = project.clone();
                            async move {
                                let notifications =
                                    match catch_unwind(AssertUnwindSafe(|| project(&args))) {
                                        Ok(batch) => batch,
                                        Err(_) => {
                                            return Err(CallbackError::new(
                                                "public event projection failed",
                                            ))
                                        }
                                    };
                                if notifications
                                    .iter()
                                    .any(|n| !outputs.contains(&n.event_type))
                                {
                                    return Err(CallbackError::new(
                                        "event mapping emitted an undeclared type",
                                    ));
                                }
                                for notification in notifications {
                                    if let Err(error) =
                                        publisher.publish(notification, visibility).await
                                    {
                                        tracing::warn!(adapter = name, "public_event_adapter_failed");
                                        return Err(CallbackError::with_source(error));
                                    }
                                }
                                Ok(())
                            }
                        })
                        .options(ListenerOptions::global()),
                    )
                    .map_err(std::io::Error::other)?;
                Ok(())
            }
        }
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
            name: E::NAME,
            outputs: &[E::NAME],
            visibility: delivery.catalog_visibility(),
            form: MappingForm::Envelope(subscribe),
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
            name: E::NAME,
            outputs: &[E::NAME],
            visibility: delivery.catalog_visibility(),
            form: MappingForm::Envelope(subscribe),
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
