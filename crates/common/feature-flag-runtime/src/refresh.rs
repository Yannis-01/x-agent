use crate::{FlagHubSdk, RefreshOutcome};
use core_contracts::identity::AccountIdentity;
use std::{future::pending, sync::Arc, time::Duration};
use tokio::{sync::watch, time::sleep};

pub(super) async fn run(
    sdk: Arc<dyn FlagHubSdk>,
    mut account: Option<watch::Receiver<AccountIdentity>>,
    mut previous_account: Option<AccountIdentity>,
    interval: Option<Duration>,
    revision: watch::Sender<u64>,
) {
    let interval = interval.map(|interval| interval.mul_f64(0.9 + rand::random::<f64>() * 0.2));
    let mut reload = false;
    loop {
        let current = account
            .as_mut()
            .map(|source| source.borrow_and_update().clone());
        let publication_account = account.clone();
        let account_changed = previous_account != current;
        reload |= account_changed;
        previous_account = current.clone();
        if account_changed && sdk.reload_cache() {
            revision.send_modify(|value| *value = value.saturating_add(1));
        }
        let outcome = tokio::select! {
            biased;
            _ = account_change(&mut account) => continue,
            outcome = sdk.refresh_for_account(
                current.as_ref().and_then(AccountIdentity::auth_token),
                reload,
                publication_account.as_ref()
            ) => outcome,
        };
        if matches!(outcome, RefreshOutcome::Updated | RefreshOutcome::Unchanged) {
            reload = false;
        }
        if outcome == RefreshOutcome::Updated {
            revision.send_modify(|value| *value = value.saturating_add(1));
        }
        tokio::select! {
            biased;
            _ = account_change(&mut account) => {},
            _ = tick(interval) => {},
        }
    }
}

async fn account_change(account: &mut Option<watch::Receiver<AccountIdentity>>) {
    if let Some(source) = account
        && source.changed().await.is_ok()
    {
        return;
    }
    pending::<()>().await;
}

async fn tick(interval: Option<Duration>) {
    match interval {
        Some(interval) => sleep(interval).await,
        None => pending::<()>().await,
    }
}
