//! Production dream executor backed by `SubagentService`.
//!
//! TODO(memory-external: SubagentService 缺少 fork 的 skipTranscript/clearSessionContext 参数、
//! 工具 schema defer_loading 字段与 refreshTools 回调、运行时 canUseTool 权限回调)：
//! AR-DREAM-D01/D02。当前优先继承型静默派发（`RunMode::Fork` + `silent`，max_turns=5、ToolPolicy
//! 白名单、system_prompt），父会话非交互或 fork 不可用时降级 Sync；解除需 subagent/agent-runtime
//! 契约扩展并暴露回调。

use std::{collections::HashSet, sync::Arc, time::Duration};

use agent_runtime_contracts::execution_and_scheduling::ToolPolicy;
use context_management_contracts::memory::{EXTRACTOR_ALLOWED_TOOL_NAMES, MemoryError};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{Message, MessageBlock, MessageExt};
use context_management_contracts::{BoxFuture, SessionId};
use subagent_contracts::SubagentService;
use subagent_contracts::subagent::{
    CallerContext, DispatchInput, DispatchResult, RunMode, SubagentStatus,
};

use crate::memory_dream::{DreamExecutionOutcome, DreamExecutor, DreamRequest};
use crate::memory_extraction::{ExtractionKind, append_extraction_marker, extraction_marker};

const DREAM_SYSTEM_PROMPT: &str = "You are a memory consolidation agent. Follow the five-phase consolidation instructions, never hard-delete memory files, archive obsolete entries under .archived/<category>/, and preserve frontmatter type/layer fields.";

fn tool_use_ids(messages: &[Message]) -> HashSet<String> {
    messages
        .iter()
        .flat_map(MessageExt::blocks)
        .filter_map(|block| match block {
            MessageBlock::ToolUse { id, .. } => Some(id.as_str().to_owned()),
            _ => None,
        })
        .collect()
}

fn session_tool_use_ids(
    sessions: &SessionService,
    session_id: &SessionId,
) -> Option<HashSet<String>> {
    let view = sessions.api.get_session_messages(session_id, None).ok()?;
    Some(tool_use_ids(&view.messages))
}

fn count_new_tool_uses(child: &HashSet<String>, parent: &HashSet<String>) -> u32 {
    u32::try_from(child.difference(parent).count()).unwrap_or(u32::MAX)
}

/// Best-effort termination of an in-flight silent fork when the dream task
/// future is cancelled before the fork reaches a terminal state.
struct SilentForkGuard {
    subagent: Arc<SubagentService>,
    caller: CallerContext,
    agent_id: Option<core_contracts::AgentId>,
}

impl SilentForkGuard {
    fn disarm(&mut self) {
        self.agent_id = None;
    }
}

impl Drop for SilentForkGuard {
    fn drop(&mut self) {
        let Some(agent_id) = self.agent_id.take() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let subagent = Arc::clone(&self.subagent);
        let caller = self.caller.clone();
        handle.spawn(async move {
            let _ = subagent.subagent.terminate(&caller, &agent_id).await;
        });
    }
}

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
        let workspace_dir = cwd
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        let marker = extraction_marker(ExtractionKind::Dream, &request.memory_dir, &workspace_dir);
        DispatchInput {
            description: "Consolidate memory (dream)".into(),
            task_prompt: append_extraction_marker(&request.prompt, &marker),
            agent_type: None,
            run_mode: Some(run_mode),
            silent: None,
            isolation: None,
            model: None,
            permission_mode: None,
            cwd,
            max_turns: Some(5_u32),
            system_prompt: Some(append_extraction_marker(DREAM_SYSTEM_PROMPT, &marker)),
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
            extra: None,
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
            silent: None,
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
        parent_baseline: Option<HashSet<String>>,
    ) -> Result<DreamExecutionOutcome, MemoryError> {
        let mut guard = SilentForkGuard {
            subagent: Arc::clone(&self.subagent),
            caller: caller.clone(),
            agent_id: Some(agent_id.clone()),
        };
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
                guard.disarm();
                if results
                    .first()
                    .is_some_and(|item| item.status == SubagentStatus::Failed)
                {
                    Err(MemoryError::Internal("dream fork failed".into()))
                } else {
                    let summary = results.first().and_then(|item| item.summary.clone());
                    let tool_use_count = self.silent_tool_uses(session, &agent_id, parent_baseline);
                    Ok(DreamExecutionOutcome {
                        summary,
                        turns: Vec::new(),
                        tool_use_count,
                        files_touched: Vec::new(),
                    })
                }
            }
            Ok(Err(_)) | Err(_) => {
                guard.disarm();
                let _ = self.subagent.subagent.terminate(caller, &agent_id).await;
                Err(MemoryError::Internal("dream idle timeout".into()))
            }
        }
    }

    fn silent_tool_uses(
        &self,
        parent_session: &SessionId,
        agent_id: &core_contracts::AgentId,
        parent_baseline: Option<HashSet<String>>,
    ) -> u32 {
        let Some(sessions) = self.sessions.as_deref() else {
            return 0_u32;
        };
        let child_session = SessionId::from(agent_id.to_string());
        let Some(child_ids) = session_tool_use_ids(sessions, &child_session) else {
            return 0_u32;
        };
        let mut parent_ids = parent_baseline.unwrap_or_default();
        if let Some(current) = session_tool_use_ids(sessions, parent_session) {
            parent_ids.extend(current);
        }
        count_new_tool_uses(&child_ids, &parent_ids)
    }
}

impl DreamExecutor for SubagentDreamExecutor {
    fn consolidate<'a>(
        &'a self,
        request: DreamRequest,
    ) -> BoxFuture<'a, Result<DreamExecutionOutcome, MemoryError>> {
        Box::pin(async move {
            let session = SessionId::from(request.session_id.clone());
            let parent_baseline = self
                .sessions
                .as_deref()
                .and_then(|sessions| session_tool_use_ids(sessions, &session));
            let caller = CallerContext {
                session_id: session.clone(),
                agent_id: core_contracts::AgentId::from(request.session_id.clone()),
                agent_type: None,
            };
            let mut base_input = self.dispatch_input(&request, RunMode::Fork);
            // 静默继承型 fork：与原来的静默 fork 同一口径，异步受理、不落盘、不登记任务。
            base_input.silent = Some(true);
            let dispatch = tokio::time::timeout(
                Duration::from_millis(crate::memory_dream::config::DREAM_FORK_TIMEOUT_MS),
                self.subagent
                    .subagent
                    .dispatch(base_input.clone(), caller.clone()),
            )
            .await;
            match dispatch {
                Ok(Ok(DispatchResult::Inherited(inherited))) if inherited.task_id.is_none() => {
                    self.finish_silent(&caller, &session, inherited.agent_id, parent_baseline)
                        .await
                }
                Ok(Ok(_)) | Ok(Err(_)) | Err(_) => {
                    self.run_sync(&request, caller, base_input).await
                }
            }
        })
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/memory_dream/executor/tests.rs"]
mod tests;
