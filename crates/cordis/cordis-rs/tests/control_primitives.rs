use cordis_rs::{
    sdk::{Effect, FunctionPlugin},
    *,
};
use futures_util::stream;
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

async fn owner(root: &Context, inject: InjectSpec) -> (FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let output = saved.clone();
    let fiber = root
        .plugin(
            FunctionPlugin::new("control owner", move |ctx, _: Arc<()>| {
                *output.lock().unwrap() = Some(ctx);
                async { Ok::<_, Infallible>(()) }
            })
            .inject(inject),
            (),
        )
        .await
        .unwrap();
    let ctx = saved.lock().unwrap().take().unwrap();
    (fiber, ctx)
}
struct Ping;
impl Event for Ping {
    const NAME: &'static str = "control.ping";
    type Args = usize;
    type Output = usize;
}
struct Store(usize);
impl Service for Store {
    const NAME: &'static str = "control.store";
}

struct Computed;
impl cordis_rs::sdk::Property for Computed {
    const NAME: &'static str = "control.computed";
    type Value = usize;
}
#[tokio::test]
async fn computed_properties_bypass_service_read_and_write_controls() {
    use cordis_rs::sdk::{Accessor, PropertyContextExt, ReflectionExt};
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (provider, ctx) = owner(&root, InjectSpec::none()).await;
    let state = Arc::new(AtomicUsize::new(2));
    let read = state.clone();
    let write = state.clone();
    ctx.accessor::<Computed>(
        Accessor::readonly(move |_| Ok(Arc::new(read.load(Ordering::SeqCst)))).with_setter(
            move |_, value| {
                write.store(*value, Ordering::SeqCst);
                Ok(true)
            },
        ),
    )
    .unwrap();
    ctx.on::<InternalGet>(Listener::<InternalGet>::sync(|_, _| {
        panic!("accessor read must bypass internal/get")
    }))
    .unwrap();
    ctx.on::<InternalSet>(Listener::<InternalSet>::sync(|_, _| {
        panic!("accessor write must bypass internal/set")
    }))
    .unwrap();
    let (consumer, caller) = owner(&root, InjectSpec::none()).await;
    assert_eq!(*caller.read_property::<Computed>().unwrap(), 2);
    assert!(caller.write_property::<Computed>(Arc::new(4)).unwrap());
    assert_eq!(*caller.read_property::<Computed>().unwrap(), 4);
    consumer.dispose().await.unwrap();
    provider.dispose().await.unwrap();
}

#[tokio::test]
async fn transparent_service_hook_preserves_structured_lookup_errors() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (provider, ctx) = owner(&root, InjectSpec::none()).await;
    ctx.provide(Arc::new(Store(1))).unwrap();
    ctx.on::<InternalGet>(Listener::<InternalGet>::sync(|_, request| {
        request.next().map_err(Into::into)
    }))
    .unwrap();
    let (consumer, caller) = owner(&root, InjectSpec::none()).await;
    assert!(matches!(
        caller.get::<Store>(),
        Err(ServiceLookupError::Undeclared { name: Store::NAME })
    ));
    consumer.dispose().await.unwrap();
    provider.dispose().await.unwrap();
}

#[tokio::test]
async fn async_wrapper_promotes_sync_listener_and_rejects_escaped_calls() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guard, control) = owner(&root, InjectSpec::none()).await;
    let saved = Arc::new(Mutex::new(None));
    let output = saved.clone();
    control
        .on_any_listen(ListenerOptions::global(), move |request| {
            let output = output.clone();
            Ok(request.wrap_async(move |call| {
                *output.lock().unwrap() = Some(call.clone());
                async move {
                    let value = call.run()?.await?;
                    Ok(value)
                }
            }))
        })
        .unwrap();
    let (fiber, ctx) = owner(&root, InjectSpec::none()).await;
    ctx.on::<Ping>(Listener::sync(|_, n| Ok(n + 1))).unwrap();
    let result = root.bail::<Ping>(4).unwrap();
    assert!(result.is_promise());
    assert_eq!(result.await.unwrap(), Some(5));
    assert!(saved.lock().unwrap().as_ref().unwrap().run().is_err());
    fiber.dispose().await.unwrap();
    guard.dispose().await.unwrap();
}

struct Routed;
impl Event for Routed {
    const NAME: &'static str = "control.routed";
    type Args = usize;
    type Output = usize;
}
#[tokio::test]
async fn registration_hook_can_take_over_by_registering_a_different_event() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guard, control) = owner(&root, InjectSpec::none()).await;
    control
        .on_any_listen(ListenerOptions::global(), move |request| {
            if !request.is_event::<Ping>() {
                return Ok(request);
            }
            let disposer = request
                .owner()
                .on::<Routed>(Listener::sync(|_, n| Ok(n + 10)))
                .unwrap();
            Ok(request.takeover(disposer))
        })
        .unwrap();
    let (fiber, ctx) = owner(&root, InjectSpec::none()).await;
    let disposer = ctx
        .on::<Ping>(Listener::sync(|_, _| panic!("replaced")))
        .unwrap();
    assert!(
        root.bail::<Ping>(1)
            .unwrap()
            .into_value()
            .unwrap()
            .is_none()
    );
    assert_eq!(
        root.bail::<Routed>(1).unwrap().into_value().unwrap(),
        Some(11)
    );
    disposer.dispose().await.unwrap();
    assert!(
        root.bail::<Routed>(1)
            .unwrap()
            .into_value()
            .unwrap()
            .is_none()
    );
    fiber.dispose().await.unwrap();
    guard.dispose().await.unwrap();
}

#[tokio::test]
async fn disposing_async_setup_wait_does_not_cancel_its_returned_stream() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root, InjectSpec::none()).await;
    let (send, receive) = tokio::sync::oneshot::channel();
    let count = Arc::new(AtomicUsize::new(0));
    let output = count.clone();
    let entered = Arc::new(tokio::sync::Notify::new());
    let started = entered.clone();
    let wait = ctx.effect_async(move |_| async move {
        receive.await.unwrap();
        Ok::<_, Infallible>(Effect::stream(stream::once(async move {
            started.notify_one();
            move || async move {
                output.fetch_add(1, Ordering::SeqCst);
                Ok::<_, Infallible>(())
            }
        })))
    });
    drop(wait);
    send.send(()).unwrap();
    entered.notified().await;
    fiber.dispose().await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn malformed_get_result_and_recursive_get_cannot_bypass_type_or_owner_checks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (provider, ctx) = owner(&root, InjectSpec::none()).await;
    ctx.provide(Arc::new(Store(1))).unwrap();
    let hook = ctx
        .on::<InternalGet>(Listener::<InternalGet>::sync(|_, request| {
            assert!(request.context().get::<Store>().is_err());
            request.next().map_err(Into::into)
        }))
        .unwrap();
    let (consumer, caller) = owner(&root, InjectSpec::none().require::<Store>()).await;
    assert_eq!(caller.get::<Store>().unwrap().call(|s, _| s.0).unwrap(), 1);
    hook.dispose().await.unwrap();
    consumer.dispose().await.unwrap();
    provider.dispose().await.unwrap();
}

#[tokio::test]
async fn effect_iterator_runs_setup_now_and_disposes_in_reverse() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, ctx) = owner(&runtime.context(), InjectSpec::none()).await;
    let log = Arc::new(Mutex::new(Vec::new()));
    let output = log.clone();
    let effect = ctx
        .effect(move |_| {
            Ok::<_, Infallible>(Effect::iter((1..=3).map(move |i| {
                output.lock().unwrap().push(i);
                let output = output.clone();
                move || async move {
                    output.lock().unwrap().push(-i);
                    Ok::<_, Infallible>(())
                }
            })))
        })
        .unwrap();
    assert_eq!(*log.lock().unwrap(), [1, 2, 3]);
    let effect = effect.await.unwrap();
    effect.close().await.unwrap();
    effect.close().await.unwrap();
    assert_eq!(*log.lock().unwrap(), [1, 2, 3, -3, -2, -1]);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn failed_iterator_rolls_back_already_yielded_disposers() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, ctx) = owner(&runtime.context(), InjectSpec::none()).await;
    let count = Arc::new(AtomicUsize::new(0));
    let output = count.clone();
    let result = ctx.effect(move |_| {
        Ok::<_, Infallible>(Effect::try_iter((0..3).map(move |i| {
            if i == 1 {
                return Err(std::io::Error::other("iterator failed"));
            }
            let output = output.clone();
            Ok(move || async move {
                output.fetch_add(1, Ordering::SeqCst);
                Ok::<_, Infallible>(())
            })
        })))
    });
    assert!(matches!(result, Err(cordis_rs::sdk::AcquireError::Body(_))));
    fiber.dispose().await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn async_iterator_unload_joins_inflight_next_and_never_starts_another() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, ctx) = owner(&runtime.context(), InjectSpec::none()).await;
    let (send, receive) = tokio::sync::oneshot::channel();
    let entered = Arc::new(tokio::sync::Notify::new());
    let started = entered.clone();
    let cleaned = Arc::new(AtomicUsize::new(0));
    let output = cleaned.clone();
    let effect = ctx
        .effect(move |_| {
            Ok::<_, Infallible>(Effect::stream(stream::unfold(
                Some(receive),
                move |input| {
                    let started = started.clone();
                    let output = output.clone();
                    async move {
                        let receive = input?;
                        started.notify_one();
                        receive.await.unwrap();
                        Some((
                            move || async move {
                                output.fetch_add(1, Ordering::SeqCst);
                                Ok::<_, Infallible>(())
                            },
                            None,
                        ))
                    }
                },
            )))
        })
        .unwrap();
    entered.notified().await;
    effect.request_close();
    let mut close = Box::pin(effect.close());
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(15), &mut close)
            .await
            .is_err()
    );
    send.send(()).unwrap();
    close.await.unwrap();
    effect.ready().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn stream_failure_and_cleanup_failure_do_not_leak_prior_items() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, ctx) = owner(&runtime.context(), InjectSpec::none()).await;
    let log = Arc::new(Mutex::new(Vec::new()));
    let output = log.clone();
    let effect = ctx
        .effect(move |_| {
            Ok::<_, Infallible>(Effect::try_stream(stream::iter((0..3).map(move |i| {
                if i == 2 {
                    return Err(std::io::Error::other("stream failed"));
                }
                let output = output.clone();
                Ok(move || async move {
                    output.lock().unwrap().push(i);
                    if i == 1 {
                        Err(std::io::Error::other("cleanup failed"))
                    } else {
                        Ok(())
                    }
                })
            }))))
        })
        .unwrap();
    assert!(effect.ready().await.is_err());
    assert!(effect.close().await.is_err());
    assert_eq!(*log.lock().unwrap(), [1, 0]);
    let _ = fiber.dispose().await;
}

#[tokio::test]
async fn unknown_listener_wrapper_preserves_sync_async_once_and_results() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guard, control) = owner(&root, InjectSpec::none()).await;
    control.provide(Arc::new(Store(1))).unwrap();
    let trace = control.get::<Store>().unwrap();
    let wraps = Arc::new(AtomicUsize::new(0));
    let output = wraps.clone();
    control
        .on_any_listen(ListenerOptions::global(), move |request| {
            let output = output.clone();
            let trace = trace.clone();
            Ok(request.wrap(move |call| {
                output.fetch_add(1, Ordering::SeqCst);
                trace
                    .call(|_, _| call.run())
                    .map_err(CallbackError::with_source)?
            }))
        })
        .unwrap();
    let (fiber, ctx) = owner(&root, InjectSpec::none()).await;
    ctx.once::<Ping>(Listener::sync(|_, n| Ok(n + 1))).unwrap();
    assert_eq!(root.bail::<Ping>(2).unwrap().into_value().unwrap(), Some(3));
    assert!(
        root.bail::<Ping>(2)
            .unwrap()
            .into_value()
            .unwrap()
            .is_none()
    );
    ctx.on::<Ping>(Listener::new(|_, n| async move { Ok(n + 4) }))
        .unwrap();
    assert_eq!(root.bail::<Ping>(2).unwrap().await.unwrap(), Some(6));
    assert_eq!(wraps.load(Ordering::SeqCst), 2);
    fiber.dispose().await.unwrap();
    guard.dispose().await.unwrap();
}

#[tokio::test]
async fn nested_wrappers_preserve_mapper_middleware_replay_and_call_lifetime() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guard, control) = owner(&root, InjectSpec::none()).await;
    let escaped = Arc::new(Mutex::new(Vec::new()));
    let saved = escaped.clone();
    control
        .on_listen::<Ping, _>(ListenerOptions::global().priority(10), |request| {
            Ok(request.wrap(|call| call.run()))
        })
        .unwrap();
    control
        .on_any_listen(ListenerOptions::global(), move |request| {
            let saved = saved.clone();
            Ok(request.wrap_async(move |call| {
                saved.lock().unwrap().push(call.clone());
                async move {
                    let first = call.run()?.resolve::<usize>().await?;
                    sdk::yield_now().await;
                    let second = call.run()?.resolve::<usize>().await?;
                    assert_eq!(first, second);
                    Ok(ListenerResult::value(second))
                }
            }))
        })
        .unwrap();
    let (fiber, ctx) = owner(&root, InjectSpec::none()).await;
    ctx.on::<Ping>(Listener::mapper(|_, n| async move { Ok(n + 1) }))
        .unwrap();
    ctx.on::<Ping>(Listener::around(|_, n, next| {
        Box::pin(async move { Ok(next.run(n + 10).await? + 1) })
    }))
    .unwrap();
    let terminals = Arc::new(AtomicUsize::new(0));
    let count = terminals.clone();
    assert_eq!(
        root.waterfall::<Ping, _, _>(1, move |n| {
            count.fetch_add(1, Ordering::SeqCst);
            async move { Ok(n * 2) }
        })
        .await
        .unwrap(),
        25
    );
    assert_eq!(terminals.load(Ordering::SeqCst), 2);
    {
        let calls = escaped.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|call| call.run().is_err()));
    }
    fiber.dispose().await.unwrap();
    guard.dispose().await.unwrap();
}

#[tokio::test]
async fn async_mapper_interceptor_keeps_original_callback_error() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guard, control) = owner(&root, InjectSpec::none()).await;
    control
        .on_any_listen(ListenerOptions::global(), |request| {
            Ok(request.wrap_async(|call| async move { call.run()?.await }))
        })
        .unwrap();
    let (fiber, ctx) = owner(&root, InjectSpec::none()).await;
    ctx.on::<Ping>(Listener::mapper(|_, _| async {
        sdk::yield_now().await;
        Err(CallbackError::new("mapper failure"))
    }))
    .unwrap();
    let result = root
        .waterfall::<Ping, _, _>(0, |_| async { panic!("terminal must not run") })
        .await;
    assert!(result.unwrap_err().to_string().contains("mapper failure"));
    fiber.dispose().await.unwrap();
    guard.dispose().await.unwrap();
}

#[tokio::test]
async fn takeover_skips_default_registration_and_later_checks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guard, control) = owner(&root, InjectSpec::none()).await;
    let cleaned = Arc::new(AtomicUsize::new(0));
    let count = cleaned.clone();
    let disposer = control
        .defer("custom registration", move || async move {
            count.fetch_add(1, Ordering::SeqCst);
            Ok::<_, Infallible>(())
        })
        .unwrap();
    control
        .on_any_listen(ListenerOptions::global(), move |request| {
            Ok(request.takeover(disposer.clone()))
        })
        .unwrap();
    control
        .on_listen::<Ping, _>(ListenerOptions::global(), |_| panic!("must not run"))
        .unwrap();
    let (fiber, ctx) = owner(&root, InjectSpec::none()).await;
    let returned = ctx
        .on::<Ping>(Listener::sync(|_, _| panic!("not registered")))
        .unwrap();
    assert!(
        root.bail::<Ping>(0)
            .unwrap()
            .into_value()
            .unwrap()
            .is_none()
    );
    returned.dispose().await.unwrap();
    returned.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    fiber.dispose().await.unwrap();
    guard.dispose().await.unwrap();
}

#[tokio::test]
async fn get_hooks_wrap_declared_reads_and_preserve_provider_and_caller() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (provider, ctx) = owner(&root, InjectSpec::none()).await;
    ctx.provide(Arc::new(Store(5))).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    ctx.on::<InternalGet>(Listener::<InternalGet>::sync(move |_, request| {
        count.fetch_add(1, Ordering::SeqCst);
        let service = request.next()?.downcast::<Store>()?;
        let value = service.call(|value, _| value.0).unwrap();
        Ok(ServiceRead::new(
            service.with_value(Arc::new(Store(value + 2))),
        ))
    }))
    .unwrap();
    let (consumer, caller) = owner(&root, InjectSpec::none().require::<Store>()).await;
    let value = caller.get::<Store>().unwrap();
    assert_eq!(value.provider(), Some(provider.id()));
    assert_eq!(
        value.call(|value, ctx| (value.0, ctx.view().id())).unwrap(),
        (7, caller.view().id())
    );
    assert_eq!(caller.service_snapshot::<Store>().unwrap().0, 7);
    assert_eq!(caller.lease::<Store>().unwrap().0, 7);
    // Host inspection does not trigger plugin property hooks.
    assert_eq!(root.get::<Store>().unwrap().call(|s, _| s.0).unwrap(), 5);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    consumer.dispose().await.unwrap();
    assert!(matches!(
        caller.get::<Store>(),
        Err(ServiceLookupError::InactiveContext)
    ));
    assert!(matches!(
        value.call(|_, _| ()),
        Err(ServiceLookupError::InactiveContext)
    ));
    provider.dispose().await.unwrap();
}

#[tokio::test]
async fn set_hooks_replace_or_veto_before_mutation_and_see_commit_after_next() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (provider, ctx) = owner(&root, InjectSpec::none()).await;
    let mut publication = ctx.provide(Arc::new(Store(1))).unwrap();
    ctx.on::<InternalSet>(Listener::<InternalSet>::sync(|_, request| {
        let input = request.value::<Store>()?.unwrap().0;
        if input == 0 {
            return Ok(false);
        }
        if input == 99 {
            return Err(CallbackError::new("rejected"));
        }
        request.replace(Some(Arc::new(Store(input * 2))))?;
        assert!(request.next()?);
        assert_eq!(
            request
                .context()
                .get::<Store>()
                .unwrap()
                .call(|s, _| s.0)
                .unwrap(),
            input * 2
        );
        Ok(true)
    }))
    .unwrap();
    assert!(publication.set(Some(Arc::new(Store(3)))).unwrap());
    assert!(!publication.set(Some(Arc::new(Store(0)))).unwrap());
    assert!(publication.set(Some(Arc::new(Store(99)))).is_err());
    assert_eq!(root.get::<Store>().unwrap().call(|s, _| s.0).unwrap(), 6);
    provider.dispose().await.unwrap();
    assert!(publication.set(Some(Arc::new(Store(4)))).is_err());
}

#[tokio::test]
async fn get_next_is_owned_shared_and_checks_retired_caller() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (provider, ctx) = owner(&root, InjectSpec::none()).await;
    ctx.provide(Arc::new(Store(1))).unwrap();
    let saved = Arc::new(Mutex::new(None));
    let output = saved.clone();
    ctx.on::<InternalGet>(Listener::<InternalGet>::sync(move |_, request| {
        *output.lock().unwrap() = Some(request.clone());
        let foreign = request.clone();
        assert!(
            std::thread::spawn(move || foreign.next().is_ok())
                .join()
                .unwrap()
        );
        let _ = request.next()?;
        request.next().map_err(Into::into)
    }))
    .unwrap();
    let (consumer, caller) = owner(&root, InjectSpec::none().require::<Store>()).await;
    assert_eq!(caller.get::<Store>().unwrap().call(|s, _| s.0).unwrap(), 1);
    let retained = saved.lock().unwrap().take().unwrap();
    assert_eq!(
        retained
            .next()
            .unwrap()
            .downcast::<Store>()
            .unwrap()
            .call(|s, _| s.0)
            .unwrap(),
        1
    );
    consumer.dispose().await.unwrap();
    assert!(retained.next().is_err());
    drop(retained);
    provider.dispose().await.unwrap();
}

#[tokio::test]
async fn saved_next_retains_unused_control_callbacks_until_released() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (provider, ctx) = owner(&root, InjectSpec::none()).await;
    ctx.provide(Arc::new(Store(1))).unwrap();
    let (a, ca) = owner(&root, InjectSpec::none()).await;
    let (b, cb) = owner(&root, InjectSpec::none()).await;
    let saved = Arc::new(Mutex::new(None));
    let output = saved.clone();
    ca.on::<InternalGet>(Listener::<InternalGet>::sync(move |_, request| {
        *output.lock().unwrap() = Some(request.clone());
        Ok(ServiceRead::new(
            request.context().root().get::<Store>().unwrap(),
        ))
    }))
    .unwrap();
    cb.on::<InternalGet>(Listener::<InternalGet>::sync(|_, request| {
        request.next().map_err(Into::into)
    }))
    .unwrap();
    let (consumer, caller) = owner(&root, InjectSpec::none().require::<Store>()).await;
    drop(caller.get::<Store>().unwrap());
    let retained = saved.lock().unwrap().take().unwrap();
    let mut stopping = tokio::spawn(async move { b.dispose().await });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(15), &mut stopping)
            .await
            .is_err()
    );
    drop(retained);
    stopping.await.unwrap().unwrap();
    consumer.dispose().await.unwrap();
    a.dispose().await.unwrap();
    provider.dispose().await.unwrap();
}

#[tokio::test]
async fn saved_set_next_can_commit_later_but_cannot_revive_retired_authority() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (provider, ctx) = owner(&root, InjectSpec::none()).await;
    let mut publication = ctx.provide(Arc::new(Store(1))).unwrap();
    let saved = Arc::new(Mutex::new(None));
    let output = saved.clone();
    ctx.on::<InternalSet>(Listener::<InternalSet>::sync(move |_, request| {
        *output.lock().unwrap() = Some(request);
        Ok(false)
    }))
    .unwrap();
    assert!(!publication.set(Some(Arc::new(Store(3)))).unwrap());
    assert_eq!(root.get::<Store>().unwrap().call(|s, _| s.0).unwrap(), 1);
    let retained = saved.lock().unwrap().take().unwrap();
    assert!(retained.next().unwrap());
    assert_eq!(root.get::<Store>().unwrap().call(|s, _| s.0).unwrap(), 3);
    retained.replace(Some(Arc::new(Store(5)))).unwrap();
    assert!(retained.next().unwrap());
    assert_eq!(root.get::<Store>().unwrap().call(|s, _| s.0).unwrap(), 5);
    provider.dispose().await.unwrap();
    assert!(retained.next().is_err());
}
