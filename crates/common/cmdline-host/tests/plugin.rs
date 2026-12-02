//! CLI host lifecycle through a real Cordis runtime.

use std::ffi::OsString;

use cmdline_contracts::{AppExit, AppReady, CmdlineArgs, ReadyController, ReadyStatus};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use cordis_plugin_sdk::Runtime;

#[tokio::test]
async fn sdv_host_arguments() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let input = vec![OsString::from("--version"), OsString::from("原样")];
    let (exit, _) = AppExit::channel();
    let (controller, ready) = ReadyController::channel();
    let host = root
        .plugin(
            CmdlineHostPlugin,
            CmdlineHostConfig::new(input.clone(), exit, ready),
        )
        .await
        .unwrap();
    let args = root.get::<CmdlineArgs>().unwrap();
    assert_eq!(
        args.call(|args, _| args.as_slice().to_vec()).unwrap(),
        input
    );
    assert_eq!(
        args.call(|args, _| args.as_slice().to_vec()).unwrap(),
        input
    );
    let readiness = root.get::<AppReady>().unwrap();
    assert_eq!(
        readiness.call(|ready, _| ready.status()).unwrap(),
        ReadyStatus::Starting
    );
    assert!(controller.commit());
    assert!(!controller.commit());
    assert_eq!(
        readiness.call(|ready, _| ready.status()).unwrap(),
        ReadyStatus::Ready
    );
    host.dispose().await.unwrap();
    assert!(args.call(|_, _| ()).is_err());
}

#[tokio::test]
async fn sdv_controlled_exit() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (exit, requests) = AppExit::channel();
    let (_, ready) = ReadyController::channel();
    let host = root
        .plugin(
            CmdlineHostPlugin,
            CmdlineHostConfig::new(Vec::new(), exit, ready),
        )
        .await
        .unwrap();
    let exit = root.get::<AppExit>().unwrap();
    assert!(exit.call(|exit, _| exit.request(0)).unwrap());
    assert!(!exit.call(|exit, _| exit.request(2)).unwrap());
    assert_eq!(requests.await.unwrap(), 0);
    host.dispose().await.unwrap();
    assert!(exit.call(|_, _| ()).is_err());
}
