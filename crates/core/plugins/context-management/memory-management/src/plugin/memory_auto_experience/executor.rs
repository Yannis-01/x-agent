//! Production experience extractor backed by `SubagentService`.
//!
//! 优先继承型静默派发（`RunMode::Fork` + `silent`，max_turns=5、ToolPolicy 白名单、cwd、
//! system_prompt），父会话非交互或 fork 不可用时降级 Sync；提示词携带内部标记，由 memory 插件
//! 在子会话事件中清理继承历史并执行运行时工具门控，输出路径经 `sanitize_written_paths` 过滤
//! 且每个会话最多接受一条经验。

use std::{path::PathBuf, sync::Arc, time::Duration};

use agent_runtime_contracts::execution_and_scheduling::ToolPolicy;
use context_management_contracts::memory::MemoryError;
use context_management_contracts::{BoxFuture, SessionId};
use subagent_contracts::SubagentService;
use subagent_contracts::subagent::{
    CallerContext, DispatchInput, DispatchResult, RunMode, SubagentStatus,
};

use crate::memory_auto_experience::{
    ExperienceExecutor, ExperienceExtractionOutcome, ExperienceExtractionRequest,
    experience_system_prompt, sanitize_written_paths, snapshot_experience_files,
};
use crate::memory_extraction::{ExtractionKind, append_extraction_marker, extraction_marker};

/// Production experience executor backed by `SubagentService`.
pub struct SubagentExperienceExecutor {
    pub subagent: Arc<SubagentService>,
}

impl SubagentExperienceExecutor {
    fn dispatch_input(
        &self,
        request: &ExperienceExtractionRequest,
        run_mode: RunMode,
    ) -> DispatchInput {
        let marker = extraction_marker(
            ExtractionKind::Experience,
            &request.memory_dir,
            &request.directory,
        );
        DispatchInput {
            description: "Extract experience memory".into(),
            task_prompt: append_extraction_marker(&request.prompt, &marker),
            agent_type: None,
            run_mode: Some(run_mode),
            silent: None,
            isolation: None,
            model: None,
            permission_mode: None,
            cwd: Some(PathBuf::from(&request.directory)),
            max_turns: Some(request.max_turns),
            system_prompt: Some(append_extraction_marker(
                &experience_system_prompt(&request.memory_dir),
                &marker,
            )),
            tool_policy: Some(ToolPolicy {
                allow: Some(request.allowed_tools.clone()),
                deny: Vec::new(),
                allow_background: Some(false),
            }),
            extra: None,
            tool_call: None,
        }
    }

    async fn dispatch_with_timeout(
        &self,
        request: &ExperienceExtractionRequest,
        caller: CallerContext,
        input: DispatchInput,
    ) -> Result<DispatchResult, MemoryError> {
        let timeout_ms = u64::try_from(request.idle_timeout_ms.max(1_i64)).unwrap_or(u64::MAX);
        tokio::time::timeout(
            Duration::from_millis(timeout_ms),
            self.subagent.subagent.dispatch(input, caller),
        )
        .await
        .map_err(|_| MemoryError::Internal("fork idle timeout".into()))?
        .map_err(|error| MemoryError::Internal(error.code().to_owned()))
    }

    async fn finish_silent(
        &self,
        request: &ExperienceExtractionRequest,
        caller: &CallerContext,
        session: &SessionId,
        agent_id: core_contracts::AgentId,
    ) -> Result<ExperienceExtractionOutcome, MemoryError> {
        let timeout_ms = u64::try_from(request.idle_timeout_ms.max(1_i64)).unwrap_or(u64::MAX);
        let wait = tokio::time::timeout(
            Duration::from_millis(timeout_ms),
            self.subagent.subagent.wait_subagents(
                session,
                std::slice::from_ref(&agent_id),
                Some(Duration::from_millis(timeout_ms)),
            ),
        )
        .await;
        match wait {
            Ok(Ok(results)) => {
                if results
                    .first()
                    .is_some_and(|item| item.status == SubagentStatus::Failed)
                {
                    Err(MemoryError::Internal("fork failed".into()))
                } else {
                    Ok(ExperienceExtractionOutcome::default())
                }
            }
            Ok(Err(_)) | Err(_) => {
                let _ = self.subagent.subagent.terminate(caller, &agent_id).await;
                Err(MemoryError::Internal("fork idle timeout".into()))
            }
        }
    }

    async fn run_sync(
        &self,
        request: &ExperienceExtractionRequest,
        caller: CallerContext,
        base_input: DispatchInput,
    ) -> Result<ExperienceExtractionOutcome, MemoryError> {
        let input = DispatchInput {
            run_mode: Some(RunMode::Sync),
            silent: None,
            ..base_input
        };
        let timeout_ms = u64::try_from(request.idle_timeout_ms.max(1_i64)).unwrap_or(u64::MAX);
        match tokio::time::timeout(
            Duration::from_millis(timeout_ms),
            self.subagent.subagent.dispatch(input, caller),
        )
        .await
        {
            Ok(Ok(_)) => Ok(ExperienceExtractionOutcome::default()),
            Ok(Err(error)) => Err(MemoryError::Internal(error.code().to_owned())),
            Err(_) => Err(MemoryError::Internal("fork idle timeout".into())),
        }
    }

    fn merge_outcome(
        &self,
        request: &ExperienceExtractionRequest,
        before: &[String],
        outcome: ExperienceExtractionOutcome,
    ) -> ExperienceExtractionOutcome {
        let after = snapshot_experience_files(&request.memory_dir);
        let mut written: Vec<String> = after
            .into_iter()
            .filter(|name| !before.iter().any(|previous| previous == name))
            .collect();
        written.extend(sanitize_written_paths(
            &outcome.written_files,
            &request.memory_dir,
        ));
        written.sort();
        written.dedup();
        crate::memory_auto_experience::coordinator::enforce_experience_cap(
            &request.memory_dir,
            before,
            &mut written,
        );
        ExperienceExtractionOutcome {
            written_files: written,
            summary: outcome.summary,
        }
    }
}

impl ExperienceExecutor for SubagentExperienceExecutor {
    fn extract<'a>(
        &'a self,
        request: ExperienceExtractionRequest,
    ) -> BoxFuture<'a, Result<ExperienceExtractionOutcome, MemoryError>> {
        Box::pin(async move {
            let session = SessionId::from(request.session_id.clone());
            let caller = CallerContext {
                session_id: session.clone(),
                agent_id: core_contracts::AgentId::from(request.session_id.clone()),
                agent_type: None,
            };
            let mut base_input = self.dispatch_input(&request, RunMode::Fork);
            // 静默继承型 fork：与原来的静默 fork 同一口径，异步受理、不落盘、不登记任务。
            base_input.silent = Some(true);
            let before = snapshot_experience_files(&request.memory_dir);
            let result = match self
                .dispatch_with_timeout(&request, caller.clone(), base_input.clone())
                .await
            {
                Ok(DispatchResult::Inherited(inherited)) if inherited.task_id.is_none() => {
                    self.finish_silent(&request, &caller, &session, inherited.agent_id)
                        .await
                }
                Ok(_) | Err(_) => self.run_sync(&request, caller, base_input).await,
            };
            let outcome = result?;
            Ok(self.merge_outcome(&request, &before, outcome))
        })
    }
}
