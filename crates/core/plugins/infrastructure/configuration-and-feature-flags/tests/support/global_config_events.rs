//! Exercise the settings plugin's own mapping and listener, replacing only the final transport.
use cordis_plugin_sdk::{Plugin, PluginRunContext, Runtime};
use core_contracts::sse_event::EventAppendError;
use core_runtime_services::public_events::{
    ErasedMapping, EventVisibility, Notification, NotificationScope, PublicEventMappingRegistrar,
    PublicEventMappingService, PublicEventPublisher,
};
use serde_json::Value;
use std::{convert::Infallible, future::Future, io, pin::Pin, sync::Arc, time::Duration};
use tokio::sync::mpsc;

type Record = (EventVisibility, Notification);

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
        notification: Notification,
        visibility: EventVisibility,
    ) -> Pin<Box<dyn Future<Output = Result<(), EventAppendError>> + Send + 'a>> {
        Box::pin(async move {
            self.0
                .send((visibility, notification))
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
        let (visibility, event) = tokio::time::timeout(Duration::from_secs(5), self.0.recv())
            .await
            .expect("timed out waiting for global.config.updated")
            .expect("notification publisher retired");
        assert_eq!(visibility, EventVisibility::Process);
        assert_eq!(event.event_type, "global.config.updated");
        assert!(matches!(event.scope, NotificationScope::Process));
        assert!(event.parent_session_id.is_none());
        event.payload
    }
}
