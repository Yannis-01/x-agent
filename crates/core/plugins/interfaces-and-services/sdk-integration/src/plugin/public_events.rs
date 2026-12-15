//! 宿主传入领域投影；适配器只取已绑定的作用域，SSE 组件不接触业务类型。
//!
//! 映射框架的公共类型与登记服务槽在 `core-runtime-services`，这样领域插件只依赖
//! 契约即可声明映射；本模块提供传输适配器，并在挂载时接收组合根尚未迁出的映射。

use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::sse_event::{EventAppendError, EventAppendInput};
use core_runtime_services::event_scopes::{
    EventScopeBinding, EventScopeRegistry, EventScopesService,
};
use std::{
    convert::Infallible,
    future::Future,
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use super::sse_event_bus::SseEventBusService;

pub use core_runtime_services::public_events::{
    ErasedMapping, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingRegistrar, PublicEventMappingService, PublicEventPublisher,
};

struct Publisher {
    scopes: Arc<dyn EventScopeRegistry>,
    identity: String,
    sequence: AtomicU64,
}

impl Publisher {
    fn new(scopes: Arc<dyn EventScopeRegistry>) -> Result<Self, std::io::Error> {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(std::io::Error::other)?;
        Ok(Self {
            scopes,
            identity: format!("{:032x}", u128::from_le_bytes(nonce)),
            sequence: AtomicU64::new(0),
        })
    }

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

impl PublicEventPublisher for Publisher {
    fn publish<'a>(
        &'a self,
        notification: Notification,
        visibility: EventVisibility,
    ) -> Pin<Box<dyn Future<Output = Result<(), EventAppendError>> + Send + 'a>> {
        Box::pin(Publisher::publish(self, notification, visibility))
    }
}

/// 领域插件在激活时登记映射的入口；发布口延迟到第一次登记时创建。
///
/// 服务读取走宿主根上下文：插件上下文只能读取自己声明的依赖，而总线与作用域
/// 由宿主在适配器之后挂载，不能写成适配器的必需依赖。
struct MappingRegistrar {
    root: Context,
    publisher: OnceLock<Arc<dyn PublicEventPublisher>>,
}

impl MappingRegistrar {
    fn publisher(&self) -> Result<Arc<dyn PublicEventPublisher>, std::io::Error> {
        if let Some(publisher) = self.publisher.get() {
            return Ok(Arc::clone(publisher));
        }
        let scopes = self
            .root
            .get::<EventScopesService>()
            .map_err(std::io::Error::other)?
            .call(|service, _| service.0.clone())
            .map_err(std::io::Error::other)?;
        let publisher: Arc<dyn PublicEventPublisher> = Arc::new(Publisher::new(scopes)?);
        let _ = self.publisher.set(Arc::clone(&publisher));
        Ok(Arc::clone(
            self.publisher
                .get()
                .expect("publisher was just initialized"),
        ))
    }
}

impl PublicEventMappingRegistrar for MappingRegistrar {
    fn register(
        &self,
        context: &PluginRunContext,
        mappings: Vec<ErasedMapping>,
    ) -> Result<(), std::io::Error> {
        // 总线尚未挂载时跳过登记：领域插件的激活不因传输组件缺席而失败。
        let Ok(bus) = self.root.get::<SseEventBusService>() else {
            return Ok(());
        };
        let bus = bus
            .call(|service, _| service.clone())
            .map_err(std::io::Error::other)?;
        if bus.is_retired() {
            return Ok(());
        }
        let publisher = self.publisher()?;
        for mapping in mappings {
            for event_type in mapping.outputs() {
                bus.register_catalog(*event_type, mapping.visibility())
                    .map_err(std::io::Error::other)?;
            }
            mapping.subscribe(context, &publisher)?;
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
        let registrar = Arc::new(MappingRegistrar {
            root: context.context().root(),
            publisher: OnceLock::new(),
        });
        if !input.mappings.is_empty() {
            let publisher = registrar.publisher()?;
            for mapping in &input.mappings {
                mapping.subscribe(&context, &publisher)?;
            }
        }
        context
            .provide(Arc::new(PublicEventMappingService(registrar)))
            .map_err(std::io::Error::other)?;
        context
            .provide(Arc::new(PublicEventAdapters))
            .map(|_| ())
            .map_err(std::io::Error::other)
    }
}
