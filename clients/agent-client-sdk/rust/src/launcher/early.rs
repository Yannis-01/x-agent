use super::{
    LaunchError, ReadyServer, ServerOptions,
    events::{LogLevel, log_instance},
    process,
};
use std::sync::Mutex;
use tokio::{runtime::Handle, task::JoinHandle};

type Started = Result<(ReadyServer, process::Running), LaunchError>;
static EARLY: Mutex<Option<EarlySpawn>> = Mutex::new(None);

struct EarlySpawn {
    options: ServerOptions,
    task: JoinHandle<Started>,
}

impl EarlySpawn {
    async fn kill(self) {
        self.task.abort();
        if let Ok(Ok((_, mut child))) = self.task.await {
            if child.terminate().await.is_err() {
                log_instance(
                    self.options.on_log.as_ref(),
                    LogLevel::Warn,
                    "Could not reap early CodeAgent process",
                );
            }
        }
    }
}

/// Starts a background launch. An already pending launch is reused.
pub fn start_early_spawn(options: ServerOptions) {
    let Ok(runtime) = Handle::try_current() else {
        return;
    };
    let Ok(mut slot) = EARLY.lock() else { return };
    if slot.is_some() {
        return;
    }
    let captured = options.clone();
    let task = runtime.spawn(async move {
        let result = process::start(&captured).await;
        log_instance(
            captured.on_log.as_ref(),
            LogLevel::Debug,
            if result.is_ok() {
                "CodeAgent early spawn ready"
            } else {
                "CodeAgent early spawn did not become ready"
            },
        );
        result
    });
    *slot = Some(EarlySpawn { options, task });
}

pub async fn kill_early_spawn() {
    if let Some(early) = take() {
        early.kill().await;
    }
}

fn take() -> Option<EarlySpawn> {
    EARLY.lock().ok()?.take()
}

pub(super) async fn start(options: &ServerOptions) -> Started {
    if let Some(mut early) = take() {
        if compatible(&early.options, options) {
            // An aborted consumer still cancels its unclaimed startup.
            struct AbortOnDrop(tokio::task::AbortHandle);
            impl Drop for AbortOnDrop {
                fn drop(&mut self) {
                    self.0.abort();
                }
            }
            let _cancel = AbortOnDrop(early.task.abort_handle());
            if let Ok(Ok(ready)) = (&mut early.task).await {
                return Ok(ready);
            }
        } else {
            early.kill().await;
        }
    }
    process::start(options).await
}

fn compatible(left: &ServerOptions, right: &ServerOptions) -> bool {
    left.cwd == right.cwd
        && left.config_dir == right.config_dir
        && left.binary_path == right.binary_path
        && left.binary_args == right.binary_args
        && left.skip_safe_check == right.skip_safe_check
        && left.settings_path == right.settings_path
        && left.host == right.host
        && left.port == right.port
        && left.timeout_ms == right.timeout_ms
        && left.env == right.env
}
