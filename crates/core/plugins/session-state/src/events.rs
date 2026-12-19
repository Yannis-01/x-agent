//! 在会话锁内生成不可变通知，锁外由单个发送者按序投递。
use crate::{queue::Work, state::Slot};
use core_contracts::SessionId;
use session_state_contracts::*;
use std::collections::HashMap;

/// 客户可观察到的单条记录，不包含配置或静默输入。
type ClientState = (WorkId, WorkStatus, bool, bool);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    Consumed(QueueConsumed),
    Snapshot(QueueSnapshot),
    Status(SessionStatusChangedEvent),
    Ready(SessionWorkReadyEvent),
}

/// 以首末标识和状态比较可领取前缀，队首不变时也能观测扩展。
pub(crate) struct Projection {
    /// 上一次公开等待区。
    visible: Vec<QueuedInput>,
    /// 候选首尾项。
    candidate: Option<(WorkId, WorkId)>,
    /// 区分启动与注入，并用于生成状态事件。
    status: SessionStatus,
    /// 按主体独立比较客户可观察到的变化。
    clients: HashMap<PrincipalKey, Vec<ClientState>>,
}

impl Work {
    /// 从客户记录提取公开字段，禁止展示静默输入。
    pub fn display(&self) -> Option<QueuedInput> {
        if self.req.source != WorkSource::Client {
            return None;
        }
        Some(QueuedInput {
            submission_id: self.req.id.clone(),
            text: self.req.display.as_ref()?.text.clone(),
            queued_at_ms: self.queued_at_ms,
        })
    }

    /// 判断该项是否仍占用客户等待区的排位。
    pub fn visible(&self) -> bool {
        self.req.source == WorkSource::Client
            && self.req.display.is_some()
            && !self.immediate_prompt
            && !self.consumed
            && !self.notified
    }

    /// 按受信程度决定是否携带配置和主体。
    fn view(&self, trusted: bool) -> WorkView {
        let req = &self.req;
        let scheduling = match &req.payload {
            WorkPayload::Prompt { mode, key, .. } if trusted => Some(SchedulingView {
                principal: req.principal.clone(),
                mode: *mode,
                key: key.clone(),
            }),
            _ => None,
        };
        WorkView {
            id: req.id.clone(),
            source: req.source,
            kind: req.kind.clone(),
            owner: req.owner.clone(),
            status: self.status,
            scheduling,
            consumed: self.consumed,
            queued_at_ms: self.queued_at_ms,
            display: req.display.clone(),
        }
    }
}

impl Slot {
    /// 公开查询先按主体过滤，运行中的命令可查但不计入等待排位。
    pub fn view(&self, principal: Option<&str>) -> QueueView {
        let allowed = |w: &Work| {
            principal.is_none_or(|p| p == w.req.principal && w.req.source == WorkSource::Client)
        };
        let items = self
            .works
            .iter()
            .filter(|w| allowed(w) && (principal.is_none() || w.visible() || w.cancel.is_some()))
            .map(|w| w.view(principal.is_none()))
            .collect();
        let ready_command = self
            .works
            .front()
            .filter(|w| allowed(w) && w.notified && w.status == WorkStatus::Pending)
            .map(|w| w.req.id.clone());
        // 对外版本只随该主体的客户记录变化，避免泄漏内部消息计数。
        let revision = principal.map_or(self.revision, |key| {
            self.public_revisions.get(key).copied().unwrap_or_default()
        });
        QueueView {
            items,
            ready_command,
            revision,
        }
    }

    /// 只投影公开等待区，不含已唤醒的命令。
    fn visible_queue(&self) -> Vec<QueuedInput> {
        self.works
            .iter()
            .filter(|w| w.visible())
            .filter_map(Work::display)
            .collect()
    }

    /// 记录当前状态和候选边界。
    pub fn projection(&self) -> Projection {
        let candidate = self.claim_prefix().map(|prefix| {
            (
                self.works[prefix.start].req.id.clone(),
                self.works[prefix.end - 1].req.id.clone(),
            )
        });
        Projection {
            visible: self.visible_queue(),
            candidate,
            status: self.status,
            clients: self.client_states(),
        }
    }

    /// 只比较各主体自己的展示状态，避免公开版本号计入内部工作。
    fn client_states(&self) -> HashMap<PrincipalKey, Vec<ClientState>> {
        let mut clients = HashMap::<PrincipalKey, Vec<ClientState>>::new();
        for work in self
            .works
            .iter()
            .filter(|w| w.req.source == WorkSource::Client && !w.immediate_prompt)
        {
            clients
                .entry(work.req.principal.clone())
                .or_default()
                .push((
                    work.req.id.clone(),
                    work.status,
                    work.consumed,
                    work.notified,
                ));
        }
        clients
    }

    /// 每次提交最多推进每个受影响主体的版本一次。
    fn advance_versions(&mut self, mut before: HashMap<PrincipalKey, Vec<ClientState>>) {
        for (principal, items) in self.client_states() {
            if before.remove(&principal).as_ref() != Some(&items) {
                *self.public_revisions.entry(principal).or_default() += 1;
            }
        }
        for principal in before.into_keys() {
            *self.public_revisions.entry(principal).or_default() += 1;
        }
    }

    /// 先登记消费和快照，再登记迁移与内部唤醒；重试命令通过查询恢复。
    pub fn plan_events(&mut self, sid: &SessionId, before: Projection) {
        self.revision = self.revision.saturating_add(1);
        let mut ready = None;
        if let Some(prefix) = self.claim_prefix() {
            let end = self.works[prefix.end - 1].req.id.clone();
            let head = &mut self.works[prefix.start];
            if matches!(head.req.kind, WorkKind::Command(_)) && !head.notified {
                head.notified = true;
                if let Some(input) = head.display() {
                    self.confirmed.push(input);
                }
            }
            if before.status != self.status
                || before.candidate.as_ref() != Some(&(head.req.id.clone(), end))
            {
                ready = Some(SessionWorkReadyEvent {
                    session_id: sid.clone(),
                    head: head.req.id.clone(),
                    owner: head.req.owner.clone(),
                    kind: head.req.kind.clone(),
                });
            }
        }
        self.advance_versions(before.clients);
        if !self.confirmed.is_empty() {
            self.outbox.push_back(Notice::Consumed(QueueConsumed {
                session_id: sid.to_string(),
                items: std::mem::take(&mut self.confirmed),
            }));
        }
        let queue = self.visible_queue();
        if before.visible != queue {
            self.outbox.push_back(Notice::Snapshot(QueueSnapshot {
                session_id: sid.to_string(),
                queue,
            }));
        }
        if before.status != self.status {
            self.outbox
                .push_back(Notice::Status(SessionStatusChangedEvent {
                    session_id: sid.clone(),
                    previous: before.status,
                    current: self.status,
                }));
        }
        if let Some(event) = ready {
            self.outbox.push_back(Notice::Ready(event));
        }
    }
}
