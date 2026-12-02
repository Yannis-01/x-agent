//! 将查询、恢复和首次创建编排成一次会话准备。

use core_contracts::{SessionId, execution_and_scheduling::*};
use core_services::execution_and_scheduling::*;
use std::{collections::HashSet, sync::Mutex};

/// 在本进程记录已创建的会话；释放 Agent 实例后仍可复用会话身份。
#[derive(Default)]
pub struct InMemorySession {
    sessions: Mutex<HashSet<SessionId>>,
}
impl SessionDelegate for InMemorySession {
    async fn query_session(
        &self,
        input: SessionQueryInput,
    ) -> Result<Option<SessionData>, SessionDelegateError> {
        Ok(self
            .sessions
            .lock()
            .unwrap()
            .contains(&input.session_id)
            .then_some(SessionData {
                session_id: input.session_id,
                exists: true,
                in_memory: true,
            }))
    }
    async fn create_session(
        &self,
        input: SessionCreateInput,
    ) -> Result<SessionData, SessionDelegateError> {
        if !self
            .sessions
            .lock()
            .unwrap()
            .insert(input.session_id.clone())
        {
            return Err(SessionDelegateError::AlreadyExists);
        }
        Ok(SessionData {
            session_id: input.session_id,
            exists: true,
            in_memory: true,
        })
    }
    async fn resume_session(
        &self,
        input: SessionResumeInput,
    ) -> Result<SessionData, SessionDelegateError> {
        self.query_session(SessionQueryInput {
            session_id: input.session_id,
        })
        .await?
        .ok_or(SessionDelegateError::NotFound)
    }
}
/// 已加载的会话可直接复用；并发创建冲突时转为恢复一次，已有实例遇到会话缺失则报错。
pub(super) async fn prepare<S: SessionDelegate>(
    delegate: &S,
    request: &RunAgentRequest,
    new_instance: bool,
) -> Result<(), AgentError> {
    let id = &request.session_id;
    let presence = delegate
        .query_session(SessionQueryInput {
            session_id: id.clone(),
        })
        .await
        .map_err(|_| AgentError::SessionUnavailable)?;
    if let Some(session) = presence.filter(|session| session.exists) {
        if session.session_id != *id {
            return Err(AgentError::SessionLoadFailed);
        }
        if session.in_memory {
            return Ok(());
        }
    } else {
        if !new_instance {
            return Err(AgentError::SessionNotFound);
        }
        match delegate
            .create_session(SessionCreateInput {
                session_id: id.clone(),
            })
            .await
        {
            Ok(data) if data.exists && data.session_id == *id => return Ok(()),
            Err(SessionDelegateError::AlreadyExists) => {}
            _ => return Err(AgentError::SessionCreateFailed),
        }
    }
    let result = delegate
        .resume_session(SessionResumeInput {
            session_id: id.clone(),
        })
        .await
        .map_err(|err| match err {
            SessionDelegateError::NotFound => AgentError::SessionNotFound,
            _ => AgentError::SessionLoadFailed,
        })?;
    if result.exists && result.session_id == *id {
        Ok(())
    } else {
        Err(AgentError::SessionLoadFailed)
    }
}
