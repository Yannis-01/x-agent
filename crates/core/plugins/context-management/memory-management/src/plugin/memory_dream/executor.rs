//! Production dream executor backed by `SubagentService`.
//!
//! TODO(memory-phase3-external: SubagentService 缺少 fork 的 skipTranscript/clearSessionContext 参数、
//! 工具 schema defer_loading 字段与 refreshTools 回调、运行时 canUseTool 权限回调)：
//! AR-DREAM-D01/D02。当前优先 SilentFork（max_turns=5、ToolPolicy 白名单、system_prompt），父会话
//! 非交互或 fork 不可用时降级 Sync；解除需 subagent/agent-runtime 契约扩展并暴露回调。

use std::{sync::Arc, time::Duration};

use agent_runtime_contracts::execution_and_scheduling::ToolPolicy;
use context_management_contracts::memory::{EXTRACTOR_ALLOWED_TOOL_NAMES, MemoryError};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::{BoxFuture, SessionId};
use subagent_contracts::SubagentService;
use subagent_contracts::subagent::{
    CallerContext, DispatchInput, DispatchResult, RunMode, SilentForkResult, SubagentStatus,
};

use crate::memory_dream::{DreamExecutionOutcome, DreamExecutor, DreamRequest};

const DREAM_SYSTEM_PROMPT: &str = "You are a memory consolidation agent. Follow the five-phase consolidation instructions, never hard-delete memory files, archive obsolete entries under .archived/<category>/, and preserve frontmatter type/layer fields.";

/// Production dream executor backed by `SubagentService`.
pub struct SubagentDreamExecutor {
    pub subagent: Arc<SubagentService>,
    pub sessions: Option<Arc<SessionService>>,
}

impl SubagentDreamExecutor {
    fn dispatch_input(&self, request: &DreamRequest, run_mode: RunMode) -> DispatchInput {
        let cwd = self.sessions.as_ref().and_then(|sessions| {
            sessions
                .api
                .get_cwd(&SessionId::from(request.session_id.clone()))
                .ok()
        });
        DispatchInput {
            description: "Consolidate memory (dream)".into(),
            task_prompt: request.prompt.clone(),
            agent_type: None,
            run_mode: Some(run_mode),
            register_name: None,
            isolation: None,
            model: None,
            permission_mode: None,
            cwd,
            max_turns: Some(5_u32),
            system_prompt: Some(DREAM_SYSTEM_PROMPT.to_owned()),
            tool_policy: Some(ToolPolicy {
                allow: Some(
                    EXTRACTOR_ALLOWED_TOOL_NAMES
                        .iter()
                        .map(|name| (*name).to_owned())
                        .collect(),
                ),
                deny: Vec::new(),
                allow_background: Some(false),
            }),
            tool_call: None,
        }
    }

    async fn run_sync(
        &self,
        request: &DreamRequest,
        caller: CallerContext,
        base_input: DispatchInput,
    ) -> Result<DreamExecutionOutcome, MemoryError> {
        let input = DispatchInput {
            run_mode: Some(RunMode::Sync),
            ..base_input
        };
        match tokio::time::timeout(
            Duration::from_millis(crate::memory_dream::config::DREAM_FORK_TIMEOUT_MS),
            self.subagent.subagent.dispatch(input, caller),
        )
        .await
        {
            Ok(Ok(DispatchResult::Sync(result))) => Ok(DreamExecutionOutcome {
                summary: result.content,
                turns: Vec::new(),
                tool_use_count: result.tool_calls,
                files_touched: Vec::new(),
            }),
            Ok(Ok(_)) => Ok(DreamExecutionOutcome::default()),
            Ok(Err(error)) => Err(MemoryError::Internal(error.code().to_owned())),
            Err(_) => {
                let _ = request;
                Err(MemoryError::Internal("dream idle timeout".into()))
            }
        }
    }

    async fn finish_silent(
        &self,
        caller: &CallerContext,
        session: &SessionId,
        agent_id: core_contracts::AgentId,
    ) -> Result<DreamExecutionOutcome, MemoryError> {
        let timeout_ms = crate::memory_dream::config::DREAM_FORK_TIMEOUT_MS;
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
                    Err(MemoryError::Internal("dream fork failed".into()))
                } else {
                    Ok(DreamExecutionOutcome::default())
                }
            }
            Ok(Err(_)) | Err(_) => {
                let _ = self.subagent.subagent.terminate(caller, &agent_id).await;
                Err(MemoryError::Internal("dream idle timeout".into()))
            }
        }
    }
}

impl DreamExecutor for SubagentDreamExecutor {
    fn consolidate<'a>(
        &'a self,
        request: DreamRequest,
    ) -> BoxFuture<'a, Result<DreamExecutionOutcome, MemoryError>> {
        Box::pin(async move {
            let session = SessionId::from(request.session_id.clone());
            let caller = CallerContext {
                session_id: session.clone(),
                agent_id: core_contracts::AgentId::from(request.session_id.clone()),
                agent_type: None,
            };
            let base_input = self.dispatch_input(&request, RunMode::SilentFork);
            let dispatch = tokio::time::timeout(
                Duration::from_millis(crate::memory_dream::config::DREAM_FORK_TIMEOUT_MS),
                self.subagent
                    .subagent
                    .dispatch(base_input.clone(), caller.clone()),
            )
            .await;
            match dispatch {
                Ok(Ok(DispatchResult::SilentFork(SilentForkResult { agent_id }))) => {
                    self.finish_silent(&caller, &session, agent_id).await
                }
                Ok(Ok(_)) | Ok(Err(_)) | Err(_) => {
                    self.run_sync(&request, caller, base_input).await
                }
            }
        })
    }
}
