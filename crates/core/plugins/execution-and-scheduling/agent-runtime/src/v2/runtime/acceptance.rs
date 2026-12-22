//! 首次受理时冻结配置并登记 waiter，后续调度不重复写入恢复日志。
use super::*;
use crate::v2::queue::{AcceptedInput, PromptData};
use core_runtime_services::http_server::RequestPrincipal;
use session_state_contracts::{
    EnqueueRequest, PromptMode, WorkDisplay, WorkKind, WorkPayload, WorkSource,
};

/// 从宿主已鉴权的身份构造分区内的主体键。
pub(super) fn principal_key(principal: &Option<RequestPrincipal>) -> String {
    match principal {
        Some(RequestPrincipal::Device { owner_id }) => format!("device:{owner_id}"),
        _ => "launcher".into(),
    }
}

impl<H: LoopHandle + 'static> AgentInstance<H> {
    /// Create、Join 与 Live 共用入口，创建者在实例发布后才驱动调度。
    pub(super) fn admit_client_input(
        &self,
        prompt: Prompt,
        kind: QueueKind,
        is_mute: Option<bool>,
        limits: LoopLimits,
        requested: Option<&AgentOptions>,
        publish: impl FnOnce() -> Result<(), AgentError>,
    ) -> Result<RunAgentReceipt, AgentError> {
        let _serial = self.serial.lock().unwrap();
        let claim = core_runtime_services::recovery::current_claim();
        let principal = core_runtime_services::llm::model_route_principal();
        let (options, sequence) = {
            let mut state = self.state.lock().unwrap();
            state.ensure_accepting()?;
            let options = if let Some(requested) = requested {
                use core_runtime_services::llm::profiles::PROFILE_IDENTITY;
                if state.active_run.is_some()
                    && requested.extras.get(PROFILE_IDENTITY)
                        != state.options.extras.get(PROFILE_IDENTITY)
                {
                    return Err(AgentError::AgentOptionsConflict);
                }
                admission::merge_options(&state.options, requested)?
            } else {
                state.options.clone()
            };
            state.next_submission_seq += 1;
            (options, state.next_submission_seq)
        };
        let instance_id = self.identity.agent_instance_id.clone();
        let submission_id = claim
            .as_ref()
            .map(|key| key.submission_id.clone())
            .unwrap_or_else(|| SubmissionId::new(format!("{instance_id}-s{sequence}")));
        // 调用方可以声明静音；任务通知继续按原有提交标识静音。
        let is_mute = is_mute == Some(true)
            || (claim.is_some()
                && core_runtime_services::recovery::is_notification(submission_id.as_str()));
        let data = Arc::new(PromptData {
            incoming: agent_observation::incoming(),
            source: if is_mute {
                WorkSource::Internal
            } else {
                WorkSource::Client
            },
            options: options.clone(),
            submission_id: submission_id.clone(),
            kind,
            sequence,
            is_mute,
            prompt,
            origin: InputOrigin::User,
            limits,
            principal: principal.clone(),
        });
        let position = self.admit(data, claim.as_ref(), false)?;
        let mut state = self.state.lock().unwrap();
        state.options = options;
        state.principal = principal;
        drop(state);
        // 从首项成功入队到代次发布都持有会话串行权。撤销结算不会观察到半发布状态。
        if let Err(error) = publish() {
            self.withdraw_unpublished(&submission_id);
            return Err(error);
        }
        self.drive_or_fault();
        // 仍持有会话串行权。只有本次提交实际成为 Run 首项才返回该 Run 的标识。
        let state = self.state.lock().unwrap();
        let disposition = match &state.active_run {
            Some(run) if run.submission_id == submission_id => RunDisposition::Started {
                run_id: run.run_id.clone(),
            },
            _ => RunDisposition::Queued { position },
        };
        Ok(RunAgentReceipt {
            instance_id,
            submission_id,
            disposition,
        })
    }

    /// 可信通知继承主会话身份。只有开放的 Run 可绕过队列直接接收。
    pub(super) fn accept_muted_input(
        &self,
        prompt: Prompt,
        submission_id: SubmissionId,
    ) -> Result<(), AgentError> {
        let _serial = self.serial.lock().unwrap();
        let (data, direct) = {
            let mut state = self.state.lock().unwrap();
            state.ensure_accepting()?;
            if state.notifications.contains(&submission_id) {
                return Ok(());
            }
            state.next_submission_seq += 1;
            let (options, principal, direct) = match &state.active_run {
                Some(run) => (
                    run.options.clone(),
                    run.principal.clone(),
                    run.accepts_input(),
                ),
                None => (state.options.clone(), state.principal.clone(), false),
            };
            (
                Arc::new(PromptData {
                    incoming: None,
                    source: WorkSource::Internal,
                    options,
                    submission_id: submission_id.clone(),
                    kind: QueueKind::Followup,
                    sequence: state.next_submission_seq,
                    is_mute: true,
                    prompt,
                    origin: InputOrigin::User,
                    limits: LoopLimits::default(),
                    principal,
                }),
                direct,
            )
        };
        self.admit(data, None, direct)?;
        self.state
            .lock()
            .unwrap()
            .notifications
            .insert(submission_id);
        if !direct {
            self.drive_or_fault();
        }
        Ok(())
    }

    /// 检查容量，落账一次，随后原子提交到队列或交给当前 Run。
    fn admit(
        &self,
        data: Arc<PromptData>,
        claim: Option<&RecoveryKey>,
        direct: bool,
    ) -> Result<usize, AgentError> {
        let sid = &self.session_id;
        let id = data.submission_id.clone();
        let queued = queue_api::call(&self.ctx, |api| api.list(sid))?
            .items
            .into_iter()
            .filter(|item| {
                item.kind == WorkKind::Prompt && item.source == data.source && !item.consumed
            })
            .count();
        // 已直投的内部输入保留独立名额，错过末轮时可以原样转入 FIFO。
        let reserved = if data.source == WorkSource::Internal {
            let state = self.state.lock().unwrap();
            state
                .steer
                .iter()
                .chain(state.active_run.iter().flat_map(|run| run.in_flight.iter()))
                .filter(|input| input.work_token.is_none())
                .count()
        } else {
            0
        };
        if queued + reserved >= self.runtime_config.max_pending_inputs {
            return Err(AgentError::QueueFull);
        }
        recovery::admit(
            &self.ctx,
            RunAgentRequest {
                session_id: sid.clone(),
                prompt: data.prompt.clone(),
                agent_options: data.options.clone(),
                steer: Some(data.kind == QueueKind::Steer),
                limits: data.limits.clone(),
                is_mute: Some(data.is_mute),
            },
            &id,
            data.is_mute,
            claim,
        )?;
        self.state
            .lock()
            .unwrap()
            .report_waiters
            .insert(id.clone(), watch::channel(None).0);
        if direct {
            self.state.lock().unwrap().steer.push(AcceptedInput {
                data,
                work_token: None,
            });
            return Ok(0);
        }
        let result = self.enqueue(data);
        if result.is_err() {
            self.state.lock().unwrap().report_waiters.remove(&id);
            if recovery::checkpoint(&self.ctx, sid, &id, None, RecoveryPhase::Cancelled).is_err() {
                self.fault(AgentError::SessionUnavailable);
                return Err(AgentError::SessionUnavailable);
            }
        }
        result
    }

    /// 受理顺序以 State 提交为准，直接注入的内部消息错过末轮时也经此交接。
    pub(super) fn enqueue(&self, data: Arc<PromptData>) -> Result<usize, AgentError> {
        agent_telemetry::event!(
            Debug,
            "runtime_prompt_enqueued",
            session_id = &self.session_id
        );
        tracing::debug!(
            target: crate::LOG_TARGET,
            session_id = %self.session_id,
            agent_id = %data.options.agent_id,
            submission_id = %data.submission_id,
            sequence = data.sequence,
            source = ?data.source,
            "runtime_prompt_enqueued"
        );
        let key = core_runtime_services::recovery::TurnPoint::digest(&(
            &data.options,
            &data.limits,
            data.principal.is_some(),
        ))
        .ok_or(AgentError::InvalidInput)?;
        let mode = match data.kind {
            QueueKind::Steer => PromptMode::Steer,
            QueueKind::Followup => PromptMode::NextRun,
        };
        let req = EnqueueRequest {
            session_id: self.session_id.clone(),
            id: data.submission_id.to_string(),
            owner: crate::PLUGIN_ID.into(),
            principal: principal_key(&data.principal),
            source: data.source,
            kind: WorkKind::Prompt,
            display: (data.source == WorkSource::Client).then(|| WorkDisplay {
                text: data.prompt.text.clone(),
            }),
            payload: WorkPayload::Prompt { mode, key, data },
        };
        Ok(queue_api::call(&self.ctx, |api| api.enqueue(req))?
            .position
            .unwrap_or_default())
    }
}
