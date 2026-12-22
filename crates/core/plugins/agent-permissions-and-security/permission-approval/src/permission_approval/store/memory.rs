//! Atomic memory records, command receipts, indexes and local observations.
use super::super::{
    ApprovalLimits, config::millis, deadline::DeadlineProcessor, state::ApprovalStateMachine,
};
use crate::contracts::permission_approval::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::watch;

fn failure(message: impl ToString) -> ApprovalError {
    ApprovalError::StoreFailure(message.to_string())
}

#[cfg(test)]
#[path = "../../../tests/unit/store/memory/tests.rs"]
mod tests;

/// 比较两个目录是否指向同一个位置。
///
/// 与权限判断、额外工作目录共用同一个规范化：去掉 Windows 规范路径的 `\\?\` 前缀、统一分隔符、
/// 解析 `..` 与已存在的符号链接，Windows 下不区分大小写。TUI 恢复待审批列表时按会话目录过滤，
/// 客户端与 Core 对同一目录的写法不同（盘符大小写、`/` 与 `\`、verbatim 前缀）也必须匹配。
fn same_directory(left: &std::path::Path, right: &std::path::Path) -> bool {
    codeagent_plugin_permission::permission_evaluate::check_path_in_working_directory::normalize_path(left)
        == codeagent_plugin_permission::permission_evaluate::check_path_in_working_directory::normalize_path(right)
}
#[derive(Clone, Debug, Eq, PartialEq)]
enum UserAction {
    Reply(ReplyChoice, Option<String>),
    Cancel,
}
#[derive(Clone)]
struct Accepted {
    command_id: String,
    action: UserAction,
    revision: u64,
}
struct Entry {
    record: AskRecord,
    transfer: Option<core_runtime_services::recovery::ApprovalBridge>,
    accepted: Option<Accepted>,
    claimed: bool,
    retain_mono: Option<u64>,
    observe: watch::Sender<Arc<AskRecord>>,
}
#[derive(Default)]
struct Data {
    records: BTreeMap<String, Entry>,
    creations: BTreeMap<(AskScope, String), String>,
    pending: BTreeMap<AskScope, BTreeSet<String>>,
    deadlines: BTreeMap<(u64, String), bool>,
    retained: BTreeSet<(u64, String)>,
    pending_count: usize,
    running: usize,
}
type Facts = Vec<ApprovalEvent>;
fn fact(events: &mut Facts, event: ApprovalEvent) {
    if events.try_reserve(1).is_ok() {
        events.push(event);
    }
}
fn bump(entry: &mut Entry) -> Result<(), ApprovalError> {
    entry.record.view.revision = entry
        .record
        .view
        .revision
        .checked_add(1)
        .ok_or_else(|| failure("approval revision exhausted"))?;
    Ok(())
}
fn observe(entry: &Entry) {
    entry.observe.send_replace(Arc::new(entry.record.clone()));
}
fn complete_time(entry: &mut Entry, data: &mut Data, limits: &ApprovalLimits, now: u64, wall: u64) {
    entry.record.completed_mono = Some(now);
    entry.record.view.completed_at = Some(wall);
    entry.retain_mono = millis(limits.retention)
        .ok()
        .and_then(|period| now.checked_add(period));
    if let Some(deadline) = entry.retain_mono {
        data.retained
            .insert((deadline, entry.record.view.id.clone()));
    }
}
fn terminal(
    entry: &mut Entry,
    data: &mut Data,
    events: &mut Facts,
    state: AskState,
    limits: &ApprovalLimits,
    now: u64,
    wall: u64,
) -> Result<(), ApprovalError> {
    let transferred = entry
        .transfer
        .take()
        .is_some_and(|bridge| !bridge.settle_approval(state == AskState::Approved));
    let lost_reply = transferred && entry.record.view.requested_reply.is_some();
    let state = if transferred {
        // The next process now owns the pending request. Never publish an
        // approval or leave a queued Always effect behind on the old process.
        entry.record.view.requested_reply = None;
        entry.record.view.effective_reply = None;
        entry.record.view.was_downgraded = false;
        entry.record.view.effect_state = AlwaysEffectState::NotRequested;
        entry.record.effect_deadline_mono = None;
        AskState::Cancelled
    } else {
        state
    };
    bump(entry)?;
    entry.record.view.state = state;
    entry.record.view.terminal_at = Some(wall);
    data.pending_count = data.pending_count.saturating_sub(1);
    let empty = if let Some(pending) = data.pending.get_mut(&entry.record.view.scope) {
        pending.remove(&entry.record.view.id);
        pending.is_empty()
    } else {
        false
    };
    if empty {
        data.pending.remove(&entry.record.view.scope);
    }
    data.deadlines
        .remove(&(entry.record.deadline_mono, entry.record.view.id.clone()));
    if entry.record.view.effect_state != AlwaysEffectState::Pending {
        complete_time(entry, data, limits, now, wall);
    } else if let Some(deadline) = entry.record.effect_deadline_mono {
        data.deadlines
            .insert((deadline, entry.record.view.id.clone()), true);
    }
    observe(entry);
    fact(events, ApprovalEvent::Resolved(entry.record.view.clone()));
    if entry.record.view.requested_reply == Some(ReplyChoice::Always)
        && matches!(
            entry.record.view.effect_state,
            AlwaysEffectState::NotApplied { .. }
        )
    {
        fact(
            events,
            ApprovalEvent::EffectResolved(entry.record.view.clone()),
        );
    }
    if lost_reply {
        return Err(ApprovalError::AlreadyFinalized(state));
    }
    Ok(())
}
fn finish_effect(
    entry: &mut Entry,
    data: &mut Data,
    events: &mut Facts,
    result: EffectApplyOutcome,
    limits: &ApprovalLimits,
    now: u64,
    wall: u64,
) -> Result<(), ApprovalError> {
    bump(entry)?;
    let view = &mut entry.record.view;
    match result {
        EffectApplyOutcome::Applied(receipt) => {
            view.effect_state = AlwaysEffectState::Applied {
                business_receipt: receipt,
            };
            view.effective_reply = Some(ReplyChoice::Always);
            view.was_downgraded = false;
        }
        EffectApplyOutcome::NotApplied(reason) => {
            view.effect_state = AlwaysEffectState::NotApplied { reason };
            view.effective_reply = Some(ReplyChoice::Once);
            view.was_downgraded = true;
        }
        EffectApplyOutcome::OutcomeUnknown(reason) => {
            view.effect_state = AlwaysEffectState::OutcomeUnknown { reason };
            view.effective_reply = None;
            view.was_downgraded = false;
        }
    }
    if entry.claimed {
        data.running = data.running.saturating_sub(1);
        entry.claimed = false;
    }
    if let Some(deadline) = entry.record.effect_deadline_mono {
        data.deadlines.remove(&(deadline, view.id.clone()));
    }
    complete_time(entry, data, limits, now, wall);
    observe(entry);
    fact(
        events,
        ApprovalEvent::EffectResolved(entry.record.view.clone()),
    );
    Ok(())
}
impl Data {
    fn entry<T>(
        &mut self,
        id: &str,
        events: &mut Facts,
        op: impl FnOnce(&mut Entry, &mut Self, &mut Facts) -> Result<T, ApprovalError>,
    ) -> Result<T, ApprovalError> {
        let mut entry = self.records.remove(id).ok_or(ApprovalError::NotFound)?;
        let result = op(&mut entry, self, events);
        self.records.insert(id.to_owned(), entry);
        result
    }
    fn maintain(
        &mut self,
        events: &mut Facts,
        limits: &ApprovalLimits,
        now: u64,
        wall: u64,
    ) -> Result<(), ApprovalError> {
        while let Some(((deadline, id), effect)) = self
            .deadlines
            .first_key_value()
            .map(|(k, v)| (k.clone(), *v))
        {
            if deadline > now {
                break;
            }
            self.deadlines.remove(&(deadline, id.clone()));
            if !self.records.contains_key(&id) {
                continue;
            }
            self.entry(&id, events, |entry, data, events| {
                if effect {
                    if DeadlineProcessor::effect_due(&entry.record, entry.claimed, now) {
                        finish_effect(
                            entry,
                            data,
                            events,
                            EffectApplyOutcome::NotApplied("effect expired before starting".into()),
                            limits,
                            now,
                            wall,
                        )?;
                    }
                } else if DeadlineProcessor::request_due(&entry.record, now) {
                    terminal(entry, data, events, AskState::Expired, limits, now, wall)?;
                }
                Ok(())
            })?;
        }
        while let Some((deadline, id)) = self.retained.first().cloned() {
            if deadline > now {
                break;
            }
            self.retained.remove(&(deadline, id.clone()));
            if self.records.get(&id).is_some_and(|e| {
                e.retain_mono == Some(deadline)
                    && !e.claimed
                    && e.record.view.effect_state != AlwaysEffectState::Pending
            }) && let Some(entry) = self.records.remove(&id)
            {
                self.creations.remove(&(
                    entry.record.creation.scope,
                    entry.record.creation.idempotency_key,
                ));
            }
        }
        Ok(())
    }
}
fn receipt(entry: &Entry, accepted: &Accepted, replayed: bool) -> ReplyReceipt {
    ReplyReceipt {
        decision_id: format!("{}:{}", entry.record.view.id, accepted.command_id),
        accepted_revision: accepted.revision,
        request: entry.record.view.clone(),
        applied: !replayed,
        replayed,
    }
}
fn user(command: &AskCommand) -> Option<(String, UserAction)> {
    match command {
        AskCommand::Reply(r, _) => Some((
            r.command_id.clone(),
            UserAction::Reply(r.choice, r.message.clone()),
        )),
        AskCommand::Cancel(c) => Some((c.command_id.clone(), UserAction::Cancel)),
        AskCommand::Expire => None,
    }
}

/// Fresh bounded memory backend with atomic business indexes.
pub struct MemoryApprovalStore {
    limits: ApprovalLimits,
    settings_timeout: super::super::config::SettingsTimeout,
    clock: Arc<dyn ApprovalClock>,
    data: Mutex<Data>,
    waiters: Arc<AtomicUsize>,
}
impl MemoryApprovalStore {
    /// Configure storage before accepting any request.
    pub fn new(
        limits: ApprovalLimits,
        clock: Arc<dyn ApprovalClock>,
    ) -> Result<Self, ApprovalError> {
        limits.validate()?;
        Ok(Self {
            limits,
            settings_timeout: super::super::config::settings_timeout(),
            clock,
            data: Mutex::new(Data::default()),
            waiters: Arc::new(AtomicUsize::new(0)),
        })
    }
    /// 使用配置里的默认超时；与审批协调器共用同一个值。
    pub fn with_settings_timeout(mut self, cell: super::super::config::SettingsTimeout) -> Self {
        self.settings_timeout = cell;
        self
    }
    fn run<T>(
        &self,
        op: impl FnOnce(&mut Data, &mut Facts, u64, u64) -> Result<T, ApprovalError>,
    ) -> Result<StoreOutcome<T>, ApprovalError> {
        let mut data = self
            .data
            .lock()
            .map_err(|_| failure("approval memory store poisoned"))?;
        let now = self.clock.monotonic_ms();
        let wall = self.clock.wall_ms();
        let mut events = Vec::new();
        let result = data
            .maintain(&mut events, &self.limits, now, wall)
            .and_then(|()| op(&mut data, &mut events, now, wall));
        Ok(StoreOutcome { result, events })
    }
    fn create(
        &self,
        data: &mut Data,
        events: &mut Facts,
        command: StoreCreate,
        now: u64,
        wall: u64,
    ) -> Result<CreateAskReceipt, ApprovalError> {
        let key = (
            command.request.scope.clone(),
            command.request.idempotency_key.clone(),
        );
        if let Some(id) = data.creations.get(&key) {
            let entry = data
                .records
                .get(id)
                .ok_or_else(|| failure("creation index inconsistent"))?;
            return if entry.record.creation == command.request {
                Ok(CreateAskReceipt {
                    request: entry.record.view.clone(),
                    created: false,
                })
            } else {
                Err(ApprovalError::IdempotencyConflict)
            };
        }
        if data.records.contains_key(&command.id) {
            return Err(ApprovalError::RandomnessUnavailable);
        }
        if data.records.len() >= self.limits.record_limit
            || data.pending_count >= self.limits.pending_limit
            || data
                .pending
                .get(&command.request.scope)
                .map(BTreeSet::len)
                .unwrap_or(0)
                >= self.limits.per_scope_limit
        {
            return Err(ApprovalError::CapacityExceeded);
        }
        // 未配置、或配置为 0 时永不超时：截止时间取最大值，并且不加入到期索引。
        let timeout = match command
            .request
            .timeout
            .or(self.limits.default_timeout)
            .or_else(|| super::super::config::configured_timeout(&self.settings_timeout))
        {
            Some(duration) if duration.is_zero() => None,
            other => other,
        };
        let transfer = super::handoff::Transfer::for_request(&command.request)?;
        let timeout = transfer.as_ref().map_or(timeout, |transfer| {
            Some(timeout.map_or(transfer.remaining, |value| value.min(transfer.remaining)))
        });
        let (deadline_mono, deadline_at) = match timeout {
            Some(duration) => {
                if duration > self.limits.max_timeout {
                    return Err(ApprovalError::InvalidRequest(
                        "timeout exceeds maximum".into(),
                    ));
                }
                let period = millis(duration)?;
                let deadline_mono = now
                    .checked_add(period)
                    .ok_or_else(|| ApprovalError::InvalidRequest("deadline overflow".into()))?;
                let deadline_at = wall.checked_add(period).ok_or_else(|| {
                    ApprovalError::InvalidRequest("display deadline overflow".into())
                })?;
                (deadline_mono, deadline_at)
            }
            None => (u64::MAX, u64::MAX),
        };
        let mut choices = Vec::new();
        choices
            .try_reserve(3)
            .map_err(|_| ApprovalError::CapacityExceeded)?;
        choices.push(ReplyChoice::Once);
        choices.push(ReplyChoice::Reject);
        if command.allow_always {
            choices.push(ReplyChoice::Always);
        }
        let view = AskRequestView {
            id: command.id.clone(),
            scope: command.request.scope.clone(),
            correlation: command.request.correlation.clone(),
            presentation: command.request.presentation.clone(),
            state: AskState::Pending,
            revision: 0,
            created_at: wall,
            deadline_at,
            terminal_at: None,
            completed_at: None,
            allowed_replies: choices,
            requested_reply: None,
            reply_message: None,
            effective_reply: None,
            was_downgraded: false,
            effect_state: AlwaysEffectState::NotRequested,
            cancelled_by: None,
            notes: Vec::new(),
            identity: command.request.identity.clone(),
            extras: command.request.extras.clone(),
        };
        let record = AskRecord {
            view: view.clone(),
            creation: command.request,
            deadline_mono,
            effect_deadline_mono: None,
            completed_mono: None,
        };
        let (sender, receiver) = watch::channel(Arc::new(record.clone()));
        drop(receiver);
        // PANIC-SAFETY: standard tree nodes are bounded by the validated record cap.
        data.pending
            .entry(view.scope.clone())
            .or_default()
            .insert(view.id.clone());
        data.pending_count = data
            .pending_count
            .checked_add(1)
            .ok_or(ApprovalError::CapacityExceeded)?;
        if timeout.is_some() {
            data.deadlines
                .insert((deadline_mono, view.id.clone()), false);
        }
        data.creations.insert(key, view.id.clone());
        data.records.insert(
            view.id.clone(),
            Entry {
                record,
                transfer: None,
                accepted: None,
                claimed: false,
                retain_mono: None,
                observe: sender,
            },
        );
        if let Some(transfer) = transfer {
            // Install only after the actual Pending entry and its deadline
            // exist, under the same lock that serializes every terminal path.
            let armed = transfer.arm(&view);
            if armed {
                if let Some(entry) = data.records.get_mut(&view.id) {
                    entry.transfer = Some(transfer.bridge);
                }
            } else if transfer.bridge.resume().is_some() {
                data.entry(&view.id, events, |entry, data, events| {
                    terminal(
                        entry,
                        data,
                        events,
                        AskState::Cancelled,
                        &self.limits,
                        now,
                        wall,
                    )
                })?;
                return Err(ApprovalError::Unavailable);
            }
        }
        fact(events, ApprovalEvent::Asked(view.clone()));
        Ok(CreateAskReceipt {
            request: view,
            created: true,
        })
    }
    fn decide(
        &self,
        entry: &mut Entry,
        data: &mut Data,
        events: &mut Facts,
        command: AskCommand,
        now: u64,
        wall: u64,
    ) -> Result<ReplyReceipt, ApprovalError> {
        let action = user(&command);
        if let Some((id, action)) = &action
            && let Some(old) = &entry.accepted
            && old.command_id == *id
        {
            return if old.action == *action {
                Ok(receipt(entry, old, true))
            } else {
                Err(ApprovalError::IdempotencyConflict)
            };
        }
        let offered = entry
            .record
            .view
            .allowed_replies
            .contains(&ReplyChoice::Always);
        let state = ApprovalStateMachine::decide(entry.record.view.state, &command, offered)?;
        if matches!(command, AskCommand::Expire) {
            if state == entry.record.view.state {
                return Err(ApprovalError::AlreadyFinalized(state));
            }
            terminal(entry, data, events, state, &self.limits, now, wall)?;
            return Ok(ReplyReceipt {
                decision_id: "expiry".into(),
                accepted_revision: entry.record.view.revision,
                request: entry.record.view.clone(),
                applied: true,
                replayed: false,
            });
        }
        let (id, action) = action.ok_or_else(|| failure("missing command identity"))?;
        if id.trim().is_empty() {
            return Err(ApprovalError::InvalidRequest(
                "empty command identity".into(),
            ));
        }
        if let AskCommand::Reply(reply, prepared) = &command {
            if reply.choice == ReplyChoice::Always {
                match prepared {
                    EffectPreparation::Queue => {
                        let active = data
                            .records
                            .values()
                            .filter(|e| e.record.view.effect_state == AlwaysEffectState::Pending)
                            .count();
                        if active >= self.limits.effect_limit {
                            return Err(ApprovalError::CapacityExceeded);
                        }
                        let deadline = now
                            .checked_add(millis(self.limits.effect_timeout)?)
                            .ok_or_else(|| {
                                ApprovalError::InvalidRequest("effect deadline overflow".into())
                            })?;
                        entry.record.effect_deadline_mono = Some(deadline);
                        entry.record.view.effect_state = AlwaysEffectState::Pending;
                    }
                    EffectPreparation::NotApplied(reason) => {
                        entry.record.view.effect_state = AlwaysEffectState::NotApplied {
                            reason: reason.clone(),
                        };
                        entry.record.view.effective_reply = Some(ReplyChoice::Once);
                        entry.record.view.was_downgraded = true;
                    }
                    EffectPreparation::None => return Err(ApprovalError::Unavailable),
                }
            } else {
                entry.record.view.effective_reply = Some(reply.choice);
            }
            entry.record.view.requested_reply = Some(reply.choice);
            entry.record.view.reply_message = reply.message.clone();
        }
        terminal(entry, data, events, state, &self.limits, now, wall)?;
        let accepted = Accepted {
            command_id: id,
            action,
            revision: entry.record.view.revision,
        };
        let result = receipt(entry, &accepted, false);
        entry.accepted = Some(accepted);
        Ok(result)
    }
}
struct Observation {
    receiver: watch::Receiver<Arc<AskRecord>>,
    total: Arc<AtomicUsize>,
}
impl Drop for Observation {
    fn drop(&mut self) {
        self.total.fetch_sub(1, Ordering::AcqRel);
    }
}
impl AskObservation for Observation {
    fn latest(&self) -> Arc<AskRecord> {
        self.receiver.borrow().clone()
    }
    fn changed(&mut self, observed: u64) -> ApprovalFuture<'_, Arc<AskRecord>> {
        Box::pin(async move {
            while self.receiver.borrow().view.revision <= observed {
                self.receiver
                    .changed()
                    .await
                    .map_err(|_| ApprovalError::Unavailable)?;
            }
            Ok(self.receiver.borrow().clone())
        })
    }
}
impl ApprovalStore for MemoryApprovalStore {
    fn lookup_creation(&self, request: &CreateAskRequest) -> ApprovalFuture<'_, Option<AskRecord>> {
        let request = request.clone();
        Box::pin(async move {
            let data = self
                .data
                .lock()
                .map_err(|_| failure("approval memory store poisoned"))?;
            let Some(id) = data
                .creations
                .get(&(request.scope.clone(), request.idempotency_key.clone()))
            else {
                return Ok(None);
            };
            let entry = data
                .records
                .get(id)
                .ok_or_else(|| failure("creation index inconsistent"))?;
            if entry.record.creation != request {
                return Err(ApprovalError::IdempotencyConflict);
            }
            Ok(Some(entry.record.clone()))
        })
    }
    fn create_if_absent(
        &self,
        command: StoreCreate,
    ) -> ApprovalFuture<'_, StoreOutcome<CreateAskReceipt>> {
        Box::pin(async move {
            self.run(|data, events, now, wall| self.create(data, events, command, now, wall))
        })
    }
    fn get(&self, id: String) -> ApprovalFuture<'_, StoreOutcome<AskRecord>> {
        Box::pin(async move {
            self.run(|data, _, _, _| {
                data.records
                    .get(&id)
                    .map(|e| e.record.clone())
                    .ok_or(ApprovalError::NotFound)
            })
        })
    }
    fn get_pending_permission_asks(
        &self,
        query: PendingAskQuery,
    ) -> ApprovalFuture<'_, StoreOutcome<PendingAskPage>> {
        Box::pin(async move {
            self.run(|data, _, _, _| {
                if query.limit == 0 || query.limit > self.limits.page_limit {
                    return Err(ApprovalError::CapacityExceeded);
                }
                let mut requests = Vec::new();
                requests
                    .try_reserve(query.limit)
                    .map_err(|_| ApprovalError::CapacityExceeded)?;
                let mut next = None;
                if let Some(ids) = data.pending.get(&query.scope) {
                    let lower = query.after.map(Bound::Excluded).unwrap_or(Bound::Unbounded);
                    for id in ids.range((lower, Bound::Unbounded)) {
                        if requests.len() == query.limit {
                            next = requests.last().map(|v: &AskRequestView| v.id.clone());
                            break;
                        }
                        requests.push(
                            data.records
                                .get(id)
                                .ok_or_else(|| failure("pending index inconsistent"))?
                                .record
                                .view
                                .clone(),
                        );
                    }
                }
                Ok(PendingAskPage { requests, next })
            })
        })
    }
    fn count_pending_permission_asks(
        &self,
        session_id: String,
    ) -> ApprovalFuture<'_, StoreOutcome<usize>> {
        Box::pin(async move {
            self.run(|data, _, _, _| {
                Ok(data
                    .pending
                    .values()
                    .flatten()
                    .filter(|id| {
                        data.records.get(*id).is_some_and(|entry| {
                            routing_session(&entry.record.view) == Some(session_id.as_str())
                        })
                    })
                    .count())
            })
        })
    }
    fn list_pending(
        &self,
        session: Option<&str>,
        workspace: Option<&str>,
        directory: Option<&std::path::Path>,
    ) -> ApprovalFuture<'_, StoreOutcome<Vec<AskRequestView>>> {
        let session = session.map(str::to_owned);
        let workspace = workspace.map(str::to_owned);
        let directory = directory.map(std::path::Path::to_path_buf);
        Box::pin(async move {
            self.run(move |data, _, _, _| {
                let mut requests = Vec::new();
                for ids in data.pending.values() {
                    for id in ids {
                        let view = &data
                            .records
                            .get(id)
                            .ok_or_else(|| failure("pending index inconsistent"))?
                            .record
                            .view;
                        if session
                            .as_deref()
                            .is_some_and(|value| routing_session(view) != Some(value))
                        {
                            continue;
                        }
                        if workspace
                            .as_deref()
                            .is_some_and(|value| view.scope.workspace.as_deref() != Some(value))
                        {
                            continue;
                        }
                        if directory.as_deref().is_some_and(|value| {
                            view.scope
                                .directory
                                .as_deref()
                                .is_none_or(|recorded| !same_directory(recorded, value))
                        }) {
                            continue;
                        }
                        requests.push(view.clone());
                    }
                }
                Ok(requests)
            })
        })
    }
    fn transition(
        &self,
        id: String,
        command: AskCommand,
    ) -> ApprovalFuture<'_, StoreOutcome<ReplyReceipt>> {
        Box::pin(async move {
            self.run(|data, events, now, wall| {
                data.entry(&id, events, |entry, data, events| {
                    self.decide(entry, data, events, command, now, wall)
                })
            })
        })
    }
    fn observe(&self, id: String) -> ApprovalFuture<'_, StoreOutcome<Box<dyn AskObservation>>> {
        Box::pin(async move {
            self.run(|data, _, _, _| {
                let entry = data.records.get(&id).ok_or(ApprovalError::NotFound)?;
                if self.waiters.load(Ordering::Acquire) >= self.limits.waiter_limit
                    || entry.observe.receiver_count() >= self.limits.per_request_waiter_limit
                {
                    return Err(ApprovalError::CapacityExceeded);
                }
                self.waiters.fetch_add(1, Ordering::AcqRel);
                Ok(Box::new(Observation {
                    receiver: entry.observe.subscribe(),
                    total: self.waiters.clone(),
                }) as Box<dyn AskObservation>)
            })
        })
    }
    fn claim_effect(&self, id: String) -> ApprovalFuture<'_, StoreOutcome<Option<ClaimedEffect>>> {
        Box::pin(async move {
            self.run(|data, events, _, _| {
                if data.running >= self.limits.effect_concurrency {
                    return Ok(None);
                }
                data.entry(&id, events, |entry, data, _| {
                    if entry.claimed || entry.record.view.effect_state != AlwaysEffectState::Pending
                    {
                        return Ok(None);
                    }
                    let plan = entry
                        .record
                        .creation
                        .always_plan
                        .clone()
                        .ok_or_else(|| failure("effect plan missing"))?;
                    let deadline = entry
                        .record
                        .effect_deadline_mono
                        .ok_or_else(|| failure("effect deadline missing"))?;
                    entry.claimed = true;
                    data.running = data
                        .running
                        .checked_add(1)
                        .ok_or(ApprovalError::CapacityExceeded)?;
                    Ok(Some(ClaimedEffect {
                        request_id: id.clone(),
                        effect_id: format!("{id}:always"),
                        plan,
                        deadline_mono: deadline,
                    }))
                })
            })
        })
    }
    fn pending_effects(&self) -> ApprovalFuture<'_, Vec<String>> {
        Box::pin(async move {
            let data = self
                .data
                .lock()
                .map_err(|_| failure("approval memory store poisoned"))?;
            let mut ids = Vec::new();
            ids.try_reserve(data.records.len())
                .map_err(|_| ApprovalError::CapacityExceeded)?;
            for (id, entry) in &data.records {
                if entry.record.view.effect_state == AlwaysEffectState::Pending && !entry.claimed {
                    ids.push(id.clone());
                }
            }
            Ok(ids)
        })
    }
    fn complete_effect(
        &self,
        claim: ClaimedEffect,
        result: EffectApplyOutcome,
    ) -> ApprovalFuture<'_, StoreOutcome<AskRequestView>> {
        Box::pin(async move {
            self.run(|data, events, now, wall| {
                data.entry(&claim.request_id, events, |entry, data, events| {
                    if entry.record.view.effect_state != AlwaysEffectState::Pending {
                        return Ok(entry.record.view.clone());
                    }
                    if !entry.claimed
                        || claim.effect_id != format!("{}:always", entry.record.view.id)
                        || entry.record.creation.always_plan.as_ref() != Some(&claim.plan)
                    {
                        return Err(ApprovalError::InvalidRequest("invalid effect claim".into()));
                    }
                    finish_effect(entry, data, events, result, &self.limits, now, wall)?;
                    Ok(entry.record.view.clone())
                })
            })
        })
    }
    fn collect(&self) -> ApprovalFuture<'_, StoreOutcome<()>> {
        Box::pin(async move { self.run(|_, _, _, _| Ok(())) })
    }
    fn close_pending(
        &self,
        scope: Option<AskScope>,
        cause: Option<String>,
    ) -> ApprovalFuture<'_, StoreOutcome<CancelScopeReceipt>> {
        Box::pin(async move {
            self.run(|data,events,now,wall|{
            let mut ids=Vec::new();ids.try_reserve(data.records.len()).map_err(|_|ApprovalError::CapacityExceeded)?;
            for(id,entry)in &data.records{if scope.as_ref().is_none_or(|s|*s==entry.record.view.scope){ids.push(id.clone());}}
            let mut result=CancelScopeReceipt::default();
            for id in ids{
                data.entry(&id,events,|entry,data,events|{
                    match entry.record.view.state{
                        AskState::Pending=>{entry.record.view.cancelled_by=cause.clone();terminal(entry,data,events,AskState::Cancelled,&self.limits,now,wall)?;result.cancelled=result.cancelled.saturating_add(1);}
                        AskState::Expired if events.iter().any(|e|matches!(e,ApprovalEvent::Resolved(v) if v.id==entry.record.view.id && v.state==AskState::Expired))=>{result.expired=result.expired.saturating_add(1);}
                        _=>{result.skipped=result.skipped.saturating_add(1);}
                    }
                    if scope.is_none()&&entry.record.view.effect_state==AlwaysEffectState::Pending&&!entry.claimed{
                        finish_effect(entry,data,events,EffectApplyOutcome::NotApplied("approval closed before starting effect".into()),&self.limits,now,wall)?;
                    }Ok(())
                })?;
            }Ok(result)
        })
        })
    }
}
