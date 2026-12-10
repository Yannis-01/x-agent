use codeagent_plugin_core_primitives::{CorePrimitivesPlugin, Factory};
use cordis_plugin_sdk::{InjectSpec, PluginRunContext, Runtime, sdk::FunctionPlugin};
use core_runtime_services::{CorePrimitivesService, LaunchContextService, LaunchMode, launch_mode};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};

#[tokio::test]
async fn scope_retirement_rejects_new_mounts_and_drains_an_admitted_mount() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(&ctx, CorePrimitivesPlugin, Default::default())
        .await
        .unwrap();
    // Retain a value snapshot to test the backend after Cordis withdrawal.
    let service = ctx
        .get::<CorePrimitivesService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let admitted = service.admit_mount().unwrap();
    let retirement = activation.deactivate();
    tokio::pin!(retirement);
    tokio::select! { result=&mut retirement=>panic!("accepted mount was not drained: {result:?}"),()=tokio::time::sleep(Duration::from_millis(20))=>{} }
    assert!(!service.is_active());
    assert!(service.admit_mount().is_none());
    drop(admitted);
    assert!(retirement.await.unwrap().cleanup_failures.is_empty());
    assert!(ctx.get::<CorePrimitivesService>().is_err());
}

/// 启动方式先于读取方发布；声明了可选依赖的插件在挂载时读到宿主声明的值。
#[tokio::test]
async fn launch_mode_is_readable_by_plugins_that_declare_the_optional_dependency() {
    for declared in [LaunchMode::NonInteractiveCli, LaunchMode::Interactive] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let ctx = runtime.context();
        let activation = Factory
            .activate_launch_context(&ctx, declared)
            .await
            .unwrap();
        let observed: Arc<Mutex<Option<LaunchMode>>> = Arc::default();
        let sink = Arc::clone(&observed);
        ctx.plugin(
            FunctionPlugin::new(
                "test.launch-consumer",
                move |run: PluginRunContext, _: Arc<()>| {
                    let sink = Arc::clone(&sink);
                    async move {
                        *sink.lock().unwrap() = Some(launch_mode(&run));
                        Ok::<_, Infallible>(())
                    }
                },
            )
            .inject(InjectSpec::none().optional::<LaunchContextService>()),
            (),
        )
        .await
        .unwrap();
        assert_eq!(*observed.lock().unwrap(), Some(declared));
        assert_eq!(
            ctx.get::<LaunchContextService>()
                .unwrap()
                .call(|service, _| service.mode())
                .unwrap(),
            declared
        );
        activation.deactivate().await.unwrap();
    }
}

/// 没有发布启动上下文的宿主按交互式处理，不会把普通启动判成一次性的 CLI 运行。
#[tokio::test]
async fn a_host_without_a_launch_context_is_interactive() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let observed: Arc<Mutex<Option<LaunchMode>>> = Arc::default();
    let sink = Arc::clone(&observed);
    ctx.plugin(
        FunctionPlugin::new(
            "test.launch-consumer",
            move |run: PluginRunContext, _: Arc<()>| {
                let sink = Arc::clone(&sink);
                async move {
                    *sink.lock().unwrap() = Some(launch_mode(&run));
                    Ok::<_, Infallible>(())
                }
            },
        )
        .inject(InjectSpec::none().optional::<LaunchContextService>()),
        (),
    )
    .await
    .unwrap();
    assert_eq!(*observed.lock().unwrap(), Some(LaunchMode::Interactive));
}

/// 非交互式判定只对应一次性的 CLI 运行；其余启动方式都保持可以实时答复。
#[tokio::test]
async fn only_the_non_interactive_cli_launch_reports_no_live_caller() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate_launch_context(&ctx, LaunchMode::NonInteractiveCli)
        .await
        .unwrap();
    let service = ctx
        .get::<LaunchContextService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    assert!(service.is_non_interactive());
    assert!(!service.is_interactive());
    assert_eq!(LaunchMode::default(), LaunchMode::Interactive);
    assert!(!LaunchContextService::for_mode(LaunchMode::default()).is_non_interactive());
    activation.deactivate().await.unwrap();
}
