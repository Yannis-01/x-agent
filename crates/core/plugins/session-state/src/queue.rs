//! 调度和领取共用同一套前缀判断，不跨越任一阻挡项。
use crate::state::{ActiveRun, Slot};
use agent_runtime_contracts::execution_and_scheduling::RuntimeConfig;
use core_contracts::CancellationToken;
use session_state_contracts::*;

pub(crate) struct Work {
    /// 原始受理记录。
    pub req: EnqueueRequest,
    /// 在队尾登记时统一记录的 Unix 毫秒数，重试不变。
    pub queued_at_ms: u64,
    /// 队列中的领取状态。
    pub status: WorkStatus,
    /// 本次领取的唯一代次。
    generation: u64,
    /// 是否已经接管。
    pub consumed: bool,
    /// 空闲时可立即启动的首条客户输入，退回等待区后清除。
    pub immediate_prompt: bool,
    /// 命令首次就绪后从客户等待区隐藏。
    pub notified: bool,
    /// 命令每次领取时独立生成的取消源。
    pub cancel: Option<CancellationToken>,
}

impl Work {
    /// 构造尚未领取的等待记录。
    pub fn pending(req: EnqueueRequest) -> Self {
        Self {
            req,
            queued_at_ms: chrono::Utc::now()
                .timestamp_millis()
                .try_into()
                .unwrap_or_default(),
            status: WorkStatus::Pending,
            generation: 0,
            consumed: false,
            immediate_prompt: false,
            notified: false,
            cancel: None,
        }
    }

    /// 仅拼接相同主体和配置的可注入项。
    fn compatible(&self, principal: &PrincipalKey, key: &str) -> bool {
        self.status == WorkStatus::Pending
            && &self.req.principal == principal
            && matches!(&self.req.payload, WorkPayload::Prompt { mode: PromptMode::Steer, key: next, .. } if key == next)
    }

    /// 为被移除的任务保留等待者所需的标识。
    pub fn removed(&self) -> RemovedWork {
        RemovedWork {
            id: self.req.id.clone(),
            kind: self.req.kind.clone(),
            source: self.req.source,
        }
    }
}

impl Slot {
    /// 校验来源、路由、标识和当前容量，拒绝时不改变队列。
    pub fn validate_enqueue(&self, req: &EnqueueRequest) -> StateResult<()> {
        self.ensure_open()?;
        if req.id.trim().is_empty()
            || req.session_id.as_str().trim().is_empty()
            || req.principal.trim().is_empty()
            || (req.source == WorkSource::Internal && req.display.is_some())
        {
            return Err(StateError::InvalidInput);
        }
        match (&req.kind, &req.payload) {
            (WorkKind::Prompt, WorkPayload::Prompt { key, .. }) if !key.is_empty() => {
                if req.owner != "agent_runtime" {
                    return Err(StateError::Forbidden);
                }
                if self
                    .works
                    .iter()
                    .filter(|w| {
                        w.req.kind == WorkKind::Prompt && w.req.source == req.source && !w.consumed
                    })
                    .count()
                    >= RuntimeConfig::default().max_pending_inputs
                {
                    return Err(StateError::QueueFull);
                }
            }
            (WorkKind::Command(name), WorkPayload::Command { intent }) => {
                // 受信入口绑定命令和执行插件；领取时再按入队记录逐项匹配。
                if name.trim().is_empty() || req.owner.trim().is_empty() || intent.trim().is_empty()
                {
                    return Err(StateError::InvalidInput);
                }
                if req.source != WorkSource::Client {
                    return Err(StateError::Forbidden);
                }
                if self
                    .works
                    .iter()
                    .any(|w| matches!(w.req.kind, WorkKind::Command(_)))
                {
                    return Err(StateError::CommandAlreadyQueued);
                }
            }
            _ => return Err(StateError::InvalidInput),
        }
        if self.works.iter().any(|w| w.req.id == req.id) {
            return Err(StateError::InvalidInput);
        }
        Ok(())
    }

    /// 返回可领取区间，运行中只略过连续已领取的输入。
    pub fn claim_prefix(&self) -> Option<std::ops::Range<usize>> {
        self.ensure_open().ok()?;
        if self.finishing {
            return None;
        }
        let start = if self.status == SessionStatus::Idle {
            if self.works.iter().any(|w| w.status == WorkStatus::Running) {
                return None;
            }
            0
        } else {
            self.works
                .iter()
                .take_while(|w| w.status == WorkStatus::Running && w.req.kind == WorkKind::Prompt)
                .count()
        };
        let head = self.works.get(start)?;
        if self.status != SessionStatus::Idle {
            let run = self.active_run.as_ref()?;
            if run.cancel.is_cancelled() || !head.compatible(&run.principal, &run.key) {
                return None;
            }
        }
        if head.status != WorkStatus::Pending {
            return None;
        }
        let extra = match &head.req.payload {
            WorkPayload::Prompt {
                mode: PromptMode::Steer,
                key,
                ..
            } => self
                .works
                .iter()
                .skip(start + 1)
                .take_while(|w| w.compatible(&head.req.principal, key))
                .count(),
            _ if self.status == SessionStatus::Idle => 0,
            _ => return None,
        };
        Some(start..start + 1 + extra)
    }

    /// 先验证整批的领取资格，随后分配代次并提交占用。
    pub fn acquire(&mut self, req: AcquireRequest) -> StateResult<Vec<AcquiredWork>> {
        self.ensure_open()?;
        let prefix = self.claim_prefix().ok_or(StateError::NotReady)?;
        let first = &self.works[prefix.start].req;
        if req.owner != first.owner {
            return Err(StateError::NotReady);
        }
        if req.principal != first.principal {
            return Err(StateError::Forbidden);
        }
        let cancel = match (req.target, &first.payload) {
            (AcquireTarget::StartPrompt { head, cancel }, WorkPayload::Prompt { .. })
                if self.status == SessionStatus::Idle && head == first.id =>
            {
                cancel
            }
            (
                AcquireTarget::Steer {
                    head,
                    compatibility_key,
                    cancel,
                },
                WorkPayload::Prompt { key, .. },
            ) if self.status != SessionStatus::Idle
                && head == first.id
                && &compatibility_key == key =>
            {
                cancel
            }
            (
                AcquireTarget::Command { name, intent },
                WorkPayload::Command { intent: expected },
            ) if first.kind == WorkKind::Command(name.clone()) && &intent == expected => {
                CancellationToken::new()
            }
            _ => return Err(StateError::NotReady),
        };
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or(StateError::Unavailable)?;
        if self.status == SessionStatus::Idle
            && let WorkPayload::Prompt { key, .. } = &first.payload
        {
            self.active_run = Some(ActiveRun {
                principal: first.principal.clone(),
                key: key.clone(),
                cancel: cancel.clone(),
            });
            self.status = SessionStatus::Busy;
        }
        let mut result = Vec::with_capacity(prefix.len());
        for index in prefix {
            let w = &mut self.works[index];
            w.status = WorkStatus::Running;
            w.generation = self.generation;
            if matches!(w.req.kind, WorkKind::Command(_)) {
                w.cancel = Some(cancel.clone());
            }
            result.push(AcquiredWork {
                id: w.req.id.clone(),
                source: w.req.source,
                payload: w.req.payload.clone(),
                cancellation_token: cancel.clone(),
                work_token: self.issuer.issue(
                    req.session_id.clone(),
                    w.req.id.clone(),
                    self.generation,
                    w.req.owner.clone(),
                ),
            });
        }
        Ok(result)
    }

    /// 对照队列中的实际持有者和代次校验令牌。
    fn token_index(&self, token: &WorkToken) -> StateResult<usize> {
        self.works
            .iter()
            .position(|w| {
                w.status == WorkStatus::Running
                    && w.req.id == token.work_id()
                    && self.issuer.validates(token, w.generation, &w.req.owner)
            })
            .ok_or(StateError::StaleToken)
    }

    /// 只确认最早尚未接管的连续前缀，整批验证成功后才写入。
    pub fn confirm_batch(&mut self, tokens: &[&WorkToken]) -> StateResult<()> {
        let first = tokens.first().ok_or(StateError::InvalidBatch)?;
        let mut pending = self.works.iter().enumerate().filter(|(_, w)| !w.consumed);
        let mut indices = Vec::with_capacity(tokens.len());
        for token in tokens {
            if first.session_id() != token.session_id() {
                return Err(StateError::InvalidBatch);
            }
            let index = self.token_index(token)?;
            if self.works[index].consumed {
                return Err(StateError::AlreadyConsumed);
            }
            if pending.next().map(|(i, _)| i) != Some(index) {
                return Err(StateError::InvalidBatch);
            }
            indices.push(index);
        }
        for index in indices {
            let w = &mut self.works[index];
            if w.req.kind == WorkKind::Prompt
                && w.visible()
                && let Some(input) = w.display()
            {
                self.confirmed.push(input);
            }
            w.consumed = true;
        }
        Ok(())
    }

    /// 退回未接管的任务，原地保留排位和受理时间。
    pub fn requeue(&mut self, token: &WorkToken) -> StateResult<()> {
        let index = self.token_index(token)?;
        let w = &mut self.works[index];
        if w.consumed {
            return Err(StateError::AlreadyConsumed);
        }
        if self.closing && w.cancel.is_some() {
            return Err(StateError::Closing);
        }
        w.status = WorkStatus::Pending;
        w.immediate_prompt = false;
        w.cancel = None;
        Ok(())
    }

    /// 安全退出时注销领取；释放动作不推断消费结果。
    pub fn release(&mut self, token: &WorkToken) -> StateResult<Work> {
        let index = self.token_index(token)?;
        self.works.remove(index).ok_or(StateError::StaleToken)
    }

    /// 只删除当前主体的客户任务，内部清理仅限输入。
    pub fn remove(&mut self, id: &str, principal: Option<&str>) -> StateResult<Work> {
        let index = self
            .works
            .iter()
            .position(|w| {
                w.req.id == id
                    && match principal {
                        Some(p) => w.req.source == WorkSource::Client && w.req.principal == p,
                        None => w.req.kind == WorkKind::Prompt,
                    }
            })
            .ok_or(StateError::NotFound)?;
        if self.works[index].status != WorkStatus::Pending {
            return Err(StateError::NotReady);
        }
        self.works.remove(index).ok_or(StateError::NotFound)
    }
}
