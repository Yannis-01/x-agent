//! Internal search process ownership over the shared Subprocess port.
//! No process creation or FileStore dependency is hidden behind this helper.
use cordis_plugin_sdk::GenerationCancellation;
use core_contracts::CancellationToken;
use std::{
    ffi::OsString,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use subprocess_contracts::{
    SubprocessEnvironment, SubprocessError, SubprocessExecutor, SubprocessExecutorService,
    SubprocessHandle, SubprocessOutcome, SubprocessOutputMode, SubprocessSpec, SubprocessStdin,
};
use tool_execution_contracts::*;

pub(crate) struct SearchProcess<'a> {
    pub subprocess: &'a SubprocessExecutorService,
    pub program: &'a std::ffi::OsStr,
    /// The environment the host gave the search engine. The environment
    /// contributors of the call are applied over it before any spawn.
    pub env: SubprocessEnvironment,
    pub cwd: PathBuf,
    pub args: Vec<OsString>,
    pub context: &'a ToolCallContext,
    pub generation: &'a GenerationCancellation,
    pub deadline: Instant,
    pub grace: Duration,
    pub output_limit: usize,
}
fn failure(error: impl std::fmt::Display) -> ToolRuntimeError {
    ToolRuntimeError::Execution {
        detail: format!("search engine: {error}"),
    }
}
pub(crate) fn active(
    context: &ToolCallContext,
    generation: &GenerationCancellation,
    deadline: Instant,
) -> Result<(), ToolRuntimeError> {
    if generation.is_cancelled() {
        return Err(ToolRuntimeError::Unavailable);
    }
    if context.request().is_cancelled() {
        return Err(ToolRuntimeError::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(ToolRuntimeError::Timeout);
    }
    Ok(())
}
pub(crate) async fn stopped(
    context: &ToolCallContext,
    generation: &GenerationCancellation,
    deadline: Instant,
) -> ToolRuntimeError {
    loop {
        if let Err(error) = active(context, generation, deadline) {
            return error;
        }
        tokio::select! {
            _ = generation.cancelled() => return ToolRuntimeError::Unavailable,
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => return ToolRuntimeError::Timeout,
            _ = tokio::time::sleep(Duration::from_millis(2)) => {},
        }
    }
}
struct StopOnDrop(CancellationToken);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub(crate) async fn run(request: SearchProcess<'_>) -> Result<SubprocessOutcome, ToolRuntimeError> {
    let deadline = request.deadline.min(request.context.request().deadline);
    active(request.context, request.generation, deadline)?;
    let env =
        tool_execution_contracts::apply_environment(request.context.environment(), &request.env);
    let resolving = request.subprocess.resolve_executable(request.program, &env);
    let program = {
        let resolving = resolving;
        tokio::pin!(resolving);
        tokio::select! {
            biased;
            error = stopped(request.context, request.generation, deadline) => return Err(error),
            result = &mut resolving => result.map_err(|error| match error {
                SubprocessError::Unavailable | SubprocessError::ExecutableNotFound { .. } => ToolRuntimeError::Unavailable,
                error => failure(error),
            })?,
        }
    };
    active(request.context, request.generation, deadline)?;
    let stop = CancellationToken::new();
    let _on_drop = StopOnDrop(stop.clone());
    let process: Arc<dyn SubprocessHandle> = request
        .subprocess
        .spawn(SubprocessSpec {
            program,
            args: request.args,
            cwd: request.cwd,
            env,
            stdin: SubprocessStdin::Ignore,
            stdout: SubprocessOutputMode::Capture {
                max_bytes: request.output_limit,
            },
            stderr: SubprocessOutputMode::Capture {
                max_bytes: request.output_limit,
            },
            merge_output: false,
            termination_grace: request.grace,
            cancellation: stop.clone(),
            on_output: None,
        })
        .map_err(failure)?;
    let waiting = process.wait();
    tokio::pin!(waiting);
    let result = tokio::select! {
        biased;
        result = &mut waiting => result.map_err(failure)?,
        error = stopped(request.context, request.generation, deadline) => {
            stop.cancel();
            // Keep the real waiter until its process-range receipt. Operation
            // errors remain errors; they never prove native resource release.
            waiting.await.map_err(failure)?;
            return Err(error);
        }
    };
    Ok(result)
}
