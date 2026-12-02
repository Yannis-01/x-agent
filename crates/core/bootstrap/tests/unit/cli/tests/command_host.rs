use super::*;
use cmdline_contracts::{CmdlineArgs, CommandRegistry};
use cordis_rs::loader::LiveLoader;

#[tokio::test]
async fn product_plugins_are_direct_children_of_the_loader() {
    let mut runtime = BuiltinRuntime::new();
    let (exit, _requests) = AppExit::channel();
    let (_ready, state) = ReadyController::channel();
    let host = CmdlineHostConfig::new(Vec::new(), exit, state);
    assemble(&mut runtime, host, "1.2.3").await.unwrap();
    let live = runtime.service::<LiveLoader>().unwrap();
    let ids = ["cmdline-host", "cli-framework", "cli_flag_commands"];
    assert_eq!(live.entries().len(), ids.len());
    let loader = live
        .fiber(ids[0])
        .unwrap()
        .parent_context()
        .fiber()
        .unwrap();
    assert_eq!(loader.state().plugin_name.as_ref(), "cordis-loader");
    assert!(loader.parent_context().fiber().is_none());
    for id in ids {
        let child = live.fiber(id).unwrap();
        assert_eq!(child.state().state, FiberState::Active);
        assert_eq!(child.parent_context().fiber().unwrap().id(), loader.id());
    }
    let registry = runtime.service::<CommandRegistry>().unwrap();
    assert!(registry.find("flag.version").is_some());
    runtime.shutdown().await.unwrap();
    assert!(runtime.service::<LiveLoader>().is_err());
    assert!(runtime.service::<CmdlineArgs>().is_err());
    assert!(runtime.service::<CommandRegistry>().is_err());
}
