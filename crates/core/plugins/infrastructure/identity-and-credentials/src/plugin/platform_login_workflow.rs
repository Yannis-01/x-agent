//! Complete an interactive login within one private command dispatch.

use identity_and_credentials_contracts::platform_login::{
    AttemptId, LoginCaller, LoginError, LoginProgress, LoginScope, LoginTerminal,
    local_command::{PlatformLoginOutcome, PlatformLoginPrompt},
};
use identity_and_credentials_contracts::services::PlatformLoginService;
use std::{future::Future, time::Duration};
use tokio::sync::{mpsc, oneshot, watch};

#[cfg(test)]
#[path = "../../tests/unit/plugin/tests/platform_login_workflow.rs"]
mod tests;

const INTERRUPT_GRACE: Duration = Duration::from_millis(750);

pub(super) struct LoginInteraction {
    pub(super) progress: mpsc::Sender<PlatformLoginPrompt>,
    pub(super) interrupted: watch::Receiver<bool>,
    pub(super) abandoned: watch::Receiver<()>,
}

impl LoginInteraction {
    fn interrupted(&self) -> bool {
        *self.interrupted.borrow()
            || self.interrupted.has_changed().is_err()
            || self.progress.is_closed()
            || self.abandoned.has_changed().is_err()
    }

    async fn wait_for_interrupt(&mut self) {
        tokio::select! {
            _ = self.interrupted.wait_for(|requested| *requested) => {},
            _ = self.progress.closed() => {},
            _ = self.abandoned.changed() => {},
        }
    }

    async fn request_prompt_display(
        &mut self,
        verification_url: String,
        user_code: Option<String>,
    ) -> bool {
        let (displayed, confirmation) = oneshot::channel();
        let prompt = PlatformLoginPrompt {
            verification_url,
            user_code,
            displayed,
        };
        let progress = self.progress.clone();
        let display = async { progress.send(prompt).await.is_ok() && confirmation.await.is_ok() };
        tokio::select! {
            biased;
            _ = self.wait_for_interrupt() => false,
            confirmed = display => confirmed,
        }
    }
}

pub(super) async fn run(
    service: &PlatformLoginService,
    caller: &LoginCaller,
    scope: &LoginScope,
    mut interaction: LoginInteraction,
) -> Result<PlatformLoginOutcome, LoginError> {
    let Some(mut progress) = begin_with_interrupt(
        service.begin(caller, scope),
        |id| async move { service.cancel(caller, scope, &id).await },
        &mut interaction,
    )
    .await?
    else {
        return Ok(PlatformLoginOutcome::UnknownAfterInterrupt);
    };

    let mut shown = false;
    loop {
        match progress {
            LoginProgress::Authenticated(session) => {
                return Ok(PlatformLoginOutcome::Authenticated(session));
            }
            LoginProgress::Terminal(terminal) => {
                return Ok(PlatformLoginOutcome::Terminal(terminal));
            }
            LoginProgress::AwaitingUser {
                attempt_id,
                interaction: pending,
            } => {
                // One prompt per login. The receiver can close it if output fails.
                if !shown {
                    if !interaction
                        .request_prompt_display(pending.verification_url, pending.user_code)
                        .await
                    {
                        return Ok(
                            resolve_interrupted(service.cancel(caller, scope, &attempt_id)).await,
                        );
                    }
                    shown = true;
                }
                let poll = async {
                    tokio::time::sleep(pending.poll_interval).await;
                    service.poll(caller, scope, &attempt_id).await
                };
                progress = tokio::select! {
                    biased;
                    _ = interaction.wait_for_interrupt() => {
                        return Ok(resolve_interrupted(service.cancel(caller, scope, &attempt_id)).await);
                    }
                    progress = poll => progress?,
                };
            }
        }
    }
}

async fn begin_with_interrupt<F>(
    begin: impl Future<Output = Result<LoginProgress, LoginError>>,
    cancel: impl FnOnce(AttemptId) -> F,
    interaction: &mut LoginInteraction,
) -> Result<Option<LoginProgress>, LoginError>
where
    F: Future<Output = Result<LoginProgress, LoginError>>,
{
    if interaction.interrupted() {
        return Ok(Some(LoginProgress::Terminal(LoginTerminal::Cancelled)));
    }
    tokio::pin!(begin);
    let completed = tokio::select! {
        biased;
        result = &mut begin => Some(result),
        _ = interaction.wait_for_interrupt() => None,
    };
    let completed = match completed {
        Some(result) if !interaction.interrupted() => return result.map(Some),
        other => other,
    };
    // The blocking credential commit may already be underway. Observe its result
    // within the interruption grace before deciding whether there is an attempt to cancel.
    let settle = async {
        let progress = match completed {
            Some(result) => result?,
            None => begin.await?,
        };
        match progress {
            LoginProgress::AwaitingUser { attempt_id, .. } => cancel(attempt_id).await,
            known => Ok(known),
        }
    };
    match tokio::time::timeout(INTERRUPT_GRACE, settle).await {
        Ok(result) => result.map(|progress| match progress {
            LoginProgress::AwaitingUser { .. } => None,
            terminal => Some(terminal),
        }),
        Err(_) => Ok(None),
    }
}

async fn resolve_interrupted(
    cancellation: impl Future<Output = Result<LoginProgress, LoginError>>,
) -> PlatformLoginOutcome {
    match tokio::time::timeout(INTERRUPT_GRACE, cancellation).await {
        Ok(Ok(LoginProgress::Authenticated(session))) => {
            PlatformLoginOutcome::Authenticated(session)
        }
        Ok(Ok(LoginProgress::Terminal(terminal))) => PlatformLoginOutcome::Terminal(terminal),
        _ => PlatformLoginOutcome::UnknownAfterInterrupt,
    }
}
