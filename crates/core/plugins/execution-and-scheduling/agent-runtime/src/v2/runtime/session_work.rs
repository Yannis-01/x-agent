//! 唯一的运行启动入口。Ready 只唤醒短任务，领取时重新检查 State。
use super::instance::{ActiveRun, InstanceState, RunStage};
use super::*;
use crate::v2::queue::{AcceptedInput, PromptData};
use session_state_contracts::{
    AcquireRequest, AcquireTarget, SessionStatus, SessionWorkReadyEvent, StateError,
    WorkCancelAction, WorkCancelDecision, WorkCancelRequest, WorkCancelWaterfall, WorkKind,
    WorkPayload, WorkStatus, WorkToken,
};

/// Controller 单独装配时也需监听命令释放及撤销后的就绪通知。
pub(super) fn register<H: LoopHandle + 'static>(
    ctx: &PluginRunContext,
    directory: &AgentRegistryHandle<H>,
) -> Result<(), AgentError> {
    register_work_cancel(ctx, directory)?;
    let directory = Arc::downgrade(directory);
    ctx.on(
        Listener::<SessionWorkReadyEvent>::observer_sync(move |_, event| {
            if event.owner == crate::PLUGIN_ID
                && event.kind == WorkKind::Prompt
                && let Some(directory) = directory.upgrade()
            {
                let instance = directory
                    .lock()
                    .unwrap()
                    .entries
                    .get(&event.session_id)
                    .cloned();
                if let Some(instance) = instance {
                    instance.schedule_ready();
                }
            }
            Ok(())
        })
        .options(ListenerOptions::global()),
    )
    .map_err(|_| AgentError::RuntimeClosed)?;
    Ok(())
}

/// 监听 Session State 发起的撤销 Waterfall，并在当前代次内完成 Runtime 侧处理。
fn register_work_cancel<H: LoopHandle + 'static>(
    ctx: &PluginRunContext,
    directory: &AgentRegistryHandle<H>,
) -> Result<(), AgentError> {
    let directory = Arc::clone(directory);
    let serial_directory = Arc::clone(&directory);
    ctx.on(
        Listener::<WorkCancelWaterfall>::around(move |_, request, next| {
            let serial = serial_directory.lock().unwrap().serial(&request.session_id);
            let _guard = serial.lock().unwrap();
            let decision = directory
                .lock()
                .unwrap()
                .entries
                .get(&request.session_id)
                .cloned()
                .map(|instance| instance.handle_work_cancel(request.clone()));
            match decision {
                Some(decision) => Box::pin(async move {
                    decision.map_err(cordis_plugin_sdk::CallbackError::with_source)
                }),
                None => Box::pin(async move { next.run(request).await }),
            }
        })
        .options(ListenerOptions::global()),
    )
    .map_err(|_| AgentError::RuntimeClosed)?;
    Ok(())
}

impl<H: LoopHandle + 'static> AgentInstance<H> {
    /// 按 State 请求处理撤销：未确认资源由 Runtime 移除，已删除项只结算等待者。
    pub(super) fn handle_work_cancel(
        &self,
        request: WorkCancelRequest,
    ) -> Result<WorkCancelDecision, AgentError> {
        match request.action {
            WorkCancelAction::CancelUnconfirmed => {
                self.cancel_unconfirmed_prompt(&request.work_id, &request.principal)
            }
            WorkCancelAction::SettleRemoved => {
                self.settle_removed_prompt(&request.work_id)?;
                Ok(WorkCancelDecision::Settled)
            }
        }
    }

    /// 只在尚未写入模型上下文时移除插队缓冲或首项执行；已消费后给出明确判定。
    fn cancel_unconfirmed_prompt(
        &self,
        id: &str,
        principal: &str,
    ) -> Result<WorkCancelDecision, AgentError> {
        let (local, first_unconfirmed, consumed) = {
            let mut state = self.state.lock().unwrap();
            let local = state.steer.remove_for(id, principal);
            let first_unconfirmed = state.active_run.as_ref().is_some_and(|run| {
                run.first_work.as_ref().is_some_and(|token| {
                    token.work_id() == id
                        && !run.first_written
                        && queue_api::runtime_principal_key(&run.principal) == principal
                })
            });
            let consumed = state.active_run.as_ref().is_some_and(|run| {
                queue_api::runtime_principal_key(&run.principal) == principal
                    && run
                        .consumed_steers
                        .iter()
                        .any(|submission| submission.as_str() == id)
            });
            (local, first_unconfirmed, consumed)
        };

        if let Some(mut input) = local {
            if let Err(error) = self.finish_token(&mut input.work_token, false) {
                self.state.lock().unwrap().steer.restore(vec![input]);
                return Err(error);
            }
            self.settle_removed_prompt(id)?;
            return Ok(WorkCancelDecision::Removed);
        }

        if first_unconfirmed {
            if let Some(run) = self.state.lock().unwrap().active_run.as_ref() {
                run.cancellation_token.cancel();
            }
            return Ok(WorkCancelDecision::Removed);
        }

        Ok(if consumed {
            WorkCancelDecision::Consumed
        } else {
            WorkCancelDecision::NotFound
        })
    }

    /// 在已持有会话串行权时登记撤回输入的终态。
    fn settle_removed_prompt(&self, id: &str) -> Result<(), AgentError> {
        let submission_id = SubmissionId::new(id.to_owned());
        if !self
            .state
            .lock()
            .unwrap()
            .report_waiters
            .contains_key(&submission_id)
        {
            return Ok(());
        }
        recovery::checkpoint(
            &self.ctx,
            &self.session_id,
            &submission_id,
            None,
            RecoveryPhase::Cancelled,
        )?;
        self.record_settlement(
            &mut self.state.lock().unwrap(),
            SubmissionReport {
                submission_id,
                run_id: None,
                outcome: SubmissionOutcome::CancelledBeforeStart,
                abort_requested: false,
                errors: vec![],
            },
        );
        Ok(())
    }

    /// 同一会话至多一个调度任务，退出前复核执行期间到达的信号。
    fn schedule_ready(self: &Arc<Self>) {
        let mut ready = self.ready.lock().unwrap();
        if ready.0 {
            ready.1 = true;
            return;
        }
        ready.0 = true;
        let instance = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                {
                    let _serial = instance.serial.lock().unwrap();
                    instance.drive_or_fault();
                }
                let mut ready = instance.ready.lock().unwrap();
                if !std::mem::take(&mut ready.1) {
                    ready.0 = false;
                    return;
                }
            }
        });
    }

    /// 隔离不能确定执行状态的会话，保留未确认令牌。
    pub(super) fn fault(&self, error: AgentError) {
        agent_telemetry::event!(
            Error,
            "runtime_session_requires_review",
            session_id = &self.session_id,
        );
        tracing::error!(
            target: crate::LOG_TARGET,
            session_id = %self.session_id,
            agent_id = %self.agent_id(),
            instance_generation = self.generation,
            "error.type" = error.code(),
            "runtime_session_requires_review"
        );
        let mut state = self.state.lock().unwrap();
        state.fault = Some(error);
        if let Some(run) = &mut state.active_run {
            run.input_open = false;
            run.cancellation_token.cancel();
        }
        self.publish_state(&mut state);
    }

    /// 受理已经成功，后续调度错误不能改变先前的回执。
    pub(super) fn drive_or_fault(&self) {
        if let Err(error) = self.drive_ready() {
            self.fault(error);
            // 未启动 Run 时没有 worker 会接管故障结算。
            let pending = {
                let state = self.state.lock().unwrap();
                if state.active_run.is_some() {
                    return;
                }
                state.report_waiters.keys().cloned().collect::<Vec<_>>()
            };
            for id in pending {
                self.settle_unwritten(id, NotProcessedReason::Faulted);
            }
        }
    }

    /// 仅允许串行权持有者发起同步状态迁移。
    pub(super) fn transition(
        &self,
        from: SessionStatus,
        to: SessionStatus,
    ) -> Result<(), AgentError> {
        queue_api::call(&self.ctx, |api| {
            api.transition_status(&self.session_id, from, to)
        })
    }

    /// 只允许略过本代次已领取的连续 Prompt 前缀。
    pub(super) fn drive_ready(&self) -> Result<(), AgentError> {
        if self.ctx.is_cancelled() || self.current_admission_error().is_some() {
            return Ok(());
        }
        let queue = queue_api::call(&self.ctx, |api| api.list(&self.session_id))?;
        let Some(head) = queue
            .items
            .into_iter()
            .find(|item| item.kind != WorkKind::Prompt || item.status != WorkStatus::Running)
        else {
            return Ok(());
        };
        if head.owner != crate::PLUGIN_ID || head.kind != WorkKind::Prompt {
            return Ok(());
        }
        let hint = head.scheduling.ok_or(AgentError::InvalidInput)?;
        let (target, principal, start) = {
            let mut state = self.state.lock().unwrap();
            if !state
                .report_waiters
                .contains_key(&SubmissionId::new(head.id.clone()))
            {
                return Ok(());
            }
            if let Some(run) = &state.active_run {
                // Runtime 只判断收集窗口，State 在领取时核对队首与活动 Run 的兼容性。
                if !run.accepts_input() {
                    return Ok(());
                }
                (
                    AcquireTarget::Steer {
                        head: head.id,
                        compatibility_key: run.compatibility.clone(),
                        cancel: run.cancellation_token.clone(),
                    },
                    acceptance::principal_key(&run.principal),
                    None,
                )
            } else {
                state.next_run_seq += 1;
                let run_id = RunId::new(format!(
                    "{}-r{}",
                    self.identity.agent_instance_id, state.next_run_seq
                ));
                let cancel = CancellationToken::new();
                (
                    AcquireTarget::StartPrompt {
                        head: head.id,
                        cancel: cancel.clone(),
                    },
                    hint.principal,
                    Some((run_id, cancel)),
                )
            }
        };
        let req = AcquireRequest {
            session_id: self.session_id.clone(),
            owner: crate::PLUGIN_ID.into(),
            principal,
            target,
        };
        let acquired = queue_api::call(&self.ctx, |api| match api.acquire(req) {
            Err(StateError::NotReady) => Ok(Vec::new()),
            result => result,
        })?;
        if acquired.is_empty() {
            return Ok(());
        }
        let valid = acquired.iter().all(|work| {
            let WorkPayload::Prompt { data, key, .. } = &work.payload else {
                return false;
            };
            *key == hint.key
                && data.downcast_ref::<PromptData>().is_some_and(|data| {
                    data.source == work.source && data.submission_id.as_str() == work.id
                })
        });
        if !valid {
            let mut quarantined = Vec::new();
            for work in acquired {
                let mut token = Some(work.work_token);
                if self.finish_token(&mut token, true).is_err() {
                    quarantined.extend(token);
                }
            }
            if !quarantined.is_empty() {
                self.state.lock().unwrap().quarantined = quarantined;
                return Err(AgentError::SessionUnavailable);
            }
            if start.is_some() {
                self.transition(SessionStatus::Busy, SessionStatus::Idle)?;
            }
            return Err(AgentError::InvalidInput);
        }
        let mut inputs = acquired.into_iter().map(|work| {
            let WorkPayload::Prompt { data, .. } = work.payload else {
                unreachable!()
            };
            AcceptedInput {
                data: data.downcast::<PromptData>().unwrap(),
                work_token: Some(work.work_token),
            }
        });
        let mut state = self.state.lock().unwrap();
        if let Some((id, cancel)) = start {
            self.begin_run(
                &mut state,
                id,
                cancel,
                hint.key,
                inputs.next().expect("nonempty batch"),
            );
        }
        for input in inputs {
            state.steer.push(input);
        }
        let change = self.publish_state(&mut state);
        drop(state);
        if let Some(change) = change {
            events::emit(
                &self.ctx,
                &self.identity,
                &events::project_status_change(&change),
            );
        }
        self.worker_wakeup.notify_one();
        Ok(())
    }

    /// 仅在 StartPrompt 成功后安装首项。令牌不传入可克隆的 LoopInput。
    fn begin_run(
        &self,
        state: &mut InstanceState<H>,
        run_id: RunId,
        cancellation_token: CancellationToken,
        compatibility: String,
        input: AcceptedInput,
    ) {
        self.permission_wait_epoch.fetch_add(1, Ordering::SeqCst);
        state.active_run = Some(ActiveRun {
            pending_observation: crate::v2::observation::Observation::run(
                self.session_id.as_str(),
                run_id.as_str(),
                input.incoming.clone(),
            ),
            run_id,
            cancellation_token,
            compatibility,
            options: input.options.clone(),
            submission_id: input.submission_id.clone(),
            stage: RunStage::Pending,
            pending_prompt: Some(input.prompt.clone()),
            origin: input.origin.clone(),
            limits: input.limits.clone(),
            principal: input.principal.clone(),
            is_mute: input.is_mute,
            loop_handle: None,
            abort_requested: false,
            consumed_steers: vec![],
            agent_context: None,
            first_work: input.work_token,
            first_written: false,
            releasing: vec![],
            collecting: None,
            in_flight_turn: None,
            in_flight: vec![],
            checkpointed: 0,
            input_open: true,
            permission_requests: Default::default(),
        });
    }

    /// 服务引用失效或业务拒绝时将原令牌交还调用者。
    pub(super) fn finish_token(
        &self,
        slot: &mut Option<WorkToken>,
        retry: bool,
    ) -> Result<(), AgentError> {
        queue_api::call(&self.ctx, |api| {
            let Some(token) = slot.take() else {
                return Ok(());
            };
            let result = if retry {
                api.requeue(token)
            } else {
                api.release(token)
            };
            result.map_err(|e| {
                *slot = Some(e.token);
                e.error
            })
        })
    }

    /// 安全退出时终止未接管的首项，原位退回错过末轮的后续输入。
    pub(super) fn return_unwritten(&self) -> Result<(), AgentError> {
        self.confirm_first_work()?;
        self.release_confirmed()?;
        let (mut first, closing, mut pending) = {
            let mut state = self.state.lock().unwrap();
            if state.fault.is_some() {
                return Ok(());
            }
            let run = state.active_run.as_mut().ok_or(AgentError::StaleInstance)?;
            (
                run.first_work.take(),
                state.lifecycle != instance::InstanceLifecycle::Active,
                state.steer.take_all().into_iter(),
            )
        };
        if let Err(error) = self.finish_token(&mut first, false) {
            let mut state = self.state.lock().unwrap();
            state.active_run.as_mut().unwrap().first_work = first;
            state.steer.restore(pending.collect());
            return Err(error);
        }
        while let Some(mut input) = pending.next() {
            let result = if closing || input.work_token.is_some() {
                self.finish_token(&mut input.work_token, !closing)
            } else {
                self.enqueue(input.data.clone()).map(|_| ())
            };
            if let Err(error) = result {
                self.state
                    .lock()
                    .unwrap()
                    .steer
                    .restore(std::iter::once(input).chain(pending).collect());
                return Err(error);
            }
            if closing {
                self.settle_unwritten(input.submission_id.clone(), NotProcessedReason::Closing);
            }
        }
        Ok(())
    }

    /// 创建被取消时撤销仅属于本代次创建者的首项。
    pub(super) fn withdraw_unpublished(&self, id: &SubmissionId) {
        if queue_api::call(&self.ctx, |api| {
            api.remove(&self.session_id, &id.to_string())
        })
        .is_err()
            || recovery::checkpoint(
                &self.ctx,
                &self.session_id,
                id,
                None,
                RecoveryPhase::Cancelled,
            )
            .is_err()
        {
            self.fault(AgentError::SessionUnavailable);
        }
    }

    /// 停止接收后，仅释放尚未领取的输入，保留命令与在途令牌。
    pub(super) fn cancel_pending(&self) {
        // 已关闭输入且尚未交给附件收集器的输入可以直接终止。
        loop {
            let Some(mut item) = self.state.lock().unwrap().steer.take_first() else {
                break;
            };
            if let Err(error) = self.finish_token(&mut item.work_token, false) {
                self.state.lock().unwrap().steer.restore(vec![item]);
                self.fault(error);
                return;
            }
            self.settle_unwritten(item.submission_id.clone(), NotProcessedReason::Closing);
        }
        let queue = queue_api::call(&self.ctx, |api| api.list(&self.session_id));
        let Ok(queue) = queue else {
            self.fault(AgentError::SessionUnavailable);
            return;
        };
        for item in queue
            .items
            .into_iter()
            .filter(|item| item.kind == WorkKind::Prompt && item.status == WorkStatus::Pending)
        {
            match queue_api::call(&self.ctx, |api| api.remove(&self.session_id, &item.id)) {
                Ok(removed) => {
                    self.settle_unwritten(removed.id.into(), NotProcessedReason::Closing)
                }
                Err(AgentError::NotFound) => {}
                Err(error) => self.fault(error),
            }
        }
    }

    /// 没有交给模型的输入单独报告关闭或故障。
    pub(super) fn settle_unwritten(&self, id: SubmissionId, reason: NotProcessedReason) {
        let phase = if matches!(reason, NotProcessedReason::Faulted) {
            RecoveryPhase::NeedsReview
        } else {
            RecoveryPhase::Cancelled
        };
        if recovery::checkpoint(&self.ctx, &self.session_id, &id, None, phase).is_err() {
            self.fault(AgentError::SessionUnavailable);
        }
        self.record_settlement(
            &mut self.state.lock().unwrap(),
            SubmissionReport {
                submission_id: id,
                run_id: None,
                outcome: SubmissionOutcome::NotProcessed(reason),
                abort_requested: false,
                errors: vec![],
            },
        );
    }
}
