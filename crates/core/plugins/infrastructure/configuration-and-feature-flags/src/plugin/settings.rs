use crate::settings::{ChangeFuture, ChangeHook, SettingsEngine};
use agent_runtime_activity::{DetachedWritePermit, DetachedWrites};
use cordis_plugin_sdk::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Routing, Service,
};
use core_contracts::settings::*;
use core_services::base::{
    ConfigSchemaRegistry, SettingsBackend, SettingsFuture, SettingsProvider, SettingsWriter,
    settings_events::{ConfigChanged, ReviewSettingsChange, SettingsChange},
};
use std::{convert::Infallible, sync::Arc, time::Duration};

struct CordisHook(ApplyContext);
impl ChangeHook for CordisHook {
    fn review(&self, change: SettingsChange) -> ChangeFuture<'_> {
        Box::pin(async move {
            self.0
                .query::<ReviewSettingsChange>(Routing::Global, change)
                .await
                .map(|code| code.unwrap_or(0))
                .map_err(|e| e.to_string())
        })
    }
}

struct Services {
    engine: Arc<SettingsEngine>,
    active: GenerationCancellation,
    activity: DetachedWrites,
}

impl Services {
    fn admit(&self) -> Result<DetachedWritePermit, SettingsError> {
        if !self.active.is_cancelled()
            && let Some(ticket) = self.activity.admit()
        {
            return Ok(ticket);
        }
        Err(SettingsError::Unavailable(
            "settings plugin has retired".into(),
        ))
    }
    fn run<'a, T, F, Fut>(&'a self, call: F) -> SettingsFuture<'a, T>
    where
        T: Send + 'static,
        F: FnOnce(Arc<SettingsEngine>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T, SettingsError>> + Send + 'static,
    {
        let engine = self.engine.clone();
        Box::pin(async move {
            let permit = self.admit()?;
            tokio::spawn(async move {
                let _permit = permit;
                call(engine).await
            })
            .await
            .map_err(|err| SettingsError::Unavailable(err.to_string()))?
        })
    }
}
impl SettingsBackend for Services {
    fn register_fields(&self, r: Registration) -> Result<(), SettingsError> {
        let _permit = self.admit()?;
        self.engine.register_fields(r)
    }
    fn read_config<'a>(
        &'a self,
        w: &'a WorkspaceHandle,
        s: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        let w = w.clone();
        self.run(move |e| async move { e.read_config(&w, s).await })
    }
    fn write_fields<'a>(
        &'a self,
        w: &'a WorkspaceHandle,
        c: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        let w = w.clone();
        self.run(move |e| async move { e.write_fields(&w, c).await })
    }
    fn write_fields_as<'a>(
        &'a self,
        o: &'a str,
        w: &'a WorkspaceHandle,
        c: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        let (o, w) = (o.to_owned(), w.clone());
        self.run(move |e| async move { e.write_fields_as(&o, &w, c).await })
    }
}

/// Mounted once per Core. Workspace identity is an input to the published services.
#[derive(Default)]
pub struct SettingsPlugin;
impl Plugin for SettingsPlugin {
    type Config = Arc<SettingsEngine>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        SettingsProvider::NAME
    }
    fn prepare(&self, engine: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(engine)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: ApplyContext, engine: &Self::Input) -> Result<(), Self::ApplyError> {
        let services = Arc::new(Services {
            engine: engine.clone(),
            active: ctx.cancellation(),
            activity: DetachedWrites::default(),
        });
        ctx.provide(Arc::new(ConfigSchemaRegistry::new(services.clone())))?;
        ctx.provide(Arc::new(SettingsProvider::new(services.clone())))?;
        ctx.provide(Arc::new(SettingsWriter::new(services.clone())))?;
        let mut notices = engine.subscribe();
        let hook: Arc<dyn ChangeHook> = Arc::new(CordisHook(ctx.clone()));
        engine.set_change_hook(Some(hook.clone()));
        let watcher = engine.clone();
        let lease = engine.watch_lease();
        let stop = ctx.cancellation();
        let watch = tokio::spawn(async move {
            let _lease = lease;
            let mut interval = tokio::time::interval(Duration::from_millis(500));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    _=stop.cancelled()=>break,
                    _=interval.tick()=>{let _=watcher.scan(false).await;}
                }
            }
        });
        let events = ctx.clone();
        let notify = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _=events.cancelled()=>break,
                    Some(change)=notices.recv()=>{let _=events.emit::<ConfigChanged>(Routing::Global,change).await;}
                }
            }
        });
        let retiring_engine = engine.clone();
        let retiring_hook = hook.clone();
        let registered = ctx.effect(move || async move {
            services.activity.close_and_drain().await;
            let _ = watch.await;
            notify.abort();
            let _ = notify.await;
            retiring_engine.remove_change_hook(&retiring_hook);
            Ok::<_, Infallible>(())
        });
        if let Err(closed) = registered {
            engine.remove_change_hook(&hook);
            return Err(closed.into());
        }
        Ok(())
    }
}
