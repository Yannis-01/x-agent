#![cfg(feature = "loader")]
use cordis_rs::{
    InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, Service, ServiceLease,
    loader::{EntrySpec, LoadPlanBuilder, PreparedLoad},
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    runtime::Handle,
    sync::{Notify, mpsc},
};

struct Store;
impl Service for Store {
    const NAME: &'static str = "loader-rollback.store";
}
struct Fixture {
    role: &'static str,
    held: Arc<Mutex<Option<ServiceLease<Store>>>>,
    entered: Arc<Notify>,
    cleaned: mpsc::UnboundedSender<&'static str>,
}
impl Plugin for Fixture {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        self.role
    }
    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, scope: PluginRunContext, (): &()) -> Result<(), Infallible> {
        match self.role {
            "consumer" => {
                let held = self.held.clone();
                let cleaned = self.cleaned.clone();
                scope
                    .defer("dynamic-service-client", move || async move {
                        let released = held.lock().unwrap().take();
                        drop(released);
                        cleaned.send("consumer").unwrap();
                        Ok::<_, Infallible>(())
                    })
                    .unwrap();
            }
            "provider" => {
                let cleaned = self.cleaned.clone();
                scope
                    .defer_sync("provider-closed", move || {
                        cleaned.send("provider").unwrap();
                        Ok::<_, Infallible>(())
                    })
                    .unwrap();
                scope.provide(Arc::new(Store)).unwrap();
            }
            "blocking" => {
                self.entered.notify_one();
                std::future::pending::<()>().await;
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}

async fn cancel_plan(rollback_executor: Handle) {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let retained = context.clone();
    let mut builder = LoadPlanBuilder::new();
    for role in ["consumer", "provider", "blocking"] {
        builder
            .add_entry(builder.root(), EntrySpec::new(role, role))
            .unwrap();
    }
    let plan = builder.build();
    let held = Arc::new(Mutex::new(None));
    let transfer = held.clone();
    let entered = Arc::new(Notify::new());
    let starting = entered.clone();
    let (cleaned, mut receiver) = mpsc::unbounded_channel();
    let load = tokio::spawn(async move {
        plan.execute(&context, rollback_executor, |entry| {
            Ok(PreparedLoad::new(
                PreparedPlugin::prepare(
                    Fixture {
                        role: entry.config(),
                        held: transfer.clone(),
                        entered: starting.clone(),
                        cleaned: cleaned.clone(),
                    },
                    (),
                )
                .unwrap(),
            ))
        })
        .await
    });
    entered.notified().await;
    // A host routing plugin can dynamically hold a provider without declaring
    // a fixed inject dependency. Its cleanup must still be requested in a batch.
    *held.lock().unwrap() = Some(retained.lease::<Store>().unwrap());
    load.abort();
    assert!(load.await.unwrap_err().is_cancelled());
    let completed = tokio::time::timeout(Duration::from_secs(2), async {
        let first = receiver.recv().await.unwrap();
        let second = receiver.recv().await.unwrap();
        while !retained.registry().is_empty() {
            tokio::task::yield_now().await;
        }
        [first, second]
    })
    .await
    .expect("rollback must stop consumer before waiting for provider");
    assert_eq!(completed, ["consumer", "provider"]);
}

#[tokio::test]
async fn cancelled_plan_requests_all_instances_before_waiting_for_a_provider() {
    cancel_plan(Handle::current()).await;
}

#[tokio::test]
async fn rollback_still_stops_plugins_if_its_executor_will_never_poll_the_cleanup_future() {
    let stopped = tokio::task::spawn_blocking(|| {
        let executor = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let handle = executor.handle().clone();
        drop(executor);
        handle
    })
    .await
    .unwrap();
    cancel_plan(stopped).await;
}
