//! 每个 Fiber 的生命周期仲裁与依赖收敛。

use super::{
    Command, DisposeReport, Fiber, FiberFailure, FiberSnapshot, FiberState, GenerationId,
    LifecycleError, NEXT_GENERATION, TerminalOutcome, UpdateControls, UpdatePreview, allocate,
    in_fiber,
};
use crate::{
    ApplyContext, CleanupFailure,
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
    context: ApplyContext,
    controls: Arc<UpdateControls>,
}

struct Driver {
    fiber: Arc<Fiber>,
    dependencies: Vec<BoundDependency>,
    target: Option<Vec<DependencyTarget>>,
    candidate: Option<Candidate>,
    terminal_failures: Arc<[CleanupFailure]>,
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
    };

    // 所有权在创建 Future 时交付，覆盖执行器从未 poll 此任务的情况。
    async move { driver.drive(commands).await }
}

impl Driver {
    async fn drive(&mut self, mut commands: mpsc::UnboundedReceiver<Command>) {
        while !self.fiber.is_stopping() {
            // 先订阅再解析，覆盖解析到等待期间发生的发布变更。
            let mut dependencies = self.fiber.context.watch(&self.dependencies);
            self.reconcile(false).await;
            if self.fiber.is_stopping() {
                break;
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
        payload: PluginPayload,
        reply: &mut super::Reply,
    ) -> Result<FiberSnapshot, LifecycleError> {
        let revision = self.fiber.control.lock().unwrap().config_revision;
        if revision != base_revision {
            return Err(LifecycleError::StaleChange);
        }
        let next_revision = revision.checked_add(1).expect("配置修订耗尽");

        let preview = UpdatePreview {
            fiber_id: self.fiber.id,
            config_revision: revision,
            candidate_config_revision: next_revision,
        };
        let old_payload = 'approval: loop {
            self.reconcile(false).await;
            if self.fiber.is_stopping() {
                return Err(LifecycleError::Closing);
            }
            if reply.is_closed() {
                return Ok(self.fiber.snapshot());
            }

            let mut changes = self.fiber.context.watch(&self.dependencies);
            let target = self.fiber.context.resolve(&self.dependencies);
            if self.target.as_ref() != Some(&target) {
                continue;
            }
            let verdict = if let Some(candidate) = &self.candidate {
                let review = candidate.controls.review(preview);
                tokio::pin!(review);
                loop {
                    tokio::select! {
                        biased;
                        _ = self.fiber.wait_stop() => return Err(LifecycleError::Closing),
                        _ = reply.closed() => return Ok(self.fiber.snapshot()),
                        _ = changes.changed() => {
                            if self.fiber.context.resolve(&self.dependencies) != target {
                                continue 'approval;
                            }
                        }
                        result = &mut review => break result,
                    }
                }
            } else {
                Ok(())
            };

            let mut control = self.fiber.control.lock().unwrap();
            if control.terminal {
                return Err(LifecycleError::Closing);
            }
            if reply.is_closed() {
                return Ok(self.fiber.snapshot());
            }
            let catalog = self.fiber.context.inner().catalog();
            if catalog.services.resolve(&self.dependencies) != target {
                continue;
            }
            // 只有对应当前目标的控制结果才可决定提交。旧输入在锁外析构。
            verdict?;
            control.config_revision = next_revision;
            break control.payload.replace(payload.clone());
        };
        drop(old_payload);
        self.dependencies = self.fiber.context.bind(payload.dependencies());
        self.reconcile(true).await;
        self.stable_snapshot()
    }

    fn stable_snapshot(&self) -> Result<FiberSnapshot, LifecycleError> {
        if self.fiber.is_stopping() {
            Err(LifecycleError::Closing)
        } else {
            Ok(self.fiber.snapshot())
        }
    }

    async fn reconcile(&mut self, mut force: bool) {
        while !self.fiber.is_stopping() {
            let mut watch = self.fiber.context.watch(&self.dependencies);
            let target = self.fiber.context.resolve(&self.dependencies);
            if !force && self.target.as_ref() == Some(&target) {
                return;
            }
            force = false;
            self.target = Some(target.clone());
            self.retire_candidate(true).await;

            if self.fiber.is_stopping() {
                return;
            }
            if self.fiber.context.resolve(&self.dependencies) != target {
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

            let Some((payload, candidate)) = self.begin_candidate() else {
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
                let application = in_fiber(
                    self.fiber.id,
                    AssertUnwindSafe(payload.apply(ctx.clone())).catch_unwind(),
                );
                tokio::pin!(application);
                loop {
                    tokio::select! {
                        biased;
                        _ = self.fiber.wait_stop() => return,
                        _ = watch.changed() => {
                            if self.fiber.context.resolve(&self.dependencies) != target {
                                break None;
                            }
                        }
                        result = &mut application => {
                            break Some(result.unwrap_or_else(|payload| {
                                panic_boundary::discard(payload);
                                Err(Box::new(ApplyPanicked))
                            }));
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
                        drop(previous);
                        self.notify(next);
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

    fn begin_candidate(&self) -> Option<(PluginPayload, Candidate)> {
        let fiber = &self.fiber;
        let generation = Generation::new(fiber.context.inner().executor.clone(), Some(fiber.id));
        let payload = {
            let mut control = fiber.control.lock().unwrap();
            if control.terminal {
                return None;
            }
            control.generation = Some(generation.clone());
            control.payload.clone().expect("非终止 Fiber 保留准备值")
        };
        let controls = Arc::new(UpdateControls::default());
        let context = fiber
            .context
            .new_apply(fiber.id, generation.clone(), controls.clone());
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
        if publish_unloading {
            self.publish(FiberState::Unloading, Some(candidate.id), Vec::new(), None);
        }
        let failures = candidate.generation.close().await;
        let old = self.fiber.control.lock().unwrap().generation.take();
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
        drop(self.fiber.replace_snapshot(next.clone()));
        self.notify(next.clone());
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
            if catalog.services.resolve(&self.dependencies) != target {
                return false;
            }
            self.fiber.replace_snapshot(next.clone())
        };
        drop(previous);
        self.notify(next);
        true
    }

    fn notify(&self, snapshot: FiberSnapshot) {
        self.fiber.notify_revision(snapshot.revision);
        self.fiber
            .context
            .inner()
            .observations
            .publish(ObservationKind::FiberStateChanged(snapshot));
    }

    async fn finish(&mut self) {
        self.retire_candidate(true).await;
        if self.fiber.snapshot().state != FiberState::Unloading {
            self.publish(FiberState::Unloading, None, Vec::new(), None);
        }
        let payload = self.fiber.control.lock().unwrap().payload.take();
        drop(payload);
        let runtime = self.fiber.context.inner();
        runtime.registry.remove(self.fiber.id);
        let final_snapshot = self.publish(FiberState::Disposed, None, Vec::new(), None);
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
        let (payload, generation) = {
            let mut control = self.fiber.control.lock().unwrap();
            (control.payload.take(), control.generation.take())
        };
        if let Some(generation) = generation {
            generation.start_close();
        }
        let _ = panic_boundary::run(|| drop(payload));
        let runtime = self.fiber.context.inner();
        runtime.registry.remove(self.fiber.id);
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
