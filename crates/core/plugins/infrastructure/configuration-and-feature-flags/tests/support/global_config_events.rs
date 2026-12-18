//! Exercise the settings plugin's own mapping and listener, replacing only the final transport.
use cordis_plugin_sdk::{Plugin, PluginRunContext, Runtime};
use core_contracts::sse_event::EventAppendError;
use core_domain_events::{EventEnvelope, EventVisibility as EnvelopeVisibility};
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, Notification, EventVisibility, PublicEventMappingRegistrar,
    PublicEventMappingService, PublicEventPublisher,
};
use serde_json::Value;
use std::{convert::Infallible, future::Future, io, pin::Pin, sync::Arc, time::Duration};
use tokio::sync::mpsc;

type Record = (EventDelivery, EventEnvelope<Value>);

#[derive(Clone)]
struct Capture(mpsc::UnboundedSender<Record>);

impl PublicEventMappingRegistrar for Capture {
    fn register(&self, ctx: &PluginRunContext, mappings: Vec<ErasedMapping>) -> io::Result<()> {
        let publisher: Arc<dyn PublicEventPublisher> = Arc::new(self.clone());
        for mapping in mappings {
            mapping.subscribe(ctx, &publisher)?;
        }
        Ok(())
    }
}

impl PublicEventPublisher for Capture {
    fn publish<'a>(
        &'a self,
        _notification: Notification,
        _visibility: EventVisibility,
    ) -> Pin<Box<dyn Future<Output = Result<(), EventAppendError>> + Send + 'a>> {
        // 旧通知投影已退役：映射必须以信封形态发布，走旧口在这里失败而不是被静默接受。
        Box::pin(std::future::ready(Err(EventAppendError::Unavailable)))
    }

    fn publish_envelope<'a>(
        &'a self,
        envelope: EventEnvelope<Value>,
        delivery: EventDelivery,
    ) -> Pin<Box<dyn Future<Output = Result<(), EventAppendError>> + Send + 'a>> {
        Box::pin(async move {
            self.0
                .send((delivery, envelope))
                .map_err(|_| EventAppendError::Retired)
        })
    }
}

struct CapturePlugin;

impl Plugin for CapturePlugin {
    type Config = Capture;
    type Input = Capture;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.global-config-notifications"
    }

    fn prepare(&self, input: Capture) -> Result<Capture, Infallible> {
        Ok(input)
    }

    async fn apply(&self, ctx: PluginRunContext, input: &Capture) -> io::Result<()> {
        ctx.provide(Arc::new(PublicEventMappingService(Arc::new(input.clone()))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

pub struct Notifications(mpsc::UnboundedReceiver<Record>);

impl Notifications {
    pub async fn mount(runtime: &Runtime) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        runtime
            .context()
            .plugin(CapturePlugin, Capture(tx))
            .await
            .expect("install notification capture")
            .ready()
            .await
            .expect("notification capture ready");
        Self(rx)
    }

    pub async fn next(&mut self) -> Value {
        let (delivery, event) = tokio::time::timeout(Duration::from_secs(5), self.0.recv())
            .await
            .expect("timed out waiting for global.config.updated")
            .expect("notification publisher retired");
        assert_eq!(delivery, EventDelivery::Global);
        assert_eq!(event.r#type, "global.config.updated");
        assert_eq!(event.visibility, EnvelopeVisibility::Public);
        // 进程级事实：信封外层不带会话与工作区，路由交给全局发送范围。
        assert!(event.session_id.is_none());
        assert!(event.workspace.is_none());
        event.properties
    }
}
