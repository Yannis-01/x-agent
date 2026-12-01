use super::{LogLevel, ObservationFilter, ObservationHub, ObservationKind, ObservationTopic};
use std::{io, sync::Arc, time::Duration};
use tokio::{runtime::Handle, sync::Notify, time::timeout};

const LIMIT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn dispatch_does_not_wait_and_attempts_other_observers_after_failures() {
    let hub = ObservationHub::new(Handle::current());
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let _blocked = hub.subscribe(ObservationFilter::All, {
        let entered = entered.clone();
        let release = release.clone();
        move |_| {
            let (entered, release) = (entered.clone(), release.clone());
            async move {
                entered.notify_one();
                release.notified().await;
                Ok(())
            }
        }
    });
    let _error = hub.subscribe(ObservationFilter::All, |_| async {
        Err(io::Error::other("测试观察者失败").into())
    });
    let recorded = Arc::new(Notify::new());
    let _observing = hub.subscribe(ObservationFilter::Topic(ObservationTopic::Service), {
        let recorded = recorded.clone();
        move |record| {
            let recorded = recorded.clone();
            async move {
                assert!(matches!(
                    record.kind,
                    ObservationKind::ServiceVisibility { visible: true, .. }
                ));
                assert_eq!(record.sequence, 1);
                recorded.notify_one();
                Ok(())
            }
        }
    });

    hub.publish(ObservationKind::ServiceVisibility {
        name: "fixture".into(),
        visible: true,
    });

    timeout(LIMIT, entered.notified()).await.unwrap();
    timeout(LIMIT, recorded.notified()).await.unwrap();
    release.notify_one();
}

#[tokio::test]
async fn filters_log_channels_and_suppresses_recursive_publication() {
    let hub = ObservationHub::new(Handle::current());
    let received = Arc::new(Notify::new());
    let subscription = hub.subscribe(
        ObservationFilter::Log {
            channel: Some("runtime".into()),
            minimum: LogLevel::Warn,
        },
        {
            let hub = hub.clone();
            let received = received.clone();
            move |record| {
                let received = received.clone();
                let hub = hub.clone();
                async move {
                    assert_eq!(record.sequence, 3);
                    assert!(!hub.try_publish(ObservationKind::Log {
                        level: LogLevel::Warn,
                        channel: "runtime".into(),
                        message: "递归消息".into(),
                    }));
                    received.notify_one();
                    Ok(())
                }
            }
        },
    );

    hub.log(LogLevel::Debug, "runtime", "低于过滤级别");
    hub.log(LogLevel::Error, "application", "不同通道");
    hub.log(LogLevel::Warn, "runtime", "生命周期告警");

    timeout(LIMIT, received.notified()).await.unwrap();
    assert!(subscription.unsubscribe());
    assert!(!subscription.unsubscribe());
}

#[test]
fn a_stopped_executor_does_not_make_publication_fail() {
    let executor = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let hub = ObservationHub::new(executor.handle().clone());
    let _observer = hub.subscribe(ObservationFilter::All, |_| async { Ok(()) });
    drop(executor);

    hub.log(LogLevel::Info, "runtime", "执行器已关闭");
}

struct ScopedObserver;

impl crate::Plugin for ScopedObserver {
    type Config = ();
    type Input = ();
    type PrepareError = std::convert::Infallible;
    type ApplyError = crate::GenerationClosed;

    fn name(&self) -> &str {
        "test.scoped-observer"
    }

    fn prepare(&self, _: ()) -> Result<(), Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _: &()) -> crate::InjectSpec {
        crate::InjectSpec::none()
    }

    async fn apply(&self, ctx: crate::PluginRunContext, _: &()) -> Result<(), Self::ApplyError> {
        ctx.observe(super::ObservationFilter::All, |_| async { Ok(()) })?;
        Ok(())
    }
}

#[tokio::test]
async fn plugin_observer_registration_is_cleaned_by_its_generation() {
    let runtime = crate::Runtime::new(tokio::runtime::Handle::current());
    let scope = runtime.observations();
    let plugin = crate::PreparedPlugin::prepare(ScopedObserver, ()).unwrap();
    let fiber = runtime.context().spawn(plugin).await.unwrap();

    assert_eq!(scope.0.subscribers.lock().unwrap().len(), 1);
    fiber.dispose().await.unwrap();
    assert!(scope.0.subscribers.lock().unwrap().is_empty());
}
