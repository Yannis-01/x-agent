//! 命令登记及退出的持久化边界，任何日志调用均在分区锁外。
use crate::{
    queue::Work,
    state::{Slot, Store},
};
use core_contracts::SessionId;
use session_state_contracts::*;

impl Store {
    /// 登记前预留唯一命令位；只补偿本次已经成功写入的标记。
    pub fn admit(&self, req: EnqueueRequest) -> StateResult<EnqueueReceipt> {
        self.require_active()?;
        let sid = req.session_id.clone();
        let id = req.id.clone();
        let reservation = if let (Some(recovery), WorkPayload::Command { intent }) =
            (&self.recovery, &req.payload)
        {
            let slot = self.slot(&sid, true)?.ok_or(StateError::Unavailable)?;
            let epoch = {
                let mut state = slot.lock().map_err(|_| StateError::Unavailable)?;
                state.validate_enqueue(&req)?;
                if state.registering || state.finishing {
                    return Err(StateError::CommandAlreadyQueued);
                }
                state.registering = true;
                state.epoch
            };
            if let Err(error) = recovery.register_command(&sid, &id, intent) {
                slot.lock()
                    .map_err(|_| StateError::Unavailable)?
                    .registering = false;
                return Err(error);
            }
            Some((recovery, slot, epoch))
        } else {
            None
        };
        let result = self.apply_change(&sid, |s| {
            self.require_active()?;
            s.validate_enqueue(&req)?;
            if let Some((_, _, epoch)) = &reservation {
                if *epoch != s.epoch {
                    return Err(StateError::Closing);
                }
                s.registering = false;
            }
            let principal = req.principal.clone();
            let client = req.source == WorkSource::Client && req.display.is_some();
            s.works.push_back(Work::pending(req));
            // 只在受理时判定。排队后成为队首的输入仍需保留原排位和消费通知。
            let immediate =
                s.status == SessionStatus::Idle && s.works.len() == 1 && s.claim_prefix().is_some();
            if immediate && client && s.works[0].req.kind == WorkKind::Prompt {
                s.works[0].immediate_prompt = true;
            }
            let position = (client && !immediate).then(|| {
                s.works
                    .iter()
                    .filter(|w| w.visible() && w.req.principal == principal)
                    .count()
            });
            Ok(EnqueueReceipt {
                id: id.clone(),
                position,
            })
        });
        if result.is_err()
            && let Some((recovery, slot, _)) = reservation
        {
            let undone = recovery.finish_command(&sid, &id);
            let mut state = slot.lock().map_err(|_| StateError::Unavailable)?;
            state.registering = false;
            state.faulted |= undone.is_err();
            undone?;
        }
        result
    }

    /// 记录已离开队列的命令，在清除日志前保留对后继的阻挡。
    pub fn detach(
        &self,
        sid: &SessionId,
        remove: impl FnOnce(&mut Slot) -> StateResult<Work>,
    ) -> StateResult<RemovedWork> {
        let work = self.apply_change(sid, |s| {
            let work = remove(s)?;
            if self.recovery.is_some() && matches!(work.req.kind, WorkKind::Command(_)) {
                s.finishing = true;
            }
            Ok(work)
        })?;
        if matches!(work.req.kind, WorkKind::Command(_)) {
            self.finish_marker(sid, &work.req.id);
        }
        Ok(work.removed())
    }

    /// 移除标记失败时保留阻挡，已经完成的内存提交不再重试。
    fn finish_marker(&self, sid: &SessionId, id: &str) {
        let Some(recovery) = &self.recovery else {
            return;
        };
        let result = recovery.finish_command(sid, id);
        let committed = self.apply_change(sid, |s| {
            s.faulted |= result.is_err();
            s.finishing = false;
            Ok(())
        });
        if result.is_err() || committed.is_err() {
            agent_telemetry::event!(Error, "命令日志退出失败，会话需复核", session_id = &sid);
            tracing::error!(session_id = %sid,work_id = %id,"命令日志退出失败，会话需复核");
        }
    }

    /// 先封闭领取，再删除等待命令或向已运行的命令发送取消；输入由 Runtime 结算。
    pub fn close(&self, sid: &SessionId) -> StateResult<()> {
        let (pending, signal) = self.apply_change(sid, |s| {
            s.closing = true;
            s.epoch = s.epoch.saturating_add(1);
            let index = s
                .works
                .iter()
                .position(|w| matches!(w.req.kind, WorkKind::Command(_)));
            let Some(index) = index else {
                return Ok((None, None));
            };
            if let Some(signal) = &s.works[index].cancel {
                return Ok((None, Some(signal.clone())));
            }
            s.finishing = self.recovery.is_some();
            Ok((s.works.remove(index), None))
        })?;
        if let Some(signal) = signal {
            signal.cancel();
        }
        if let Some(work) = pending {
            self.finish_marker(sid, &work.req.id);
        }
        Ok(())
    }

    /// 只重开已经排空的会话，不跨越仍在执行的旧代次。
    pub fn reopen(&self, sid: &SessionId) -> StateResult<()> {
        self.require_active()?;
        if self.slot(sid, false)?.is_none() {
            return Ok(());
        }
        self.apply_change(sid, |s| {
            if s.closing {
                if !s.works.is_empty() || s.status != SessionStatus::Idle || s.finishing {
                    return Err(StateError::Closing);
                }
                s.closing = false;
            }
            Ok(())
        })
    }
}
