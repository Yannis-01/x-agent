//! Ask 请求的业务编排：创建、回复、等待和取消。
//! 对外由 PermissionApprovalService 转发到这里；本模块不执行工具，也不直接写权限规则。
use super::{
    ApprovalLimits, check_permission_approval_plan::check_permission_approval_plan, config::millis,
};
use crate::contracts::permission_approval::*;
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::{
    collections::BTreeMap,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::Notify;

/// Prepared Cordis invocation, abandoned if the business transaction does not commit.
pub(crate) type PreparedEffect = Box<dyn FnOnce() -> Result<(), ApprovalError> + Send>;
pub(crate) type PrepareEffect =
    Arc<dyn Fn(String) -> Result<PreparedEffect, ApprovalError> + Send + Sync>;

/// 询问创建之前的扩展步骤：让其他插件补充随通知事件发出的扩展数据。
/// 步骤不可用时审批插件按没有扩展数据继续，不阻断询问。
pub(crate) type ExtendAsk = Arc<dyn Fn(ExtendAskInput) -> ExtendAskFuture + Send + Sync>;

/// 扩展步骤的输入：即将创建的请求的定位信息。
#[derive(Clone, Debug)]
pub(crate) struct ExtendAskInput {
    pub subject: String,
    pub workspace: Option<String>,
    pub session: Option<String>,
    pub call_id: Option<String>,
    pub tool_name: Option<String>,
}

/// 扩展步骤的返回：最终扩展数据。
pub(crate) type ExtendAskFuture =
    Pin<Box<dyn Future<Output = std::collections::BTreeMap<String, Value>> + Send + 'static>>;

/// 发布闸：记录正在提交的请求数量。一次提交从写入存储开始，到对应事件发出为止。
#[derive(Default)]
struct Publication {
    committing: AtomicUsize,
    idle: Notify,
}

/// 一次进行中的提交；离开作用域时结束提交，最后一个提交结束时唤醒等待方。
pub(super) struct CommitGuard<'a>(&'a Publication);
impl Drop for CommitGuard<'_> {
    fn drop(&mut self) {
        if self.0.committing.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

/// 我们定义的审批协调器，组合存储、长期授权处理器目录、通知和时钟。
/// 状态变化交给 Store 原子提交，协调器负责组织步骤。
pub struct PermissionApproval {
    pub(crate) store: Arc<dyn ApprovalStore>,
    pub(crate) handlers: Arc<dyn GetPermissionApprovalHandler>,
    pub(crate) events: Arc<dyn ApprovalEventSink>,
    pub(crate) clock: Arc<dyn ApprovalClock>,
    pub(crate) limits: ApprovalLimits,
    // 配置里的默认超时，配置变更后由插件更新。
    settings_timeout: super::config::SettingsTimeout,
    pub(super) ids: Arc<dyn AskIdSource>,
    pub(crate) prepare_effect: PrepareEffect,
    pub(crate) extend_ask: ExtendAsk,
    // 按会话作用域记录连续超时的次数。
    timeout_streaks: Mutex<BTreeMap<AskScope, u32>>,
    signal: EffectSignal,
    publication: Publication,
}
impl PermissionApproval {
    /// 使用配置里的默认超时；配置变更时插件通过它更新。
    pub(crate) fn with_settings_timeout(mut self, cell: super::config::SettingsTimeout) -> Self {
        self.settings_timeout = cell;
        self
    }
    pub(crate) fn new(
        config: &super::ApprovalConfig,
        store: Arc<dyn ApprovalStore>,
        handlers: Arc<dyn GetPermissionApprovalHandler>,
        events: Arc<dyn ApprovalEventSink>,
        prepare_effect: PrepareEffect,
        extend_ask: ExtendAsk,
        signal: EffectSignal,
    ) -> Self {
        Self {
            store,
            handlers,
            events,
            clock: config.clock.clone(),
            limits: config.limits.clone(),
            settings_timeout: super::config::settings_timeout(),
            ids: config.ids.clone(),
            prepare_effect,
            extend_ask,
            signal,
            timeout_streaks: Mutex::new(BTreeMap::new()),
            publication: Publication::default(),
        }
    }
    pub(crate) fn project<T>(&self, outcome: StoreOutcome<T>) -> Result<T, ApprovalError> {
        // 存储已经提交，随后才发布状态事实；通知不是审批结果的唯一来源。
        for event in outcome.events {
            self.events.publish(event);
        }
        outcome.result
    }
    /// 开始一次提交。提交结束之前，等待方即使看到结果就绪也不会返回，
    /// 因此调用方恢复执行时，这次提交的事件已经发出。
    pub(super) fn committing(&self) -> CommitGuard<'_> {
        self.publication.committing.fetch_add(1, Ordering::AcqRel);
        CommitGuard(&self.publication)
    }
    /// 等待已经开始的提交全部发出事件。
    async fn await_publication(&self) {
        loop {
            let notified = self.publication.idle.notified();
            if self.publication.committing.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }
    /// Process due records and dispatch accepted unstarted business effects through Cordis.
    pub async fn maintenance(&self) -> Result<(), ApprovalError> {
        let _commit = self.committing();
        self.project(self.store.collect().await?)?;
        for id in self.store.pending_effects().await? {
            let request_id = id.clone();
            match (self.prepare_effect)(id) {
                Ok(start) => {
                    if let Err(error) = start() {
                        agent_telemetry::event!(
                            Error,
                            "approval_maintenance_effect_start_failed",
                            approval_id = &request_id,
                        );
                        tracing::error!(
                            target: crate::LOG_TARGET,
                            request_id = %request_id,
                            "error.type" = approval_error_type(&error),
                            "approval_maintenance_effect_start_failed"
                        );
                    }
                }
                Err(error) => {
                    agent_telemetry::event!(
                        Error,
                        "approval_maintenance_effect_prepare_failed",
                        approval_id = &request_id,
                    );
                    tracing::error!(
                        target: crate::LOG_TARGET,
                        request_id = %request_id,
                        "error.type" = approval_error_type(&error),
                        "approval_maintenance_effect_prepare_failed"
                    )
                }
            }
        }
        Ok(())
    }
    /// Business callback used by the host when this approval scope closes.
    pub async fn close(&self) -> Result<CancelScopeReceipt, ApprovalError> {
        let _commit = self.committing();
        self.project(self.store.close_pending(None, None).await?)
    }
    pub(super) async fn read(&self, id: String) -> Result<AskRecord, ApprovalError> {
        self.maintenance().await?;
        let _commit = self.committing();
        self.project(self.store.get(id).await?)
    }
    /// 连续超时多少次后，在等待结果里附带“可能无人值守”的提示。
    const UNATTENDED_TIMEOUT_STREAK: u32 = 5;

    // 等待结束时更新该会话的连续超时计数；达到阈值时在结果里附带提示。
    fn settle_wait(&self, mut view: AskRequestView) -> AskRequestView {
        if view.state != AskState::Expired {
            return view;
        }
        let Ok(mut streaks) = self.timeout_streaks.lock() else {
            return view;
        };
        let streak = streaks.entry(view.scope.clone()).or_insert(0);
        *streak = streak.saturating_add(1);
        if *streak >= Self::UNATTENDED_TIMEOUT_STREAK && view.notes.try_reserve(1).is_ok() {
            view.notes.push("连续超时 5 次，可能无人值守".into());
        }
        view
    }

    fn reset_timeout_streak(&self, scope: &AskScope) {
        if let Ok(mut streaks) = self.timeout_streaks.lock() {
            streaks.remove(scope);
        }
    }

    /// 等待结果已经产生：请求已终态，并且长期授权效果也已结束。
    fn ready(view: &AskRequestView) -> bool {
        // “已批准”不一定意味着 Always 已完成；等待结果时要同时等长期效果结束。
        view.state != AskState::Pending && view.effect_state != AlwaysEffectState::Pending
    }
    fn size(&self, value: &str) -> Result<(), ApprovalError> {
        if value.len() > self.limits.payload_limit {
            return Err(ApprovalError::CapacityExceeded);
        }
        Ok(())
    }
    /// 校验其他插件补充的扩展数据：和展示材料共用一个大小上限，嵌套深度不超过 64 层。
    pub(super) fn validate_extras(
        &self,
        extras: &BTreeMap<String, Value>,
    ) -> Result<(), ApprovalError> {
        let mut remaining = self.limits.payload_limit;
        for (key, value) in extras {
            remaining = remaining
                .checked_sub(key.len())
                .ok_or(ApprovalError::CapacityExceeded)?;
            value_size(value, 0, &mut remaining)?;
        }
        Ok(())
    }

    pub(super) fn validate_request(&self, r: &CreateAskRequest) -> Result<(), ApprovalError> {
        for value in [
            &r.scope.subject,
            &r.idempotency_key,
            &r.correlation.category,
            &r.correlation.operation_id,
        ] {
            if value.trim().is_empty() {
                return Err(ApprovalError::InvalidRequest(
                    "empty request identity".into(),
                ));
            }
            self.size(value)?;
        }
        if r.scope.session.as_deref().is_some_and(str::is_empty)
            || r.scope.workspace.as_deref().is_some_and(str::is_empty)
        {
            return Err(ApprovalError::InvalidRequest(
                "empty scope component".into(),
            ));
        }
        // 未配置、或配置为 0 时永不超时。
        let timeout = match r
            .timeout
            .or(self.limits.default_timeout)
            .or_else(|| super::config::configured_timeout(&self.settings_timeout))
        {
            Some(duration) if duration.is_zero() => None,
            other => other,
        };
        if let Some(duration) = timeout {
            millis(duration)?;
            if duration > self.limits.max_timeout {
                return Err(ApprovalError::InvalidRequest(
                    "timeout exceeds maximum".into(),
                ));
            }
        }
        let mut remaining = self.limits.payload_limit;
        for s in [&r.presentation.title, &r.presentation.message] {
            remaining = remaining
                .checked_sub(s.len())
                .ok_or(ApprovalError::CapacityExceeded)?;
        }
        value_size(&r.presentation.details, 0, &mut remaining)?;
        if let Some(p) = &r.always_plan {
            for s in [&p.handler_id, &p.plan_schema, &p.authorization_summary] {
                remaining = remaining
                    .checked_sub(s.len())
                    .ok_or(ApprovalError::CapacityExceeded)?;
            }
            value_size(&p.parameters, 0, &mut remaining)?;
        }
        Ok(())
    }
    fn validate_command(
        &self,
        id: &str,
        key: &str,
        message: Option<&str>,
    ) -> Result<(), ApprovalError> {
        if id.trim().is_empty() || key.trim().is_empty() {
            return Err(ApprovalError::InvalidRequest(
                "empty command identity".into(),
            ));
        }
        self.size(id)?;
        self.size(key)?;
        if let Some(m) = message {
            self.size(m)?;
        }
        Ok(())
    }
    async fn reply_effect(
        &self,
        record: &AskRecord,
    ) -> (EffectPreparation, Option<PreparedEffect>) {
        let Some(plan) = &record.creation.always_plan else {
            return (EffectPreparation::None, None);
        };
        match self
            .handlers
            .get_permission_approval_handler(&plan.handler_id)
            .await
        {
            Ok(handler) if check_permission_approval_plan(handler.as_ref(), plan) => {
                match (self.prepare_effect)(record.view.id.clone()) {
                    Ok(prepared) => (EffectPreparation::Queue, Some(prepared)),
                    Err(error) => {
                        agent_telemetry::event!(
                            Error,
                            "approval_reply_effect_prepare_failed",
                            approval_id = &record.view.id,
                        );
                        tracing::error!(
                            target: crate::LOG_TARGET,
                            request_id = %record.view.id,
                            "error.type" = approval_error_type(&error),
                            handler_id = crate::diagnostic_id(&plan.handler_id),
                            "approval_reply_effect_prepare_failed"
                        );
                        (
                            EffectPreparation::NotApplied(
                                "effect processing unavailable before starting".into(),
                            ),
                            None,
                        )
                    }
                }
            }
            _ => {
                agent_telemetry::event!(
                    Error,
                    "approval_reply_effect_prepare_failed",
                    approval_id = &record.view.id,
                );
                tracing::error!(
                    target: crate::LOG_TARGET,
                    request_id = %record.view.id,
                    handler_id = crate::diagnostic_id(plan.handler_id.as_str()),
                    "error.type" = "effect_handler_unavailable",
                    "approval_reply_effect_prepare_failed"
                );
                (
                    EffectPreparation::NotApplied(
                        "handler unavailable or plan schema unsupported".into(),
                    ),
                    None,
                )
            }
        }
    }
}

fn approval_error_type(error: &ApprovalError) -> &'static str {
    match error {
        ApprovalError::InvalidRequest(_) => "invalid_request",
        ApprovalError::InvalidChoice => "invalid_choice",
        ApprovalError::UnsupportedChoice => "unsupported_choice",
        ApprovalError::NotFound => "not_found",
        ApprovalError::IdempotencyConflict => "idempotency_conflict",
        ApprovalError::AlreadyFinalized(_) => "already_finalized",
        ApprovalError::Gone(_) => "gone",
        ApprovalError::CapacityExceeded => "capacity_exceeded",
        ApprovalError::RandomnessUnavailable => "randomness_unavailable",
        ApprovalError::Unavailable => "unavailable",
        ApprovalError::StoreFailure(_) => "store_failure",
    }
}
fn value_size(value: &Value, depth: usize, remaining: &mut usize) -> Result<(), ApprovalError> {
    if depth > 64 {
        return Err(ApprovalError::InvalidRequest(
            "presentation nesting limit".into(),
        ));
    }
    let amount = match value {
        Value::String(s) => s.len(),
        Value::Number(_) => 32,
        Value::Bool(_) => 5,
        Value::Null => 4,
        Value::Array(values) => {
            for v in values {
                value_size(v, depth.saturating_add(1), remaining)?;
            }
            values.len()
        }
        Value::Object(values) => {
            for (k, v) in values {
                *remaining = remaining
                    .checked_sub(k.len())
                    .ok_or(ApprovalError::CapacityExceeded)?;
                value_size(v, depth.saturating_add(1), remaining)?;
            }
            values.len()
        }
    };
    *remaining = remaining
        .checked_sub(amount)
        .ok_or(ApprovalError::CapacityExceeded)?;
    Ok(())
}
impl ManagePermissionApproval for PermissionApproval {
    fn create_permission_ask(
        &self,
        request: CreateAskRequest,
    ) -> ApprovalFuture<'_, CreateAskReceipt> {
        Box::pin(super::create_permission_ask::create_permission_ask(
            self, request,
        ))
    }
    fn get_permission_ask(&self, id: String) -> ApprovalFuture<'_, AskRequestView> {
        Box::pin(async move { Ok(self.read(id).await?.view) })
    }
    fn get_pending_permission_asks(
        &self,
        query: PendingAskQuery,
    ) -> ApprovalFuture<'_, PendingAskPage> {
        Box::pin(async move {
            self.maintenance().await?;
            let _commit = self.committing();
            self.project(self.store.get_pending_permission_asks(query).await?)
        })
    }
    fn count_pending_permission_asks(&self, session_id: String) -> ApprovalFuture<'_, usize> {
        Box::pin(async move {
            if session_id.is_empty() {
                return Err(ApprovalError::InvalidRequest("session ID is empty".into()));
            }
            self.maintenance().await?;
            let _commit = self.committing();
            self.project(self.store.count_pending_permission_asks(session_id).await?)
        })
    }
    fn list_pending_permissions(
        &self,
        query: ListPendingPermissionsQuery,
    ) -> ApprovalFuture<'_, PendingPermissions> {
        // 按调用方给出的条件过滤，不限制返回数量。
        Box::pin(async move {
            self.maintenance().await?;
            let _commit = self.committing();
            let requests = self.project(
                self.store
                    .list_pending(
                        query.session.as_deref(),
                        query.workspace.as_deref(),
                        query.directory.as_deref().map(std::path::Path::new),
                    )
                    .await?,
            )?;
            Ok(PendingPermissions {
                permissions: requests.iter().map(PendingPermission::from_view).collect(),
            })
        })
    }
    fn reply_permission_approval(&self, command: ReplyAsk) -> ApprovalFuture<'_, ReplyReceipt> {
        Box::pin(async move {
            // 1. 先检查回复权限和命令格式，再读取同一 scope 下的请求。
            self.validate_command(
                &command.request_id,
                &command.command_id,
                command.message.as_deref(),
            )?;
            let record = self.read(command.request_id.clone()).await?;
            // 2. 仅在待处理请求允许 Always 时准备效果调用；准备不等于开始执行。
            let (prepared, start) = if record.view.state == AskState::Pending
                && command.choice == ReplyChoice::Always
                && record.view.allowed_replies.contains(&ReplyChoice::Always)
            {
                self.reply_effect(&record).await
            } else {
                (EffectPreparation::None, None)
            };
            // 3. 在 Store 中原子处理状态竞争、命令重放及效果记录，防止重复接受决定。
            let _commit = self.committing();
            let outcome = self
                .store
                .transition(
                    command.request_id.clone(),
                    AskCommand::Reply(command, prepared),
                )
                .await?;
            let result = self.project(outcome)?;
            // 4. 仅本次确实提交了新决定，才启动已接受的长期效果。
            // 执行交给 Cordis 受管回调；Reply 客户端断开不会撤销已接受的决定。
            if result.applied
                && result.request.effect_state == AlwaysEffectState::Pending
                && let Some(start) = start
            {
                if let Err(error) = start() {
                    agent_telemetry::event!(
                        Error,
                        "approval_reply_effect_start_failed",
                        approval_id = &result.request.id,
                    );
                    tracing::error!(
                        target: crate::LOG_TARGET,
                        request_id = %result.request.id,
                        "error.type" = approval_error_type(&error),
                        "approval_reply_effect_start_failed"
                    );
                }
            }
            // 5. 用户拒绝一个请求后，级联取消同一会话作用域内其他等待中的请求，并记录引起取消的请求；
            //    批准只影响当前请求。用户正常回复后重置该会话的连续超时计数。
            if result.applied {
                if result.request.state == AskState::Rejected {
                    let _commit = self.committing();
                    self.project(
                        self.store
                            .close_pending(
                                Some(result.request.scope.clone()),
                                Some(result.request.id.clone()),
                            )
                            .await?,
                    )?;
                }
                self.reset_timeout_streak(&result.request.scope);
            }
            Ok(result)
        })
    }
    fn wait_permission_approval(&self, id: String) -> ApprovalFuture<'_, AskResolution> {
        Box::pin(async move {
            // 已有最终结果就直接返回；因此 Reply 先于 wait 到达也不会丢失。
            let first = self.read(id.clone()).await?;
            if Self::ready(&first.view) {
                self.await_publication().await;
                return Ok(self.settle_wait(first.view));
            }
            // observe 原子读取并建立观察，避免“读取后、订阅前”错过状态变化。
            // 每个等待者独立观察同一条记录，不会执行工具或重复应用授权。
            let mut observation = self.project(self.store.observe(id).await?)?;
            let mut closing = false;
            loop {
                let current = observation.latest();
                if Self::ready(&current.view) {
                    // 状态就绪只说明存储已提交；等这次提交的事件发出后再放行调用方。
                    self.await_publication().await;
                    return Ok(self.settle_wait(current.view.clone()));
                }
                if closing {
                    observation.changed(current.view.revision).await?;
                } else {
                    tokio::select! {
                        result=observation.changed(current.view.revision)=>{result?;}
                        _=self.signal.cancelled()=>{self.close().await?;closing=true;}
                    }
                }
            }
        })
    }
    fn cancel_permission_ask(&self, command: CancelAsk) -> ApprovalFuture<'_, CancelReceipt> {
        Box::pin(async move {
            self.validate_command(&command.request_id, &command.command_id, None)?;
            self.read(command.request_id.clone()).await?;
            let _commit = self.committing();
            self.project(
                self.store
                    .transition(command.request_id.clone(), AskCommand::Cancel(command))
                    .await?,
            )
        })
    }
    fn cancel_scope_permission_asks(
        &self,
        scope: AskScope,
    ) -> ApprovalFuture<'_, CancelScopeReceipt> {
        Box::pin(async move {
            let _commit = self.committing();
            self.project(self.store.close_pending(Some(scope), None).await?)
        })
    }
}
