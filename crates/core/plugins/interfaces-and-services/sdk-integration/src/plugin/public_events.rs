//! 宿主传入领域投影；适配器只取已绑定的作用域，SSE 组件不接触业务类型。

use cordis_plugin_sdk::{
    CallbackError, Event, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service,
};
use core_contracts::sse_event::{EventAppendError, EventAppendInput};
use core_runtime_services::event_scopes::{EventScopeRegistry, EventScopesService};
use std::{
    convert::Infallible,
    marker::PhantomData,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

pub enum NotificationScope {
    Session { session_id: String },
}

pub struct Notification {
    pub event_type: &'static str,
    pub scope: NotificationScope,
    pub parent_session_id: Option<String>,
    pub payload: serde_json::Value,
}

type Projection<E> = Arc<dyn Fn(&<E as Event>::Args) -> Option<Notification> + Send + Sync>;

pub struct EventMapping<E: Event<Output = ()>> {
    name: &'static str,
    project: Projection<E>,
    event: PhantomData<fn() -> E>,
}

impl<E: Event<Output = ()>> EventMapping<E> {
    pub fn new(
        name: &'static str,
        project: impl Fn(&E::Args) -> Option<Notification> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name,
            project: Arc::new(project),
            event: PhantomData,
        }
    }

    fn register(
        &self,
        context: &PluginRunContext,
        publisher: &Arc<Publisher>,
    ) -> Result<(), std::io::Error> {
        let publisher = publisher.clone();
        let project = self.project.clone();
        let name = self.name;
        context
            .on(Listener::<E>::observer(move |_, args| {
                let publisher = publisher.clone();
                let project = project.clone();
                async move {
                    let notification = match catch_unwind(AssertUnwindSafe(|| project(&args))) {
                        Ok(Some(notification)) => notification,
                        Ok(None) => return Ok(()),
                        Err(_) => return Err(CallbackError::new("public event projection failed")),
                    };
                    let result = publisher.publish(notification).await;
                    if result.is_err() {
                        tracing::warn!(adapter = name, "public_event_adapter_failed");
                    }
                    result.map_err(CallbackError::with_source)
                }
            })
            .options(ListenerOptions::global()))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct ErasedMapping {
    register:
        Arc<dyn Fn(&PluginRunContext, &Arc<Publisher>) -> Result<(), std::io::Error> + Send + Sync>,
}

impl<E: Event<Output = ()>> From<EventMapping<E>> for ErasedMapping {
    fn from(mapping: EventMapping<E>) -> Self {
        Self {
            register: Arc::new(move |context, publisher| mapping.register(context, publisher)),
        }
    }
}

struct Publisher {
    scopes: Arc<dyn EventScopeRegistry>,
    identity: String,
    sequence: AtomicU64,
}

impl Publisher {
    async fn publish(&self, notification: Notification) -> Result<(), EventAppendError> {
        // 这里只取业务方已经建立的绑定，缺失时拒绝，避免 SSE 反查会话存储或猜测目录。
        let binding = match &notification.scope {
            NotificationScope::Session { session_id } => self
                .scopes
                .session(session_id)
                .ok_or(EventAppendError::InvalidContext)?,
        };
        let sequence = self
            .sequence
            .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_add(1)
            })
            .map_err(|_| EventAppendError::SequenceExhausted)?;
        // 适配器负责公开投影和选定发送口；SSE 接收端只处理绑定携带的来源。
        binding
            .publish_input(
                format!("{}:{sequence}", self.identity),
                time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
                EventAppendInput {
                    event_type: notification.event_type.into(),
                    session_id: binding.origin().session.clone(),
                    parent_session_id: notification.parent_session_id,
                    payload: notification.payload,
                },
            )
            .await
            .map(|_| ())
    }
}

pub struct PublicEventAdapters;
impl Service for PublicEventAdapters {
    const NAME: &'static str = "codeagent.public-event-adapters";
}

// 宿主只提供领域投影函数，Service 的发布与撤销归接入插件的 Cordis 生命周期。
pub struct RuntimePublicEventsPlugin;

impl Plugin for RuntimePublicEventsPlugin {
    type Config = core_runtime_services::runtime_public_events::RuntimePublicEvents;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;
    fn name(&self) -> &str {
        "codeagent.runtime-public-events"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), std::io::Error> {
        context
            .provide(Arc::new(
                core_runtime_services::runtime_public_events::RuntimePublicEvents {
                    project: input.project,
                },
            ))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}

pub struct PublicEventAdaptersPlugin;
impl Plugin for PublicEventAdaptersPlugin {
    type Config = Vec<ErasedMapping>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;
    fn name(&self) -> &str {
        PublicEventAdapters::NAME
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<EventScopesService>()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        mappings: &Self::Input,
    ) -> Result<(), std::io::Error> {
        let scopes = context
            .get::<EventScopesService>()
            .map_err(std::io::Error::other)?
            .call(|service, _| service.0.clone())
            .map_err(std::io::Error::other)?;
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(std::io::Error::other)?;
        let publisher = Arc::new(Publisher {
            scopes,
            identity: format!("{:032x}", u128::from_le_bytes(nonce)),
            sequence: AtomicU64::new(0),
        });
        for mapping in mappings {
            (mapping.register)(&context, &publisher)?;
        }
        context
            .provide(Arc::new(PublicEventAdapters))
            .map(|_| ())
            .map_err(std::io::Error::other)
    }
}
