use super::{
    Logger, ReadyServer,
    events::{
        KillReason, LifecycleEvent, LogLevel, ServerSnapshot, build_kill_payload, emit,
        log_instance,
    },
    process::ManagedChild,
};
use crate::{ClientOptions, SdkError, runtime::Client};
use std::{future::Future, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    sync::Mutex,
    time::{Instant, sleep, timeout},
};

const NORMAL: Duration = Duration::from_secs(30);
const FIRST_RETRY: Duration = Duration::from_secs(60);
const NEXT_RETRY: Duration = Duration::from_secs(90);
const PROBE_TIMEOUT: Duration = Duration::from_secs(140);
const UNREACHABLE: Duration = Duration::from_secs(600);

#[allow(dead_code)]
pub(super) enum Scenario {
    Local,
    Remote,
}

pub(super) async fn monitor(
    child: Arc<Mutex<ManagedChild>>,
    ready: ReadyServer,
    config_dir: PathBuf,
    logger: Option<Logger>,
    scenario: Scenario,
) {
    let process_exit = async {
        let mut child = child.lock().await;
        match child.wait().await {
            Ok(status) => {
                #[cfg(unix)]
                let signal = std::os::unix::process::ExitStatusExt::signal(&status);
                #[cfg(not(unix))]
                let signal: Option<i32> = None;
                KillReason::ProcessExit {
                    code: status.code(),
                    signal,
                }
            }
            Err(error) => KillReason::ProcessError {
                message: error.to_string(),
                code: error.raw_os_error(),
            },
        }
    };
    let reason = tokio::select! {
        biased;
        reason = process_exit => reason,
        error_type = probe(&ready, logger.as_ref()) => KillReason::Health { error_type },
    };
    let payload = build_kill_payload(&reason, &ServerSnapshot::new(&ready, config_dir));
    log_instance(
        logger.as_ref(),
        LogLevel::Error,
        &format!("CodeAgent health DEAD: {}", payload.detail),
    );
    emit(match scenario {
        Scenario::Local => LifecycleEvent::Kill(payload),
        Scenario::Remote => LifecycleEvent::Lost {
            base_url: ready.base_url,
        },
    });
}

async fn probe(ready: &ReadyServer, logger: Option<&Logger>) -> &'static str {
    let mut options = ClientOptions::new(&ready.base_url, "", "");
    options.auth_token = Some(ready.token.clone());

    let client = Client::new(2, options);
    probe_until_dead(logger, || async {
        match &client {
            Ok(client) => client.health_status().await,
            Err(_) => Err(SdkError::InvalidInput("health transport")),
        }
    })
    .await
}

async fn probe_until_dead<F: Future<Output = Result<http::StatusCode, SdkError>>>(
    logger: Option<&Logger>,
    mut probe: impl FnMut() -> F,
) -> &'static str {
    let mut delay = NORMAL;
    let mut failures = 0_u32;
    let mut healthy_since = Instant::now();
    log_instance(logger, LogLevel::Info, "CodeAgent health NORMAL");
    loop {
        let remaining = UNREACHABLE.saturating_sub(healthy_since.elapsed());
        sleep(if failures >= 3 {
            delay.min(remaining)
        } else {
            delay
        })
        .await;
        let limit = if failures >= 2 {
            PROBE_TIMEOUT.min(UNREACHABLE.saturating_sub(healthy_since.elapsed()))
        } else {
            PROBE_TIMEOUT
        };
        let started = Instant::now();
        let failure = match timeout(limit, probe()).await {
            Ok(Ok(status)) if (200..500).contains(&status.as_u16()) => {
                if failures != 0 {
                    log_instance(
                        logger,
                        LogLevel::Info,
                        &format!(
                            "CodeAgent health ACCELERATE -> NORMAL; probe_ms={}",
                            started.elapsed().as_millis()
                        ),
                    );
                }
                failures = 0;
                healthy_since = Instant::now();
                delay = NORMAL;
                continue;
            }
            Ok(Ok(_)) => "http",
            Ok(Err(SdkError::Transport(_))) => "network",
            _ => "unknown",
        };
        failures = failures.saturating_add(1);
        log_instance(
            logger,
            LogLevel::Warn,
            &format!(
                "CodeAgent health ACCELERATE; failures={failures}; error_type={failure}; probe_ms={}",
                started.elapsed().as_millis()
            ),
        );
        if failures >= 3 && healthy_since.elapsed() >= UNREACHABLE {
            return failure;
        }
        delay = if failures == 1 {
            FIRST_RETRY
        } else {
            NEXT_RETRY
        };
    }
}

#[cfg(test)]
#[path = "../../tests/unit/launcher/health.rs"]
mod tests;
