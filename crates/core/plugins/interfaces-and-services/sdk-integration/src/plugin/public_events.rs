//! 宿主传入领域投影；适配器只取已绑定的作用域，SSE 组件不接触业务类型。

use cordis_plugin_sdk::{
    CallbackError, Event, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service,
};
use core_contracts::sse_event::{EventAppendError, EventAppendInput};
use core_runtime_services::event_scopes::{
    EventScopeBinding, EventScopeRegistry, EventScopesService,
};
use std::{
    convert::Infallible,
    marker::PhantomData,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use super::sse_event_bus::{EventVisibility, PublicEventCatalog};

pub enum NotificationScope {
    Process,
    Binding(EventScopeBinding),
    Session {
        session_id: String,
    },
    /// 工作区级的事实：发给这个工作区下当前已绑定的每个会话，各带自己的会话标识。
    /// 没有任何会话时不发。
    Workspace {
        workspace: String,
    },
}

pub struct Notification {
    pub event_type: &'static str,
    pub scope: NotificationScope,
    pub parent_session_id: Option<String>,
    pub payload: serde_json::Value,
}

type Projection<E> = Arc<dyn Fn(&<E as Event>::Args) -> Vec<Notification> + Send + Sync>;

pub struct EventMapping<E: Event<Output = ()>> {
    name: &'static str,
    outputs: &'static [&'static str],
    visibility: EventVisibility,
    project: Projection<E>,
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

    /// Emit a header and all its visible parts in order from one domain event.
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
        let outputs = self.outputs;
        let visibility = self.visibility;
        context
            .on(Listener::<E>::observer(move |_, args| {
                let publisher = publisher.clone();
                let project = project.clone();
                async move {
                    let notifications = match catch_unwind(AssertUnwindSafe(|| project(&args))) {
                        Ok(batch) => batch,
                        Err(_) => return Err(CallbackError::new("public event projection failed")),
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
                        if let Err(error) = publisher.publish(notification, visibility).await {
                            tracing::warn!(adapter = name, "public_event_adapter_failed");
                            return Err(CallbackError::with_source(error));
                        }
                    }
                    Ok(())
                }
            })
            .options(ListenerOptions::global()))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct ErasedMapping {
    outputs: &'static [&'static str],
    visibility: EventVisibility,
    register:
        Arc<dyn Fn(&PluginRunContext, &Arc<Publisher>) -> Result<(), std::io::Error> + Send + Sync>,
}

impl<E: Event<Output = ()>> From<EventMapping<E>> for ErasedMapping {
    fn from(mapping: EventMapping<E>) -> Self {
        Self {
            outputs: mapping.outputs,
            visibility: mapping.visibility,
            register: Arc::new(move |context, publisher| mapping.register(context, publisher)),
        }
    }
}

impl ErasedMapping {
    pub fn register_catalog(
        &self,
        catalog: &mut PublicEventCatalog,
    ) -> Result<(), EventAppendError> {
        for event_type in self.outputs {
            catalog.register(*event_type, self.visibility)?;
        }
        Ok(())
    }
}

struct Publisher {
    scopes: Arc<dyn EventScopeRegistry>,
    identity: String,
    sequence: AtomicU64,
}

impl Publisher {
    async fn publish(
        &self,
        notification: Notification,
        visibility: EventVisibility,
    ) -> Result<(), EventAppendError> {
        let process = matches!(notification.scope, NotificationScope::Process);
        if !visibility.allows(!process) {
            return Err(EventAppendError::InvalidContext);
        }
        // 这里只取业务方已经建立的绑定，缺失时拒绝，避免 SSE 反查会话存储或猜测目录。
        let bindings: Vec<EventScopeBinding> = match &notification.scope {
            NotificationScope::Process => vec![self.scopes.process()],
            NotificationScope::Binding(binding) => vec![binding.clone()],
            NotificationScope::Session { session_id } => vec![
                self.scopes
                    .session(session_id)
                    .ok_or(EventAppendError::InvalidContext)?,
            ],
            // 工作区级的事实逐个会话发送；工作区下还没有会话时没有接收方，不发送也不算失败。
            NotificationScope::Workspace { workspace } => self
                .scopes
                .sessions_in_workspace(workspace)
                .iter()
                .filter_map(|session_id| self.scopes.session(session_id))
                .collect(),
        };
        if bindings.is_empty() {
            return Ok(());
        }
        let sequence = self
            .sequence
            .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_add(1)
            })
            .map_err(|_| EventAppendError::SequenceExhausted)?;
        // 适配器负责公开投影和选定发送口；SSE 接收端只处理绑定携带的来源。
        // 同一个事实发给多个会话时共用一个序号，每个会话各得一条。
        let issued_at = time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64;
        for binding in bindings {
            binding
                .publish_input(
                    format!("{}:{sequence}", self.identity),
                    issued_at,
                    EventAppendInput {
                        event_type: notification.event_type.into(),
                        session_id: binding.origin().session.clone(),
                        parent_session_id: notification.parent_session_id.clone(),
                        payload: notification.payload.clone(),
                        envelope: None,
                    },
                )
                .await
                .map(|_| ())?;
        }
        Ok(())
    }
}

pub struct PublicEventAdapters;
impl Service for PublicEventAdapters {
    const NAME: &'static str = "codeagent.public-event-adapters";
}

#[derive(Default)]
pub struct PublicEventAdapterConfig {
    pub mappings: Vec<ErasedMapping>,
    pub runtime: Option<core_runtime_services::runtime_public_events::RuntimePublicEvents>,
}

pub struct PublicEventAdaptersPlugin;
impl Plugin for PublicEventAdaptersPlugin {
    type Config = PublicEventAdapterConfig;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;
    fn name(&self) -> &str {
        PublicEventAdapters::NAME
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }
    fn inject(&self, input: &Self::Input) -> InjectSpec {
        if input.mappings.is_empty() {
            InjectSpec::none()
        } else {
            InjectSpec::none().require::<EventScopesService>()
        }
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), std::io::Error> {
        context
            .provide(Arc::new(super::sdk_event_adapter::output_service(
                context.cancellation(),
            )))
            .map_err(std::io::Error::other)?;
        if let Some(runtime) = &input.runtime {
            context
                .provide(Arc::new(
                    core_runtime_services::runtime_public_events::RuntimePublicEvents {
                        project: runtime.project.clone(),
                    },
                ))
                .map_err(std::io::Error::other)?;
        }
        if !input.mappings.is_empty() {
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
            for mapping in &input.mappings {
                (mapping.register)(&context, &publisher)?;
            }
        }
        context
            .provide(Arc::new(PublicEventAdapters))
            .map(|_| ())
            .map_err(std::io::Error::other)
    }
}
