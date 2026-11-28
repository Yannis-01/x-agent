use cordis_rs::{
    PluginRunContext, PreparedPlugin, Runtime, TaskError, TaskHandle, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Barrier, oneshot};

type Outcome = Result<(), TaskError>;
#[tokio::test]
async fn mutually_joining_managed_tasks_report_a_cycle_instead_of_hanging() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let gate = Arc::new(Barrier::new(3));
    let (send, receive) = oneshot::channel();
    let send = Arc::new(Mutex::new(Some(send)));
    let (start, output) = (gate.clone(), send.clone());
    let plugin = FunctionPlugin::new("task-cycle", move |scope: PluginRunContext, _: Arc<()>| {
        let (start, output) = (start.clone(), output.clone());
        async move {
            let a = Arc::new(Mutex::new(None::<TaskHandle<Outcome>>));
            let b = Arc::new(Mutex::new(None::<TaskHandle<Outcome>>));
            let mut handles = Vec::new();
            for peer in [b.clone(), a.clone()] {
                let gate = start.clone();
                handles.push(
                    scope
                        .spawn_task(async move {
                            gate.wait().await;
                            let peer = peer.lock().unwrap().clone().unwrap();
                            peer.join().await.map(|_| ())
                        })
                        .unwrap(),
                );
            }
            *a.lock().unwrap() = Some(handles[0].clone());
            *b.lock().unwrap() = Some(handles[1].clone());
            assert!(output.lock().unwrap().take().unwrap().send(handles).is_ok());
            Ok::<_, Infallible>(())
        }
    });
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let handles = receive.await.unwrap();
    gate.wait().await;
    let outcomes = tokio::time::timeout(Duration::from_secs(2), async {
        (
            handles[0].join().await.unwrap(),
            handles[1].join().await.unwrap(),
        )
    })
    .await
    .unwrap();
    assert!(
        matches!(*outcomes.0, Err(TaskError::RecursiveWait))
            || matches!(*outcomes.1, Err(TaskError::RecursiveWait))
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn an_acyclic_join_chain_completes_normally() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (send, receive) = oneshot::channel();
    let send = Arc::new(Mutex::new(Some(send)));
    let plugin = FunctionPlugin::new("task-chain", move |scope: PluginRunContext, _: Arc<()>| {
        let send = send.clone();
        async move {
            let first = scope.spawn_task(async { 41_u32 }).unwrap();
            let second = scope
                .spawn_task(async move { *first.join().await.unwrap() + 1 })
                .unwrap();
            assert!(send.lock().unwrap().take().unwrap().send(second).is_ok());
            Ok::<_, Infallible>(())
        }
    });
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(*receive.await.unwrap().join().await.unwrap(), 42);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn a_task_and_a_loading_fiber_cannot_wait_for_each_other() {
    use cordis_rs::{FiberHandle, LifecycleError};
    use std::sync::atomic::{AtomicBool, Ordering};
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let detected = Arc::new(AtomicBool::new(false));
    let peer = Arc::new(Mutex::new(None::<FiberHandle>));
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let (send, receive) = oneshot::channel();
    let send = Arc::new(Mutex::new(Some(send)));
    let (entered, target, result, output) =
        (gate.clone(), peer.clone(), detected.clone(), send.clone());
    let a = FunctionPlugin::new("mixed-a", move |scope: PluginRunContext, _: Arc<()>| {
        let (entered, target, result, output) = (
            entered.clone(),
            target.clone(),
            result.clone(),
            output.clone(),
        );
        async move {
            let task = scope
                .spawn_task(async move {
                    entered.acquire().await.unwrap().forget();
                    let target = target.lock().unwrap().clone().unwrap();
                    if matches!(target.settle().await, Err(LifecycleError::RecursiveWait)) {
                        result.store(true, Ordering::SeqCst);
                    }
                })
                .unwrap();
            assert!(output.lock().unwrap().take().unwrap().send(task).is_ok());
            Ok::<_, Infallible>(())
        }
    });
    let a = runtime
        .context()
        .spawn(PreparedPlugin::prepare(a, ()).unwrap())
        .await
        .unwrap();
    let task = receive.await.unwrap();
    let joined = task.clone();
    let (entered, target, result) = (gate.clone(), peer.clone(), detected.clone());
    let b = FunctionPlugin::new("mixed-b", move |scope: PluginRunContext, _: Arc<()>| {
        let (entered, target, result, joined) = (
            entered.clone(),
            target.clone(),
            result.clone(),
            joined.clone(),
        );
        async move {
            *target.lock().unwrap() = scope.fiber();
            entered.add_permits(1);
            if matches!(joined.join().await, Err(TaskError::RecursiveWait)) {
                result.store(true, Ordering::SeqCst);
            }
            Ok::<_, Infallible>(())
        }
    });
    let b = tokio::time::timeout(
        Duration::from_secs(2),
        runtime
            .context()
            .spawn(PreparedPlugin::prepare(b, ()).unwrap()),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::timeout(Duration::from_secs(2), task.join())
        .await
        .unwrap()
        .unwrap();
    assert!(detected.load(Ordering::SeqCst));
    b.dispose().await.unwrap();
    a.dispose().await.unwrap();
}
