//! 核对实际会话写入。只借用提交元数据，令牌不会进入 Loop 或附件。
use super::*;
use crate::v2::{
    loop_runtime::{HookFuture, LoopContext, LoopExtension},
    queue::PromptData,
};
use context_management_contracts::{
    context::context_attachments::attachment_subtype,
    session::{Message, MessageExt, service::SessionService},
};
use core_contracts::TurnId;
use std::sync::Weak;

/// 所有 Runtime 工厂都必须安装接管观察者。
pub trait RuntimeLoopFactory: LoopFactory {
    /// 将确认回调绑定到本代次工厂。
    fn with_input_observer(self, observer: Arc<dyn InputObserver>) -> Self;
}

/// 支持使用自定义执行上下文的工厂显式报告写入成功。
pub trait InputObserver: LoopExtension {
    /// 仅在主消息已经接管时调用。
    fn confirm_first(
        &self,
        sid: &SessionId,
        run: &RunId,
        id: &SubmissionId,
    ) -> Result<(), AgentError>;
}

impl RuntimeLoopFactory for DefaultLoopFactory {
    /// 真实 Loop 经首项和轮次钩子进行确认。
    fn with_input_observer(self, observer: Arc<dyn InputObserver>) -> Self {
        self.with_input_confirmation(observer)
    }
}

/// 创建只持有目录弱引用的扩展，避免工厂与实例相互持有。
pub(super) fn observer<H: LoopHandle + 'static>(
    directory: &AgentRegistryHandle<H>,
) -> Arc<dyn InputObserver> {
    Arc::new(Observer {
        directory: Arc::downgrade(directory),
    })
}

struct Observer<H: LoopHandle + 'static> {
    /// 仅能找到这一代已发布的实例。
    directory: Weak<Mutex<AgentRegistry<H>>>,
}

impl<H: LoopHandle + 'static> Observer<H> {
    /// 所有回调在取得串行权后再次核对 Run 身份。
    fn instance(&self, sid: &SessionId) -> Result<Arc<AgentInstance<H>>, AgentError> {
        self.directory
            .upgrade()
            .and_then(|dir| dir.lock().unwrap().entries.get(sid).cloned())
            .ok_or(AgentError::StaleInstance)
    }
}

impl<H: LoopHandle + 'static> InputObserver for Observer<H> {
    /// 写入已确认时标记进度，消费失败由收尾继续核对。
    fn confirm_first(
        &self,
        sid: &SessionId,
        run: &RunId,
        id: &SubmissionId,
    ) -> Result<(), AgentError> {
        let instance = self.instance(sid)?;
        let _serial = instance.serial.lock().unwrap();
        {
            let mut state = instance.state.lock().unwrap();
            let active = state
                .active_run
                .as_mut()
                .filter(|active| {
                    &active.run_id == run
                        && &active.submission_id == id
                        && active.stage == instance::RunStage::Running
                })
                .ok_or(AgentError::StaleInstance)?;
            active.first_written = true;
        }
        instance.confirm_first_work()
    }
}

impl<H: LoopHandle + 'static> LoopExtension for Observer<H> {
    /// 触发与自定义工厂相同的接管路径。
    fn input_accepted<'a>(&'a self, ctx: &'a LoopContext, _restored: bool) -> HookFuture<'a, ()> {
        Box::pin(async move {
            self.confirm_first(ctx.session_id(), ctx.run_id(), ctx.submission_id())
                .map_err(|e| format!("{e:?}"))
        })
    }
    /// 绑定真实轮次，只允许当前 Turn 取出一次输入。
    fn before_turn_collect<'a>(&'a self, ctx: &'a LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async move {
            let instance = self
                .instance(ctx.session_id())
                .map_err(|e| format!("{e:?}"))?;
            let _serial = instance.serial.lock().unwrap();
            let mut state = instance.state.lock().unwrap();
            let run = state
                .active_run
                .as_mut()
                .filter(|run| &run.run_id == ctx.run_id() && run.in_flight_turn.is_none())
                .ok_or("stale turn")?;
            run.collecting = Some(ctx.current_turn().turn_id.clone());
            Ok(())
        })
    }
    /// 在上下文装配前只确认写入成功的连续前缀。
    fn after_turn_collect<'a>(&'a self, ctx: &'a LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async move {
            let instance = self
                .instance(ctx.session_id())
                .map_err(|e| format!("{e:?}"))?;
            instance
                .confirm_steers(ctx.run_id(), &ctx.current_turn().turn_id)
                .map_err(|e| format!("{e:?}"))
        })
    }
}

impl<H: LoopHandle + 'static> AgentInstance<H> {
    /// 只向收集器借出不可变输入，原始令牌和提交顺序留给收尾。
    pub(super) fn take_steer_inputs(&self, turn: &TurnId) -> Vec<Arc<PromptData>> {
        let _serial = self.serial.lock().unwrap();
        let mut state = self.state.lock().unwrap();
        let Some(run) = state.active_run.as_ref().filter(|run| {
            run.accepts_input()
                && run.collecting.as_ref() == Some(turn)
                && run.in_flight_turn.is_none()
        }) else {
            return vec![];
        };
        let count = state
            .steer
            .iter()
            .take_while(|input| input.principal == run.principal)
            .count();
        let batch = state.steer.take_prefix(count);
        let run = state.active_run.as_mut().unwrap();
        run.collecting = None;
        if batch.is_empty() {
            return vec![];
        }
        run.in_flight_turn = Some(turn.clone());
        run.in_flight = batch;
        run.in_flight
            .iter()
            .map(|input| input.data.clone())
            .collect()
    }

    /// 在会话串行区内提交首项，已经确认过的令牌只补释放。
    pub(super) fn confirm_first_work(&self) -> Result<(), AgentError> {
        let mut token = {
            let mut state = self.state.lock().unwrap();
            let run = state.active_run.as_mut().ok_or(AgentError::StaleInstance)?;
            if !run.first_written {
                return Ok(());
            }
            run.first_work.take()
        };
        if let Some(work) = &token {
            if let Err(error) = queue_api::call(&self.ctx, |api| api.consume(&[work])) {
                self.state
                    .lock()
                    .unwrap()
                    .active_run
                    .as_mut()
                    .unwrap()
                    .first_work = token;
                return Err(error);
            }
            self.state
                .lock()
                .unwrap()
                .active_run
                .as_mut()
                .unwrap()
                .releasing
                .push(token.take().unwrap());
        }
        self.release_confirmed()
    }

    /// 已确认批次逐项释放，失败的每一项仍归当前执行。
    pub(super) fn release_confirmed(&self) -> Result<(), AgentError> {
        let releasing = std::mem::take(
            &mut self
                .state
                .lock()
                .unwrap()
                .active_run
                .as_mut()
                .unwrap()
                .releasing,
        );
        let mut result = Ok(());
        for token in releasing {
            let mut slot = Some(token);
            if let Err(error) = self.finish_token(&mut slot, false) {
                if let Some(token) = slot {
                    self.state
                        .lock()
                        .unwrap()
                        .active_run
                        .as_mut()
                        .unwrap()
                        .releasing
                        .push(token);
                }
                result = Err(error);
            }
        }
        result
    }

    /// 读取会话时释放所有实例锁，回来后重新核对运行、轮次和批次。
    pub(super) fn confirm_steers(&self, id: &RunId, turn: &TurnId) -> Result<(), AgentError> {
        let expected = {
            let mut state = self.state.lock().unwrap();
            let run = state
                .active_run
                .as_mut()
                .filter(|run| &run.run_id == id)
                .ok_or(AgentError::StaleInstance)?;
            run.collecting = None;
            if run.in_flight_turn.is_none() {
                return Ok(());
            }
            if run.in_flight_turn.as_ref() != Some(turn) {
                return Err(AgentError::StaleInstance);
            }
            run.in_flight
                .iter()
                .map(|input| input.data.clone())
                .collect::<Vec<_>>()
        };
        let messages = self
            .ctx
            .get::<SessionService>()
            .map_err(|_| AgentError::SessionUnavailable)?
            .call(|service, _| service.api.get_session_messages(&self.session_id, None))
            .map_err(|_| AgentError::SessionUnavailable)?
            .map_err(|_| AgentError::SessionUnavailable)?
            .messages;
        let prefix = written_prefix(&expected, &messages)?;
        let mut checkpointed = self
            .state
            .lock()
            .unwrap()
            .active_run
            .as_ref()
            .filter(|run| &run.run_id == id && run.in_flight_turn.as_ref() == Some(turn))
            .ok_or(AgentError::StaleInstance)?
            .checkpointed;
        if prefix < checkpointed {
            return Err(AgentError::InstanceFaulted);
        }
        for data in &expected[checkpointed..prefix] {
            recovery::checkpoint(
                &self.ctx,
                &self.session_id,
                &data.submission_id,
                Some(id),
                RecoveryPhase::Consumed,
            )?;
            checkpointed += 1;
            let mut state = self.state.lock().unwrap();
            state
                .active_run
                .as_mut()
                .filter(|run| &run.run_id == id && run.in_flight_turn.as_ref() == Some(turn))
                .ok_or(AgentError::StaleInstance)?
                .checkpointed = checkpointed;
        }
        let _serial = self.serial.lock().unwrap();
        let mut batch = {
            let mut state = self.state.lock().unwrap();
            let run = state
                .active_run
                .as_mut()
                .filter(|run| &run.run_id == id && run.in_flight_turn.as_ref() == Some(turn))
                .ok_or(AgentError::StaleInstance)?;
            std::mem::take(&mut run.in_flight)
        };
        let tokens = batch[..prefix]
            .iter()
            .filter_map(|item| item.work_token.as_ref())
            .collect::<Vec<_>>();
        if !tokens.is_empty()
            && let Err(error) = queue_api::call(&self.ctx, |api| api.consume(&tokens))
        {
            self.state
                .lock()
                .unwrap()
                .active_run
                .as_mut()
                .unwrap()
                .in_flight = batch;
            return Err(error);
        }
        {
            let mut state = self.state.lock().unwrap();
            let run = state.active_run.as_mut().unwrap();
            for item in batch.drain(..prefix) {
                run.consumed_steers.push(item.submission_id.clone());
                run.releasing.extend(item.work_token);
            }
            run.checkpointed = 0;
            run.in_flight_turn = None;
            state.steer.restore(batch);
        }
        self.release_confirmed()
    }
}

/// 缺口、同号异文、重复或乱序写入均不可重放。
fn written_prefix(batch: &[Arc<PromptData>], messages: &[Message]) -> Result<usize, AgentError> {
    let mut prefix = 0;
    for message in messages {
        let Some((index, data)) = batch
            .iter()
            .enumerate()
            .find(|(_, input)| input.submission_id.as_str() == message.head().id.0)
        else {
            continue;
        };
        if index != prefix
            || message.head().is_mute != data.is_mute
            || !matches!(message,Message::Attachment(body) if body.subtype==attachment_subtype::STEER && body.content.as_str()==Some(&data.prompt.text))
        {
            return Err(AgentError::InstanceFaulted);
        }
        prefix += 1;
    }
    Ok(prefix)
}
