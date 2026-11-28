//! 在线切流前持久记录授权，只有经核验的结果才发布为可重放回执。

use super::{
    Applied, Command, Failure, MaintenanceWrite, PluginAdminCommand, RuntimeView,
    confirmation::{Claim, Confirmations},
    json_response,
};
use crate::service::plugin_admin_runtime::{PluginAdminAdapter, PluginAdminHandle};
use crate::service::{ShutdownSignal, wait_for_shutdown};
use axum::{http::StatusCode, response::Response};
use codeagent_plugin_session_management::storage::{
    PluginAdminAdmission, PluginAdminIntent, SqliteStore, StorageError,
};
use futures_util::FutureExt;
use serde_json::json;
use std::time::Instant;

pub(super) async fn preview(
    runtime: &dyn PluginAdminAdapter,
    confirmations: &Confirmations,
    store: SqliteStore,
    command: Command,
    maintenance: Option<MaintenanceWrite>,
) -> Result<Response, Failure> {
    let key = command.idempotency_key.clone();
    if tokio::task::spawn_blocking(move || store.has_plugin_admin_intent(&key))
        .await
        .map_err(|_| Failure::Unavailable)?
        .map_err(storage_error)?
    {
        return Err(Failure::Conflict);
    }
    // 先按现有选版和已验签包预检，预览不会启动进程，也不产生持久切流命令。
    let unconfirmed = command.runtime(String::new());
    let view = runtime.preview_plugin_admin(&unconfirmed).await?;
    if view.plugin_id != command.plugin_id || view.revision != command.expected_revision {
        return Err(Failure::Conflict);
    }
    let challenge = confirmations.preview(&command, maintenance)?;
    let mut body = json!({
        "state": "confirmation_required", "action": command.action,
        "plugin_id": command.plugin_id, "revision": command.expected_revision,
        "target_version": command.target_version, "package_sha256": command.package_sha256,
        "confirmation_token": challenge.token.as_str(), "expires_at_unix_seconds": challenge.expires_at_unix_seconds,
    });
    if view.requires_state_migration {
        body["requires_state_migration"] = json!(true);
    }
    Ok(json_response(StatusCode::ACCEPTED, body))
}

pub(super) async fn confirm(
    store: SqliteStore,
    runtime: Option<PluginAdminHandle>,
    command: Command,
    digest: [u8; 32],
    mut claim: Result<Option<Claim>, Failure>,
    shutdown: Option<ShutdownSignal>,
) -> Result<Response, Failure> {
    let digest = hex::encode(digest);
    let expiry = claim
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .map(Claim::expires_at);
    let command_digest = intent(&command, &digest)
        .command_digest()
        .map_err(storage_error)?;
    let runtime_command = command.runtime(command_digest);
    // 同一许可覆盖确认意图、持久选版与终态回执。自动恢复只能在其前后发起发布。
    let permit = if let (Some(runtime), Some(deadline)) = (&runtime, expiry)
        && confirmation_is_current(expiry, shutdown.clone())
    {
        let permit = tokio::time::timeout_at(
            tokio::time::Instant::from_std(deadline),
            runtime.acquire_plugin_admin_permit(),
        )
        .await
        .map_err(|_| Failure::Conflict)?;
        // 用户预览和确认之间可能已切流，过期 revision 不得留下一个无法对账的意图。
        if confirmation_is_current(expiry, shutdown.clone()) {
            runtime.preview_plugin_admin(&runtime_command).await?;
        }
        Some(permit)
    } else {
        None
    };
    if let Some(runtime) = &runtime
        && permit.is_some()
        && command.expected_revision == 0
        && confirmation_is_current(expiry, shutdown.clone())
    {
        let history = {
            let store = store.clone();
            let plugin = command.plugin_id.clone();
            tokio::task::spawn_blocking(move || store.has_plugin_admin_history(&plugin))
                .await
                .map_err(|_| Failure::Unavailable)?
                .map_err(storage_error)?
        };
        if confirmation_is_current(expiry, shutdown.clone()) {
            // 首次切流前记录并核验 revision=0。恢复能区分原版本和已完成的新选版。
            runtime
                .prepare_plugin_admin_baseline(&runtime_command, !history)
                .await?;
        }
    }
    let may_admit = permit.is_some();
    let admission = {
        let store = store.clone();
        let command = command.clone();
        let digest = digest.clone();
        tokio::task::spawn_blocking(move || {
            store.begin_plugin_admin(intent(&command, &digest), || {
                may_admit && confirmation_is_current(expiry, shutdown)
            })
        })
        .await
        .map_err(|_| Failure::Unavailable)
        .and_then(|result| result.map_err(storage_error))
    };
    let admission = match admission {
        Err(Failure::Unavailable) if may_admit => {
            // 持久接纳可能已经提交。保留原选版证据，直到启动对账。
            if let Some(runtime) = &runtime {
                runtime.freeze_plugin_admin_automation();
            }
            return Err(Failure::InDoubt);
        }
        result => result?,
    };
    if let Ok(Some(claim)) = &mut claim {
        claim.consume();
    }
    match admission {
        PluginAdminAdmission::Replay(saved) => {
            let receipt: Applied = serde_json::from_str(&saved).map_err(|_| Failure::InDoubt)?;
            if receipt.state != "applied"
                || receipt.action != command.action
                || receipt.target_version != command.target_version
                || receipt.package_sha256 != command.package_sha256
                || !command.applies(&receipt.runtime)
            {
                return Err(Failure::InDoubt);
            }
            return Ok(json_response(StatusCode::ACCEPTED, receipt));
        }
        PluginAdminAdmission::Rejected(code) => return Err(rejection(&code)),
        PluginAdminAdmission::InDoubt if matches!(claim, Err(Failure::Busy)) => {
            return Err(Failure::Busy);
        }
        PluginAdminAdmission::InDoubt => {
            if may_admit && let Some(runtime) = &runtime {
                runtime.freeze_plugin_admin_automation();
            }
            return Err(Failure::InDoubt);
        }
        PluginAdminAdmission::ConfirmationRequired => {
            return Err(claim.err().unwrap_or(Failure::Conflict));
        }
        PluginAdminAdmission::New => {}
    }
    let runtime = runtime.ok_or(Failure::InDoubt)?;
    let result = apply_confirmed(store, runtime.as_ref(), command, digest, runtime_command).await;
    if matches!(&result, Err(Failure::InDoubt)) {
        // 在释放许可前阻止自动发布覆盖当前选版，保留足够证据供重启恢复。
        runtime.freeze_plugin_admin_automation();
    }
    drop(permit);
    result
}

async fn apply_confirmed(
    store: SqliteStore,
    runtime: &dyn PluginAdminAdapter,
    command: Command,
    digest: String,
    runtime_command: PluginAdminCommand,
) -> Result<Response, Failure> {
    let command_digest = runtime_command.command_digest.clone();
    let result = runtime.apply_plugin_admin(runtime_command).await;
    let status = match result {
        Ok(status) => status,
        Err(error) => {
            let failure = Failure::from(error);
            // 单独的 InDoubt 才允许保留未完成意图。其余错误由协调器保证未切流。
            let code = match failure {
                Failure::NotFound => "not_found",
                Failure::Conflict => "conflict",
                Failure::Denied => "denied",
                Failure::Unavailable => "unavailable",
                _ => return Err(Failure::InDoubt),
            };
            tokio::task::spawn_blocking(move || {
                store.reject_plugin_admin(intent(&command, &digest), code)
            })
            .await
            .map_err(|_| Failure::InDoubt)?
            .map_err(|_| Failure::InDoubt)?;
            return Err(rejection(code));
        }
    };
    let state_sha256 = status.state_sha256.clone();
    let migrated = state_sha256.is_some();
    let outcome = persist_applied(
        store,
        command,
        digest,
        RuntimeView::from(status),
        state_sha256,
    )
    .await;
    if migrated {
        runtime
            .settle_plugin_admin(&command_digest, outcome.is_ok())
            .await
            .map_err(|_| Failure::InDoubt)?;
    }
    outcome
}

async fn persist_applied(
    store: SqliteStore,
    command: Command,
    digest: String,
    status: RuntimeView,
    state_sha256: Option<String>,
) -> Result<Response, Failure> {
    if !command.applies(&status) {
        return Err(Failure::InDoubt);
    }
    let receipt = Applied {
        state: "applied".into(),
        action: command.action,
        target_version: command.target_version.clone(),
        package_sha256: command.package_sha256.clone(),
        runtime: status,
    };
    let json = serde_json::to_string(&receipt).map_err(|_| Failure::InDoubt)?;
    let revision = receipt.runtime.revision;
    tokio::task::spawn_blocking(move || {
        store.commit_plugin_admin_with_migration(
            intent(&command, &digest),
            &json,
            revision,
            state_sha256.as_deref(),
        )
    })
    .await
    .map_err(|_| Failure::InDoubt)?
    .map_err(|_| Failure::InDoubt)?;
    Ok(json_response(StatusCode::ACCEPTED, receipt))
}

fn confirmation_is_current(expiry: Option<Instant>, shutdown: Option<ShutdownSignal>) -> bool {
    expiry.is_some_and(|expiry| Instant::now() < expiry)
        && wait_for_shutdown(shutdown).now_or_never().is_none()
}

fn intent<'a>(command: &'a Command, digest: &'a str) -> PluginAdminIntent<'a> {
    let device_id = command.actor.split_once(':').map(|(_, device)| device);
    PluginAdminIntent {
        action: command.action.name(),
        plugin_id: &command.plugin_id,
        target_version: &command.target_version,
        package_sha256: &command.package_sha256,
        expected_revision: command.expected_revision,
        request_id: &command.request_id,
        idempotency_key: &command.idempotency_key,
        confirmation_digest: digest,
        // 当前单用户入口只给 local-user 的真实设备发放管理权限。
        subject_id: device_id.map_or("launcher", |_| "local-user"),
        device_id,
    }
}

fn rejection(code: &str) -> Failure {
    match code {
        "not_found" => Failure::NotFound,
        "conflict" => Failure::Conflict,
        "denied" => Failure::Denied,
        "unavailable" => Failure::RejectedUnavailable,
        _ => Failure::InDoubt,
    }
}

fn storage_error(error: StorageError) -> Failure {
    match error {
        StorageError::Conflict(_) | StorageError::DuplicateIdempotency => Failure::Conflict,
        StorageError::NotFound(_) => Failure::NotFound,
        _ => Failure::Unavailable,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin_admin/persistence/tests.rs"]
mod tests;
