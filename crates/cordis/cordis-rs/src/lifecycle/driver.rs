//! 每个 Fiber 的生命周期仲裁与依赖收敛。

use super::{
    Command, DisposeReport, Fiber, FiberFailure, FiberSnapshot, FiberState, GenerationId,
    LifecycleError, NEXT_GENERATION, TerminalOutcome, UpdateControls, UpdateError, UpdateOutcome,
    UpdatePreview, UpdateVeto, allocate, in_fiber,
};
use crate::{
    CleanupFailure, PluginRunContext,
    effect::Generation,
    observation::{LogLevel, ObservationKind},
    panic_boundary,
    plugin::{BoxError, PluginPayload},
    service::{BoundDependency, DependencyTarget},
};
use futures_util::FutureExt;
use std::{panic::AssertUnwindSafe, sync::Arc};
use tokio::sync::mpsc;

struct Candidate {
    id: GenerationId,
    generation: Arc<Generation>,
    context: PluginRunContext,
    controls: Arc<UpdateControls>,
}

struct Driver {
    fiber: Arc<Fiber>,
    dependencies: Vec<BoundDependency>,
    target: Option<Vec<DependencyTarget>>,
    candidate: Option<Candidate>,
    terminal_failures: Arc<[CleanupFailure]>,
    config_ready: bool,
    config_groups: Vec<crate::ResourceGroup>,
}

pub(super) fn run(
    fiber: Arc<Fiber>,
    commands: mpsc::UnboundedReceiver<Command>,
) -> impl std::future::Future<Output = ()> + Send + 'static {
    let dependencies = {
        let payload = fiber
            .control
            .lock()
            .unwrap()
            .payload
            .clone()
            .expect("已准入 Fiber 保留准备值");
        fiber.context.bind(payload.dependencies())
    };
    let mut driver = Driver {
        fiber,
        dependencies,
        target: None,
        candidate: None,
        terminal_failures: Arc::from([]),
        config_ready: false,
        config_groups: Vec::new(),
    };

    // 所有权在创建 Future 时交付，覆盖执行器从未 poll 此任务的情况。
    async move { driver.drive(commands).await }
}

impl Driver {
    async fn drive(&mut self, mut commands: mpsc::UnboundedReceiver<Command>) {
        while !self.fiber.is_stopping() {
            // 先订阅再解析，覆盖解析到等待期间发生的发布变更。
            let watched = self.dependencies.clone();
            let mut dependencies = self.fiber.context.watch(&watched);
            self.reconcile(false).await;
            if self.fiber.is_stopping() {
                break;
            }
            if self.dependencies != watched {
                continue;
            }
            tokio::select! {
                biased;
                _ = self.fiber.wait_stop() => break,
                _ = dependencies.changed() => continue,
                command = commands.recv() => {
                    if let Some(command) = command {
                        self.process(command).await;
                    } else {
                        self.fiber.request_stop();
                        break;
                    }
                }
            }
        }

        commands.close();
        drop(commands);
        self.finish().await;
    }
    async fn process(&mut self, command: Command) {
        match command {
            Command::Ready(reply) if !reply.is_closed() => {
                self.reconcile(false).await;
                let _ = reply.send(self.stable_snapshot());
            }
            Command::Restart(reply) if !reply.is_closed() => {
                self.reconcile(true).await;
                let _ = reply.send(self.stable_snapshot());
            }
            Command::Update {
                base_revision,
                payload,
                mut reply,
            } if !reply.is_closed() => {
                let result = self.update(base_revision, payload, &mut reply).await;
                let _ = reply.send(result);
            }
            _ => {}
        }
    }

    async fn update(
        &mut self,
        base_revision: u64,
        template: PluginPayload,
        reply: &mut tokio::sync::oneshot::Sender<Result<UpdateOutcome, UpdateError>>,
    ) -> Result<UpdateOutcome, UpdateError> {
        let revision = self.fiber.control.lock().unwrap().config_revision;
        if revision != base_revision {
            return Err(LifecycleError::StaleChange.into());
        }
        let next_revision = revision
            .checked_add(1)
            .expect("configuration revision exhausted");
        enum Approval {
            Drift,
            Fail(LifecycleError),
            Veto(UpdateVeto),
            Commit(Option<PluginPayload>, crate::UpdateDecision),
        }
        let (old_payload, decision, payload, resolution) = 'approval: loop {
            self.reconcile(false).await;
            if self.fiber.is_stopping() || reply.is_closed() {
                return Err(LifecycleError::Closing.into());
            }
            let mut changes = self.fiber.context.watch(&self.dependencies);
            let target = self
                .fiber
                .context
                .resolve(self.fiber.id, &self.dependencies);
            if self.target.as_ref() != Some(&target) {
                continue;
            }
            let handle = crate::FiberHandle::from_fiber(self.fiber.clone());
            let mut resolution =
                crate::configuration::resolve(&handle, &template, crate::ConfigPhase::Update, None)
                    .map_err(|e| LifecycleError::UpdateDenied(Box::new(e)))?;
            let prepared = resolution
                .take_value()
                .and_then(|value| template.with_value(&value));
            let payload = match prepared {
                Ok(payload) => payload,
                Err(error) => {
                    resolution.discard().await;
                    return Err(LifecycleError::UpdateDenied(Box::new(error)).into());
                }
            };
            let preview = UpdatePreview {
                fiber_id: self.fiber.id,
                config_revision: revision,
                candidate_config_revision: next_revision,
                previous_input: self
                    .fiber
                    .control
                    .lock()
                    .unwrap()
                    .payload
                    .as_ref()
                    .expect("live payload")
                    .erased_input(),
                candidate_input: payload.erased_input(),
                plugin_type: payload.plugin_type(),
            };
            let verdict = if let Some(candidate) = &self.candidate {
                let review = candidate.controls.review(preview);
                tokio::pin!(review);
                loop {
                    tokio::select! {
                        biased;
                        _ = self.fiber.wait_stop() => { resolution.discard().await; return Err(LifecycleError::Closing.into()); },
                        _ = reply.closed() => { resolution.discard().await; return Err(LifecycleError::Closing.into()); },
                        _ = changes.changed() => {
                            if self.fiber.context.resolve(self.fiber.id, &self.dependencies) != target {
                                resolution.discard().await; continue 'approval;
                            }
                        }
                        result = &mut review => break result,
                    }
                }
            } else {
                Ok(crate::UpdateDecision::Restart)
            };
            let approval = {
                let mut control = self.fiber.control.lock().unwrap();
                if control.terminal || reply.is_closed() {
                    Approval::Fail(LifecycleError::Closing)
                } else {
                    let catalog = self.fiber.context.inner().catalog();
                    if !catalog.services.matches(&self.dependencies, &target) {
                        Approval::Drift
                    } else {
                        match verdict {
                            Err(LifecycleError::UpdateDenied(reason)) => {
                                Approval::Veto(UpdateVeto {
                                    snapshot: Box::new(self.fiber.snapshot()),
                                    reason: reason.into(),
                                })
                            }
                            Err(error) => Approval::Fail(error),
                            Ok(decision) => {
                                let decision = if control
                                    .payload
                                    .as_ref()
                                    .expect("live payload")
                                    .dependencies()
                                    .same_requirements(payload.dependencies())
                                {
                                    decision
                                } else {
                                    crate::UpdateDecision::Restart
                                };
                                control.config_revision = next_revision;
                                Approval::Commit(control.payload.replace(payload.clone()), decision)
                            }
                        }
                    }
                }
            };
            match approval {
                Approval::Drift => {
                    resolution.discard().await;
                    continue;
                }
                Approval::Fail(error) => {
                    resolution.discard().await;
                    return Err(error.into());
                }
                Approval::Veto(veto) => {
                    resolution.discard().await;
                    return Ok(UpdateOutcome::Vetoed(veto));
                }
                Approval::Commit(old, decision) => break (old, decision, payload, resolution),
            }
        };
        drop(old_payload);
        self.dependencies = self.fiber.context.bind(payload.dependencies());
        if decision == crate::UpdateDecision::Keep && self.candidate.is_some() {
            if let Some(group) = resolution.commit() {
                self.config_groups.push(group);
            }
            self.target = self.target.take().map(|targets| {
                self.dependencies
                    .iter()
                    .map(|dependency| {
                        targets
                            .iter()
                            .find(|t| &t.dependency == dependency)
                            .expect("Keep preserves dependency requirements")
                            .clone()
                    })
                    .collect()
            });
            let generation = self.candidate.as_ref().map(|c| c.id);
            self.publish(FiberState::Active, generation, Vec::new(), None);
        } else {
            resolution.discard().await;
            self.reconcile(true).await;
        }
        self.stable_snapshot()
            .map(UpdateOutcome::Committed)
            .map_err(|cause| UpdateError::AfterCommit {
                revision: next_revision,
                cause,
            })
    }

    fn stable_snapshot(&self) -> Result<FiberSnapshot, LifecycleError> {
        if self.fiber.is_stopping() {
            Err(LifecycleError::Closing)
        } else {
            Ok(self.fiber.snapshot())
        }
    }

    async fn reconcile(&mut self, mut force: bool) {
        if force && self.candidate.is_none() {
            for group in self.config_groups.drain(..) {
                let _ = group.close().await;
            }
            self.config_ready = false;
        }
        while !self.fiber.is_stopping() {
            let mut watch = self.fiber.context.watch(&self.dependencies);
            let target = self
                .fiber
                .context
                .resolve(self.fiber.id, &self.dependencies);
            if !force && self.target.as_ref() == Some(&target) {
                return;
            }
            force = false;
            self.target = Some(target.clone());
            self.retire_candidate(true).await;

            if self.fiber.is_stopping() {
                return;
            }
            if !self.config_ready {
                let base = self
                    .fiber
                    .control
                    .lock()
                    .unwrap()
                    .payload
                    .clone()
                    .expect("live payload");
                let handle = crate::FiberHandle::from_fiber(self.fiber.clone());
                let prepared = match crate::configuration::resolve(
                    &handle,
                    &base,
                    crate::ConfigPhase::Apply,
                    None,
                ) {
                    Ok(mut resolution) => match resolution
                        .take_value()
                        .and_then(|value| base.with_value(&value))
                    {
                        Ok(payload) => Ok((payload, resolution)),
                        Err(error) => {
                            resolution.discard().await;
                            Err(error)
                        }
                    },
                    Err(error) => Err(error),
                };
                match prepared {
                    Ok((payload, resolution)) => {
                        let old = {
                            let mut control = self.fiber.control.lock().unwrap();
                            if control.terminal {
                                return;
                            }
                            control.payload.replace(payload.clone())
                        };
                        drop(old);
                        self.dependencies = self.fiber.context.bind(payload.dependencies());
                        if let Some(group) = resolution.commit() {
                            self.config_groups.push(group);
                        }
                        self.config_ready = true;
                        self.target = None;
                        continue;
                    }
                    Err(error) => {
                        let failure = Arc::new(FiberFailure {
                            generation_id: GenerationId(allocate(&NEXT_GENERATION)),
                            cause: Arc::new(error),
                            cleanup_failures: Arc::from([]),
                        });
                        self.publish_live(
                            FiberState::Failed,
                            None,
                            Vec::new(),
                            Some(failure),
                            &target,
                        );
                        return;
                    }
                }
            }
            if self
                .fiber
                .context
                .resolve(self.fiber.id, &self.dependencies)
                != target
            {
                self.target = None;
                continue;
            }
            let missing: Vec<_> = target
                .iter()
                .filter_map(DependencyTarget::missing_name)
                .collect();
            if !missing.is_empty() {
                if self.publish_live(FiberState::Pending, None, missing, None, &target) {
                    return;
                }
                self.target = None;
                continue;
            }

            let Some((payload, candidate)) = self.begin_candidate(&target) else {
                return;
            };
            let generation_id = candidate.id;
            let ctx = candidate.context.clone();
            self.candidate = Some(candidate);
            if !self.publish_live(
                FiberState::Loading,
                Some(generation_id),
                Vec::new(),
                None,
                &target,
            ) {
                self.target = None;
                continue;
            }

            let result = {
                let application_ctx = ctx.clone();
                let application_payload = payload.clone();
                let application_fiber = self.fiber.clone();
                let application_dependencies = self.dependencies.clone();
                let mut application_target = target.clone();
                let mut body = Box::pin(in_fiber(
                    self.fiber.id,
                    AssertUnwindSafe(
                        async move { application_payload.apply(application_ctx).await },
                    )
                    .catch_unwind(),
                ));
                let guarded = std::future::poll_fn(move |cx| {
                    if application_fiber.is_stopping() {
                        return std::task::Poll::Ready(None);
                    }
                    let unchanged = application_fiber
                        .context
                        .inner()
                        .catalog()
                        .services
                        .matches(&application_dependencies, &application_target);
                    if !unchanged {
                        // Recheck only changed evidence, outside framework locks.
                        // An unchanged consumer verdict must not restart apply.
                        let current = application_fiber
                            .context
                            .resolve(application_fiber.id, &application_dependencies);
                        if current != application_target {
                            return std::task::Poll::Ready(None);
                        }
                        application_target = current;
                    }
                    if application_fiber.is_stopping() {
                        std::task::Poll::Ready(None)
                    } else {
                        body.as_mut().poll(cx).map(Some)
                    }
                });
                let (application, abort) = self.fiber.context.inner().microtasks.start(guarded);
                let cancel = abort.clone();
                let application = crate::microtask::scoped(application, abort);
                tokio::pin!(application);
                loop {
                    tokio::select! {
                        biased;
                        _ = self.fiber.wait_stop() => {
                            cancel.cancel();
                            cancel.wait().await;
                            return;
                        },
                        _ = watch.changed() => {
                            if self.fiber.context.resolve(self.fiber.id, &self.dependencies) != target {
                                cancel.cancel();
                                cancel.wait().await;
                                break None;
                            }
                        }
                        result = &mut application => {
                            let result = match result {
                                Ok(Some(result)) => result.unwrap_or_else(|payload| {
                                    panic_boundary::discard(payload);
                                    Err(Box::new(ApplyPanicked))
                                }),
                                Ok(None) => break None,
                                Err(error) => Err(Box::new(error) as BoxError),
                            };
                            break Some(result);
                        }
                    }
                }
            };
            // apply Future 已完成或被撤销。提交必须重新校验精确依赖目标。
            if let Some(result) = result {
                let next =
                    self.next_snapshot(FiberState::Active, Some(generation_id), Vec::new(), None);
                let publication = result.and_then(|()| {
                    ctx.commit(&self.dependencies, &target, || {
                        self.fiber.replace_snapshot(next.clone())
                    })
                    .map_err(BoxError::from)
                });
                match publication {
                    Ok(Some(previous)) => {
                        let previous_state = previous.state;
                        drop(previous);
                        self.notify(next, previous_state);
                        return;
                    }
                    Ok(None) => {}
                    Err(cause) => {
                        let cleanup_failures = self.retire_candidate(false).await;
                        if self.fiber.is_stopping() {
                            return;
                        }
                        let failure = Arc::new(FiberFailure {
                            generation_id,
                            cause: Arc::from(cause),
                            cleanup_failures,
                        });
                        if self.publish_live(
                            FiberState::Failed,
                            None,
                            Vec::new(),
                            Some(failure),
                            &target,
                        ) {
                            return;
                        }
                    }
                }
            }
            self.target = None;
        }
    }

    fn begin_candidate(&self, expected: &[DependencyTarget]) -> Option<(PluginPayload, Candidate)> {
        let fiber = &self.fiber;
        let generation = Generation::new(fiber.context.inner().executor.clone(), Some(fiber.id));
        let controls = Arc::new(UpdateControls::default());
        let (payload, context) = {
            let mut control = fiber.control.lock().unwrap();
            if control.terminal {
                return None;
            }
            // Do not expose a sealable generation before its framework-owned
            // resources and release hooks have been installed. No plugin callback
            // runs during this construction; request_stop uses this same gate.
            let context = fiber.context.new_scope(
                fiber.id,
                generation.clone(),
                controls.clone(),
                &self.dependencies,
                expected,
            );
            control.generation = Some(generation.clone());
            control.live_context = Some((*context).clone());
            (
                control.payload.clone().expect("非终止 Fiber 保留准备值"),
                context,
            )
        };
        Some((
            payload,
            Candidate {
                id: GenerationId(allocate(&NEXT_GENERATION)),
                generation,
                context,
                controls,
            },
        ))
    }

    async fn retire_candidate(&mut self, publish_unloading: bool) -> Arc<[CleanupFailure]> {
        let Some(candidate) = self.candidate.as_ref() else {
            return Arc::from([]);
        };
        candidate.context.retire();
        let fiber_effects = {
            let control = self.fiber.control.lock().unwrap();
            control.fiber_effects.seal_gate();
            control.fiber_effects.clone()
        };
        if publish_unloading {
            self.publish(FiberState::Unloading, Some(candidate.id), Vec::new(), None);
        }
        let mut combined = candidate.generation.close().await.to_vec();
        combined.extend(fiber_effects.close().await.iter().cloned());
        let failures: Arc<[CleanupFailure]> = combined.into();
        self.config_ready = false;
        self.config_groups.clear();
        let old = {
            let mut control = self.fiber.control.lock().unwrap();
            if !control.terminal {
                control.fiber_effects = self.fiber.fresh_effects();
            }
            (control.generation.take(), control.live_context.take())
        };
        drop(old);
        for failure in failures.iter() {
            // 日志仅格式化框架元数据。插件提供的原始错误留在清理报告中。
            self.fiber.context.inner().observations.log(
                LogLevel::Warn,
                "cordis.lifecycle",
                format!(
                    "Fiber {:?} 代次 {:?}：清理 {} 失败：{}",
                    self.fiber.id,
                    candidate.id,
                    failure.label(),
                    failure.kind().diagnostic_reason()
                ),
            );
        }
        if self.fiber.is_stopping() {
            self.terminal_failures = failures.clone();
        }
        self.candidate.take();
        failures
    }

    fn next_snapshot(
        &self,
        state: FiberState,
        generation_id: Option<GenerationId>,
        missing_dependencies: Vec<&'static str>,
        failure: Option<Arc<FiberFailure>>,
    ) -> FiberSnapshot {
        let previous = self.fiber.snapshot();
        let config_revision = self.fiber.control.lock().unwrap().config_revision;
        FiberSnapshot {
            state,
            generation_id,
            missing_dependencies,
            failure,
            config_revision,
            revision: previous.revision.checked_add(1).expect("状态修订耗尽"),
            ..previous
        }
    }

    fn publish(
        &self,
        state: FiberState,
        generation_id: Option<GenerationId>,
        missing_dependencies: Vec<&'static str>,
        failure: Option<Arc<FiberFailure>>,
    ) -> FiberSnapshot {
        let next = self.next_snapshot(state, generation_id, missing_dependencies, failure);
        let previous = self.fiber.replace_snapshot(next.clone());
        let previous_state = previous.state;
        drop(previous);
        self.notify(next.clone(), previous_state);
        next
    }

    fn publish_live(
        &self,
        state: FiberState,
        generation_id: Option<GenerationId>,
        missing_dependencies: Vec<&'static str>,
        failure: Option<Arc<FiberFailure>>,
        target: &[DependencyTarget],
    ) -> bool {
        let next = self.next_snapshot(state, generation_id, missing_dependencies, failure);
        let previous = {
            // 终止闸门和依赖目录都要通过复核。快照提交后才允许唤醒观察者。
            let control = self.fiber.control.lock().unwrap();
            if control.terminal {
                return false;
            }
            let catalog = self.fiber.context.inner().catalog();
            if !catalog.services.matches(&self.dependencies, target) {
                return false;
            }
            self.fiber.replace_snapshot(next.clone())
        };
        let previous_state = previous.state;
        drop(previous);
        self.notify(next, previous_state);
        true
    }

    fn notify(&self, snapshot: FiberSnapshot, previous: FiberState) {
        self.fiber.notify_revision(snapshot.revision);
        self.fiber
            .context
            .inner()
            .observations
            .publish(ObservationKind::FiberStateChanged(snapshot.clone()));
        if previous == snapshot.state {
            return;
        }
        // No catalog, control or snapshot lock may be held across plugin code.
        // This also works for Disposed, after the registry entry is removed.
        let context = &self.fiber.context;
        if let Ok(dispatch) =
            context.select::<crate::InternalStatus>(crate::EventRouting::Broadcast)
        {
            let observations = context.inner().observations.clone();
            let _ = dispatch.emit_now_contained(
                crate::StatusChange {
                    fiber: crate::FiberHandle::from_fiber(self.fiber.clone()),
                    previous,
                    current: snapshot,
                },
                move |_| {
                    observations.log(LogLevel::Error, "internal/status", "status listener failed")
                },
            );
        }
    }

    async fn finish(&mut self) {
        // Another worker can see terminal before the stop notification returns.
        // Never begin cleanup while that synchronous notification is in flight.
        self.fiber.wait_stop().await;
        if self.candidate.is_some() {
            self.retire_candidate(true).await;
        } else {
            let effects = self.fiber.control.lock().unwrap().fiber_effects.clone();
            self.terminal_failures = effects.close().await;
        }
        if self.fiber.snapshot().state != FiberState::Unloading {
            self.publish(FiberState::Unloading, None, Vec::new(), None);
        }
        let payload = self.fiber.control.lock().unwrap().payload.take();
        drop(payload);
        let runtime = self.fiber.context.inner();
        runtime.registry.remove(self.fiber.id);
        let final_snapshot = self.publish(FiberState::Disposed, None, Vec::new(), None);
        self.fiber.notify_plugin(crate::PluginChangeKind::Removed);
        runtime.observations.publish(ObservationKind::FiberRemoved {
            fiber_id: self.fiber.id,
        });
        self.fiber
            .disposed
            .send_replace(Some(TerminalOutcome::Disposed(DisposeReport {
                final_snapshot,
                cleanup_failures: self.terminal_failures.clone(),
            })));
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        if self.fiber.disposed.borrow().is_some() {
            return;
        }
        // 终止异常时撤回目录，并交付执行器仍可运行的清理。调度器不会等待已停止的执行器。
        self.fiber.request_stop();
        if let Some(candidate) = self.candidate.take() {
            // 撤回可能释放用户资源，析构 panic 不能打断已登记的清理交付。
            let _ = panic_boundary::run(|| candidate.context.retire());
            let _ = panic_boundary::run(|| drop(candidate));
        }
        let (payload, generation, context, fiber_effects) = {
            let mut control = self.fiber.control.lock().unwrap();
            (
                control.payload.take(),
                control.generation.take(),
                control.live_context.take(),
                control.fiber_effects.clone(),
            )
        };
        if let Some(generation) = generation {
            generation.start_close();
            fiber_effects.set_close_barrier(async move {
                let _ = generation.close().await;
            });
        }
        fiber_effects.start_close();
        let _ = panic_boundary::run(|| drop(payload));
        let _ = panic_boundary::run(|| drop(context));
        let runtime = self.fiber.context.inner();
        runtime.registry.remove(self.fiber.id);
        self.fiber.notify_plugin(crate::PluginChangeKind::Removed);
        runtime.observations.publish(ObservationKind::FiberRemoved {
            fiber_id: self.fiber.id,
        });
        self.fiber
            .disposed
            .send_replace(Some(TerminalOutcome::DriverStopped));
        self.fiber.notify_revision(self.fiber.snapshot().revision);
    }
}

#[derive(Debug, thiserror::Error)]
#[error("插件 apply 发生 panic")]
struct ApplyPanicked;
