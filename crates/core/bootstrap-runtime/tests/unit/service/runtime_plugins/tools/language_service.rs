//! 语言服务宿主经装配层挂载后，工具持有的句柄必须能在运行时的根上下文里
//! 取到服务槽。这里走的是与装配完全相同的路径：BuiltinRuntime 挂载宿主，
//! 再用 `runtime.context()` 构造句柄。
use crate::service::builtin_runtime::BuiltinRuntime;
use codeagent_plugin_local_subprocess_executor::{
    LocalSubprocessExecutorPlugin, LocalSubprocessHost, LocalSubprocessHostConfig,
};
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn the_handle_resolves_the_host_mounted_by_assembly() {
    let mut runtime = BuiltinRuntime::new();
    // 与装配层相同：先建本地子进程宿主，再由执行器插件发布进程创建服务。
    let native = LocalSubprocessHost::new(LocalSubprocessHostConfig {
        capacity: std::num::NonZeroUsize::new(4).unwrap(),
        retirement_observation_timeout: Duration::from_secs(5),
        post_kill_confirmation_timeout: Duration::from_secs(5),
    })
    .unwrap();
    runtime
        .mount(
            core_contracts::PluginId::from("codeagent.subprocess.executor"),
            LocalSubprocessExecutorPlugin,
            native.executor(),
        )
        .await
        .unwrap();
    let subprocess = runtime
        .service::<subprocess_contracts::SubprocessExecutorService>()
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    runtime
        .mount_service::<_, language_service_contracts::LanguageServiceSlot>(
            codeagent_plugin_language_service::LanguageServicePlugin,
            codeagent_plugin_language_service::LanguageServiceConfig {
                directory: Arc::from(directory.path()),
                launcher: Arc::new(
                    codeagent_plugin_language_service::StreamingServerLauncher::new(subprocess),
                ),
            },
        )
        .await
        .unwrap();
    // 与装配层相同的构造方式。
    let handle = language_service_contracts::LanguageServiceHandle::new(runtime.context());
    let resolved = handle.get();
    assert!(
        resolved.is_some(),
        "the handle must resolve the slot the assembly just mounted"
    );
}
