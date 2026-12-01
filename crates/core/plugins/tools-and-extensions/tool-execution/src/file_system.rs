//! Internal filesystem caller used by tools after the caller's authorization checks.

use cordis_plugin_sdk::{Context, DispatchError, EventRouting};
use core_contracts::{
    CallContext, SessionId,
    fs::{
        FsEditIntent, FsEditOutcome, FsError, FsErrorCode, FsLiteralEdit, FsMutationOwner,
        FsObservation, FsTarget, FsTextRead, FsVersion, FsWriteIntent, FsWriteOutcome,
    },
};
use core_services::base::{
    FileSystemService, FsEditIntentEvent, FsIntentArgs, FsObservedArgs, FsObservedEvent,
    FsSessionEndedEvent, FsWriteIntentEvent,
};
use std::{path::Path, sync::Arc, time::Instant};

/// Resolve paths and apply the configured observation policy to authorized calls.
#[derive(Clone)]
pub struct FileSystemClient {
    context: Context,
    require_observation: bool,
}

impl FileSystemClient {
    pub fn new(context: Context, require_observation: bool) -> Self {
        Self {
            context: context.with_event_routing(EventRouting::GlobalOnly),
            require_observation,
        }
    }

    pub async fn read(
        &self,
        path: &Path,
        cwd: Option<&Path>,
        context: &CallContext,
    ) -> Result<FsTextRead, FsError> {
        let started_at = Instant::now();
        let (fs, target) = self.resolve(path, cwd, context).await?;
        let result = fs.read_text(&target, &context.cancellation_token).await;
        let completed_at = Instant::now();
        match &result {
            Ok(read) => self.observe(
                target,
                context,
                Some(FsObservation::Present {
                    version: read.version.clone(),
                }),
                started_at,
                completed_at,
            ),
            Err(error) if error.code == FsErrorCode::NotFound => self.observe(
                target,
                context,
                Some(FsObservation::Absent),
                started_at,
                completed_at,
            ),
            _ => {}
        }
        result
    }

    pub async fn write(
        &self,
        path: &Path,
        cwd: Option<&Path>,
        content: &str,
        context: &CallContext,
    ) -> Result<FsWriteOutcome, FsError> {
        let started_at = Instant::now();
        let (fs, target) = self.resolve(path, cwd, context).await?;
        let intent = if self.require_observation {
            self.context
                .waterfall::<FsWriteIntentEvent, _, _>(intent_args(&target, context), |_| {
                    std::future::ready(Ok(Err(policy_unavailable())))
                })
                .await
                .map_err(event_unavailable)??
        } else {
            FsWriteIntent::Unconditional
        };
        let result = fs
            .write_text(
                &target,
                content,
                intent,
                Some(context),
                &context.cancellation_token,
            )
            .await?;
        self.observe_write(target, context, result.version.as_ref(), started_at);
        Ok(result)
    }

    pub async fn edit(
        &self,
        path: &Path,
        cwd: Option<&Path>,
        edit: &FsLiteralEdit,
        context: &CallContext,
    ) -> Result<FsEditOutcome, FsError> {
        let started_at = Instant::now();
        let (fs, target) = self.resolve(path, cwd, context).await?;
        let intent = if self.require_observation {
            self.context
                .waterfall::<FsEditIntentEvent, _, _>(intent_args(&target, context), |_| {
                    std::future::ready(Ok(Err(policy_unavailable())))
                })
                .await
                .map_err(event_unavailable)??
        } else {
            FsEditIntent::Unconditional
        };
        let result = fs
            .edit_text(
                &target,
                edit,
                intent,
                Some(context),
                &context.cancellation_token,
            )
            .await?;
        self.observe_write(target, context, result.version.as_ref(), started_at);
        Ok(result)
    }

    pub fn session_ended(&self, session: SessionId) -> Result<(), FsError> {
        self.context
            .emit::<FsSessionEndedEvent>(session)
            .map_err(event_unavailable)
    }

    async fn resolve(
        &self,
        path: &Path,
        cwd: Option<&Path>,
        context: &CallContext,
    ) -> Result<(Arc<FileSystemService>, FsTarget), FsError> {
        let fs = self
            .context
            .lookup_service::<FileSystemService>()
            .map_err(|error| {
                FsError::with_cause(
                    FsErrorCode::Unavailable,
                    "filesystem provider is unavailable",
                    error,
                )
            })?;
        let target = fs.resolve(path, cwd, &context.cancellation_token).await?;
        Ok((fs, target))
    }

    fn observe_write(
        &self,
        target: FsTarget,
        context: &CallContext,
        version: Option<&FsVersion>,
        started_at: Instant,
    ) {
        self.observe(
            target,
            context,
            version
                .cloned()
                .map(|version| FsObservation::Present { version }),
            started_at,
            Instant::now(),
        );
    }

    fn observe(
        &self,
        target: FsTarget,
        context: &CallContext,
        observation: Option<FsObservation>,
        started_at: Instant,
        completed_at: Instant,
    ) {
        if self.require_observation
            && self
                .context
                .emit::<FsObservedEvent>(FsObservedArgs {
                    target,
                    owner: FsMutationOwner::from_call(context),
                    observation,
                    started_at,
                    completed_at,
                })
                .is_err()
        {
            tracing::warn!(target: "codeagent_observability", "filesystem result could not be recorded as observed");
        }
    }
}

fn intent_args(target: &FsTarget, context: &CallContext) -> FsIntentArgs {
    FsIntentArgs {
        target: target.clone(),
        owner: FsMutationOwner::from_call(context),
    }
}

fn policy_unavailable() -> FsError {
    FsError::new(
        FsErrorCode::Unavailable,
        "required filesystem observation policy is unavailable",
    )
}

fn event_unavailable(error: DispatchError) -> FsError {
    FsError::with_cause(
        FsErrorCode::Unavailable,
        "filesystem event dispatch failed",
        error,
    )
}
