//! 评估相关调用的两个假件：按脚本回答的模型 `FakeModel`，和按脚本给出结论的评估器
//! `FakeEvaluator`。
//!
//! 两个假件实现生产代码里的接口（[`CompleteModelText`]、[`GoalEvaluator`]）。测试用它们替换
//! 模型调用，被测的其余代码路径不变。
//!
//! 脚本按调用顺序各取一项。脚本用完之后再被调用：模型按“调用失败”回答，评估器按“评估失败”
//! 回答，暂停验证按“允许暂停”回答。多出来的调用因此不会被误当成因别的脚本而成功。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use codeagent_plugin_execution_plans::goal::evaluation::{
    EvalError, Evaluation, EvaluationFuture, GoalEvaluator, PauseDecision, PauseValidationFuture,
    PauseVerdict,
};
use codeagent_plugin_execution_plans::goal::model_text::{
    CompleteModelText, ModelTextError, ModelTextFuture,
};
use context_management_contracts::SessionId;
use core_contracts::{CancellationToken, ModelRole};

/// 一次模型调用的脚本：模型这次怎样回答。
#[derive(Clone, Debug)]
pub enum ModelScript {
    /// 返回这段文本。
    Reply(String),
    /// 调用失败。
    Fail,
    /// 一直挂起，直到取消信号被取消，然后返回 [`ModelTextError::Cancelled`]。
    HangUntilCancelled,
}

/// 按脚本回答的模型：实现 [`CompleteModelText`]，并记录收到的系统提示和用户内容。
///
/// 克隆共享同一份状态。
#[derive(Clone, Default)]
pub struct FakeModel {
    state: Arc<ModelState>,
}

#[derive(Default)]
struct ModelState {
    /// 收到的（系统提示，用户内容），按调用顺序。
    received: Mutex<Vec<(String, String)>>,
    /// 接下来各次调用的脚本。
    scripts: Mutex<Vec<ModelScript>>,
    /// 调用次数。
    calls: AtomicUsize,
}

impl FakeModel {
    /// 一个每次都返回这段文本的模型。
    pub fn replying(text: &str) -> Self {
        let model = Self::default();
        model.then(ModelScript::Reply(text.to_owned()));
        model
    }

    /// 一个每次都调用失败的模型。
    pub fn failing() -> Self {
        let model = Self::default();
        model.then(ModelScript::Fail);
        model
    }

    /// 一个一直挂起、直到取消信号被取消的模型。
    pub fn hanging_until_cancelled() -> Self {
        let model = Self::default();
        model.then(ModelScript::HangUntilCancelled);
        model
    }

    /// 为接下来的一次调用安排脚本。多次调用按安排的先后顺序取用。
    pub fn then(&self, script: ModelScript) {
        self.state
            .scripts
            .lock()
            .expect("the fake model lock is not poisoned")
            .push(script);
    }

    /// 收到的（系统提示，用户内容），按调用顺序。
    pub fn received(&self) -> Vec<(String, String)> {
        self.state
            .received
            .lock()
            .expect("the fake model lock is not poisoned")
            .clone()
    }

    /// 调用次数。
    pub fn calls(&self) -> usize {
        self.state.calls.load(Ordering::SeqCst)
    }
}

impl CompleteModelText for FakeModel {
    fn complete_text<'a>(
        &'a self,
        _role: ModelRole,
        _session: Option<&'a str>,
        system: &'a str,
        user: &'a str,
        cancel: CancellationToken,
    ) -> ModelTextFuture<'a> {
        let script = take(
            &self.state.scripts,
            // 没有安排脚本：多余的调用按失败回答。
            || ModelScript::Fail,
        );
        Box::pin(async move {
            self.state
                .received
                .lock()
                .expect("the fake model lock is not poisoned")
                .push((system.to_owned(), user.to_owned()));
            self.state.calls.fetch_add(1, Ordering::SeqCst);
            match script {
                ModelScript::Reply(text) => Ok(text),
                ModelScript::Fail => Err(ModelTextError::Failed),
                ModelScript::HangUntilCancelled => {
                    cancel.cancelled().await;
                    Err(ModelTextError::Cancelled)
                }
            }
        })
    }
}

/// 一次评估的脚本：评估器这次怎样回答。
#[derive(Clone, Debug)]
pub enum EvalScript {
    /// 返回这个结论。
    Return(Evaluation),
    /// 模型调用失败。
    Fail,
    /// 一直挂起，直到取消信号被取消，然后按“调用被取消”失败。
    HangUntilCancelled,
    /// 一直挂起，直到被 [`FakeEvaluator::release`] 放行，然后按“调用失败”回答。
    HangUntilReleased,
    /// 一直挂起，直到被 [`FakeEvaluator::release`] 放行，然后返回这个结论。
    HangUntilReleasedThen(Evaluation),
}

/// 按脚本给出结论的评估器：实现 [`GoalEvaluator`]，记录调用次数和评估收到的证据。
///
/// 暂停验证的结论默认是“允许暂停”，用 [`FakeEvaluator::with_pause_verdict`] 安排别的结论。
///
/// 克隆共享同一份状态。
#[derive(Clone, Default)]
pub struct FakeEvaluator {
    state: Arc<EvaluatorState>,
}

#[derive(Default)]
struct EvaluatorState {
    /// 接下来各次评估的脚本。
    evaluations: Mutex<Vec<EvalScript>>,
    /// 接下来各次暂停验证的脚本。
    pause_validations: Mutex<Vec<PauseScript>>,
    /// 评估的调用次数。
    evaluate_calls: AtomicUsize,
    /// 暂停验证的调用次数。
    pause_calls: AtomicUsize,
    /// 评估收到的证据，按调用顺序。
    evidence: Mutex<Vec<String>>,
    /// 评估收到的目标文本，按调用顺序。
    objectives: Mutex<Vec<String>>,
    /// 暂停验证收到的（证据，暂停理由，检查点策略是否为“在阶段边界暂停”），按调用顺序。
    pause_inputs: Mutex<Vec<(String, String, bool)>>,
    /// 放行的次数：每次 [`FakeEvaluator::release`] 加一。挂起的评估等到它变化。
    releases: AtomicUsize,
}

/// 一次暂停验证的脚本：验证器这次怎样回答。
#[derive(Clone, Debug)]
pub enum PauseScript {
    /// 返回这个结论。
    Return(PauseDecision),
    /// 一直挂起，直到取消信号被取消。
    HangUntilCancelled,
}

/// 没有安排脚本时暂停验证的回答：允许暂停，不带理由。
fn allow_pause() -> PauseScript {
    PauseScript::Return(PauseDecision {
        verdict: PauseVerdict::AllowPause,
        reason: String::new(),
    })
}

impl FakeEvaluator {
    /// 一个每次评估都返回这个结论的评估器。
    pub fn returning(evaluation: Evaluation) -> Self {
        let evaluator = Self::default();
        evaluator
            .state
            .evaluations
            .lock()
            .expect("the fake evaluator lock is not poisoned")
            .push(EvalScript::Return(evaluation));
        evaluator
    }

    /// 为接下来的一次评估安排结论。多次调用按安排的先后顺序取用；脚本用完之后按评估失败回答。
    ///
    /// [`Self::returning`] 只安排一次。要连续几次得到同一个结论时，用它构造之后再按次数调用这里。
    pub fn then_return(&self, evaluation: Evaluation) -> &Self {
        self.state
            .evaluations
            .lock()
            .expect("the fake evaluator lock is not poisoned")
            .push(EvalScript::Return(evaluation));
        self
    }

    /// 一个每次评估都失败的评估器：模型调用返回错误。
    pub fn failing() -> Self {
        let evaluator = Self::default();
        evaluator
            .state
            .evaluations
            .lock()
            .expect("the fake evaluator lock is not poisoned")
            .push(EvalScript::Fail);
        evaluator
    }

    /// 一个评估时一直挂起的评估器，直到取消信号被取消。
    pub fn hanging() -> Self {
        let evaluator = Self::default();
        evaluator
            .state
            .evaluations
            .lock()
            .expect("the fake evaluator lock is not poisoned")
            .push(EvalScript::HangUntilCancelled);
        evaluator
    }

    /// 一个评估时一直挂起、直到被 [`FakeEvaluator::release`] 放行的评估器，放行后返回这个结论。
    ///
    /// 与 [`Self::held`] 的区别：那个放行后按“调用失败”回答，这个给出一个得出了的结论。
    pub fn held_returning(evaluation: Evaluation) -> Self {
        let evaluator = Self::default();
        evaluator
            .state
            .evaluations
            .lock()
            .expect("the fake evaluator lock is not poisoned")
            .push(EvalScript::HangUntilReleasedThen(evaluation));
        evaluator
    }

    /// 一个评估时一直挂起、直到被 [`FakeEvaluator::release`] 放行的评估器。
    ///
    /// 与 [`FakeEvaluator::hanging`] 的区别：放行不经过取消信号，所以“评估期间发生了别的事”和
    /// “用户按了中断”可以分开测试。
    pub fn held() -> Self {
        let evaluator = Self::default();
        evaluator
            .state
            .evaluations
            .lock()
            .expect("the fake evaluator lock is not poisoned")
            .push(EvalScript::HangUntilReleased);
        evaluator
    }

    /// 放行正在挂起的评估（见 [`FakeEvaluator::held`]）。
    pub fn release(&self) {
        self.state.releases.fetch_add(1, Ordering::SeqCst);
    }

    /// 等到放行的次数达到 `count`，上限 5 秒。
    async fn wait_for_releases(&self, count: usize) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while self.state.releases.load(Ordering::SeqCst) < count {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the held evaluation is released");
    }

    /// 一个只记录调用次数的评估器。它没有安排评估脚本：被调用时按评估失败回答。
    pub fn counting() -> Self {
        Self::default()
    }

    /// 让接下来的一次暂停验证返回这个结论。
    pub fn with_pause_verdict(self, verdict: PauseVerdict, reason: &str) -> Self {
        self.state
            .pause_validations
            .lock()
            .expect("the fake evaluator lock is not poisoned")
            .push(PauseScript::Return(PauseDecision {
                verdict,
                reason: reason.to_owned(),
            }));
        self
    }

    /// 评估的调用次数。
    pub fn calls(&self) -> usize {
        self.state.evaluate_calls.load(Ordering::SeqCst)
    }

    /// 等到评估被调用了至少 `count` 次，上限 5 秒。
    ///
    /// 评估器挂起时，调用次数在它开始挂起之前就已经加一，所以这个等待在评估进行期间返回。
    pub async fn wait_for_calls(&self, count: usize) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while self.calls() < count {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the evaluator is called");
    }

    /// 暂停验证的调用次数。
    pub fn pause_calls(&self) -> usize {
        self.state.pause_calls.load(Ordering::SeqCst)
    }

    /// 评估收到的证据，按调用顺序。
    pub fn received_evidence(&self) -> Vec<String> {
        self.state
            .evidence
            .lock()
            .expect("the fake evaluator lock is not poisoned")
            .clone()
    }

    /// 评估收到的目标文本，按调用顺序。
    pub fn received_objectives(&self) -> Vec<String> {
        self.state
            .objectives
            .lock()
            .expect("the fake evaluator lock is not poisoned")
            .clone()
    }

    /// 暂停验证收到的（证据，暂停理由，检查点策略是否为“在阶段边界暂停”），按调用顺序。
    pub fn received_pause_inputs(&self) -> Vec<(String, String, bool)> {
        self.state
            .pause_inputs
            .lock()
            .expect("the fake evaluator lock is not poisoned")
            .clone()
    }
}

impl GoalEvaluator for FakeEvaluator {
    fn evaluate<'a>(
        &'a self,
        _session: &'a SessionId,
        objective: &'a str,
        evidence: &'a str,
        cancel: CancellationToken,
    ) -> EvaluationFuture<'a> {
        let script = take(&self.state.evaluations, || EvalScript::Fail);
        let evidence = evidence.to_owned();
        let objective = objective.to_owned();
        Box::pin(async move {
            {
                let mut objectives = self
                    .state
                    .objectives
                    .lock()
                    .expect("the fake evaluator lock is not poisoned");
                objectives.push(objective);
            }
            self.state
                .evidence
                .lock()
                .expect("the fake evaluator lock is not poisoned")
                .push(evidence);
            self.state.evaluate_calls.fetch_add(1, Ordering::SeqCst);
            match script {
                EvalScript::Return(evaluation) => Ok(evaluation),
                EvalScript::Fail => Err(EvalError::Model(ModelTextError::Failed)),
                EvalScript::HangUntilCancelled => {
                    cancel.cancelled().await;
                    Err(EvalError::Model(ModelTextError::Cancelled))
                }
                EvalScript::HangUntilReleased => {
                    let before = self.state.releases.load(Ordering::SeqCst);
                    self.wait_for_releases(before + 1).await;
                    Err(EvalError::Model(ModelTextError::Failed))
                }
                EvalScript::HangUntilReleasedThen(evaluation) => {
                    let before = self.state.releases.load(Ordering::SeqCst);
                    self.wait_for_releases(before + 1).await;
                    Ok(evaluation)
                }
            }
        })
    }

    fn validate_pause<'a>(
        &'a self,
        _session: &'a SessionId,
        _objective: &'a str,
        evidence: &'a str,
        reason: &'a str,
        stage_boundary_pause: bool,
        cancel: CancellationToken,
    ) -> PauseValidationFuture<'a> {
        let script = take(&self.state.pause_validations, allow_pause);
        let evidence = evidence.to_owned();
        let reason = reason.to_owned();
        Box::pin(async move {
            {
                let mut inputs = self
                    .state
                    .pause_inputs
                    .lock()
                    .expect("the fake evaluator lock is not poisoned");
                inputs.push((evidence, reason, stage_boundary_pause));
            }
            self.state.pause_calls.fetch_add(1, Ordering::SeqCst);
            match script {
                PauseScript::Return(decision) => Ok(decision),
                // 一直挂起，直到取消信号被取消；取消之后按“不允许暂停”回答（设计 7.3.3 节）。
                PauseScript::HangUntilCancelled => {
                    cancel.cancelled().await;
                    Ok(PauseDecision {
                        verdict: PauseVerdict::Continue,
                        reason: String::new(),
                    })
                }
            }
        })
    }
}

/// 取出脚本队列的队首；队列为空时用 `fallback` 生成一项。
///
/// 脚本队列是先进先出：先安排的脚本先被用到。
fn take<T>(queue: &Mutex<Vec<T>>, fallback: impl FnOnce() -> T) -> T {
    queue
        .lock()
        .expect("the fake lock is not poisoned")
        .pop_front_or_else(fallback)
}

/// 取出队首，队列为空时改用 `fallback`。
trait PopFrontOrElse {
    type Item;

    fn pop_front_or_else(&mut self, fallback: impl FnOnce() -> Self::Item) -> Self::Item;
}

impl<T> PopFrontOrElse for Vec<T> {
    type Item = T;

    fn pop_front_or_else(&mut self, fallback: impl FnOnce() -> T) -> T {
        if self.is_empty() {
            fallback()
        } else {
            self.remove(0)
        }
    }
}
