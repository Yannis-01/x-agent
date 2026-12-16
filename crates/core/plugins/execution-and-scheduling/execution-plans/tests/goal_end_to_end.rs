//! 端到端：真实的 Runtime 插件和真实的 execution-plans 装配接在一起之后，目标闭环的行为。
//!
//! 三个测试各走一条从“用户提交目标”到“目标停下”的完整路径，不经过任何监听器或业务接口的
//! 单独调用：
//!
//! - 模型声明完成、评估通过：第一轮之后目标完成，不续推；
//! - 模型声明完成、评估一直不通过：每次续推，连续三次之后熔断，目标转为暂停；
//! - 评估进行期间用户按中断：目标转为暂停，没有续推。
//!
//! 会话 `s` 的 Run 数和系统来源的输入数从会话替身里读出：Loop 为每次 Run 写入一条角色为用户的
//! 输入消息，插件生成的输入另带 `inputOrigin = system` 的标记。

#[path = "support/mod.rs"]
mod support;

use codeagent_plugin_execution_plans::goal::evaluation::{Evaluation, Verdict};
use codeagent_plugin_execution_plans::goal::service::SetOutcome;
use codeagent_plugin_execution_plans::goal::state::GoalStatus;
use codeagent_plugin_execution_plans::goal::tools::UPDATE_GOAL_TOOL;
use support::{EndToEndHost, FakeEvaluator};

/// 提交一个目标并启动它的第一次运行，与 `/goal` 命令和 HTTP 接口的做法相同：先保存目标，
/// 成功之后向 Runtime 提交第一条输入。
async fn set_goal(host: &EndToEndHost) -> SetOutcome {
    let goal = host.goal_service();
    let outcome = goal
        .set(&"s".into(), "完成迁移", None, false)
        .await
        .expect("the goal is saved");
    goal.submit(&"s".into(), "first_turn")
        .await
        .expect("the first run is submitted");
    outcome
}

/// 模型声明完成、评估通过：第一轮之后目标完成，不再续推。
#[tokio::test]
async fn a_goal_completes_after_the_first_run_when_the_model_declares_completion_and_the_evaluation_agrees()
 {
    // 假评估器默认没有安排评估脚本：被调用时按“评估失败”回答。这里安排“通过”。
    let evaluator = FakeEvaluator::returning(Evaluation {
        verdict: Verdict::Satisfied,
        reason: String::from("迁移已经完成"),
    });
    let host = EndToEndHost::start(evaluator).await;

    let outcome = set_goal(&host).await;
    assert!(matches!(outcome, SetOutcome::Created(_)), "{outcome:?}");

    host.wait_until_idle().await;

    let current = host
        .goal_service()
        .get(&"s".into())
        .await
        .expect("the goal is readable")
        .expect("the goal still exists");
    assert_eq!(current.status, GoalStatus::Complete);
    assert_eq!(current.turns_evaluated, 1);
    // 模型在这次 Run 里调用了目标工具来声明完成：被调用的工具只有 `update_goal`，一次。
    assert_eq!(host.tools().invoked_names(), [UPDATE_GOAL_TOOL]);
    // 目标的第一条输入由 `submit` 提交，Runtime 把它记为用户来源；系统来源的输入只有续推。
    // 第一轮之后目标就完成了，没有续推，所以系统来源的输入是 0 条。
    assert_eq!(host.system_input_count(), 0);
    assert_eq!(host.run_count(), 1);
    assert_eq!(
        current.consecutive_completion_rejections,
        Some(0),
        "an accepted completion does not count as a rejection"
    );
}

/// 模型声明完成、评估一直不通过：每次都续推，连续三次被拒绝之后熔断，目标转为暂停。
#[tokio::test]
async fn a_declared_completion_that_the_evaluator_rejects_is_continued_until_the_circuit_breaks() {
    // 脚本按调用顺序各取一项，脚本用完之后评估器按“评估失败”回答。这里要的是三次“未通过”，
    // 所以安排三次：评估失败计入的是另一个连续计数，不会让连续拒绝达到熔断上限。
    let rejected = Evaluation {
        verdict: Verdict::NotSatisfied,
        reason: String::from("测试尚未通过"),
    };
    let evaluator = FakeEvaluator::returning(rejected.clone());
    evaluator.then_return(rejected.clone());
    evaluator.then_return(rejected);
    let host = EndToEndHost::start(evaluator).await;

    set_goal(&host).await;
    host.wait_until_idle().await;

    let current = host
        .goal_service()
        .get(&"s".into())
        .await
        .expect("the goal is readable")
        .expect("the goal still exists");
    assert_eq!(current.status, GoalStatus::Paused);
    assert_eq!(
        current.consecutive_completion_rejections,
        Some(3),
        "three rejected completions in a row trip the circuit breaker"
    );
    // 三次运行各评估一次；续推的消息带着评估的理由，所以理由是最近一次评估给出的那一条。
    assert_eq!(host.evaluator().calls(), 3);
    assert_eq!(
        current
            .latest_evaluation
            .as_ref()
            .map(|evaluation| evaluation.reason.as_str()),
        Some("测试尚未通过")
    );
    // 第一轮由 `submit` 提交（用户来源），之后续推两轮（系统来源）。
    assert_eq!(host.system_input_count(), 2);
    assert_eq!(host.run_count(), 3);
    // 三次运行各声明一次完成：被调用的工具是三次 `update_goal`。
    assert_eq!(host.tools().invoked_names(), [UPDATE_GOAL_TOOL; 3]);
}

/// 评估进行期间用户按中断：目标转为暂停，这次声明没有得到评估，也不续推。
#[tokio::test]
async fn an_abort_during_the_evaluation_pauses_the_goal_and_nothing_continues() {
    // 评估一直挂起，直到取消信号到来：这样中断一定发生在评估进行期间。
    let host = EndToEndHost::start(FakeEvaluator::hanging()).await;

    set_goal(&host).await;
    host.evaluator().wait_for_calls(1).await;

    host.runtime()
        .api
        .abort(&"s".into())
        .await
        .expect("the abort is accepted");

    host.wait_until_idle().await;

    let current = host
        .goal_service()
        .get(&"s".into())
        .await
        .expect("the goal is readable")
        .expect("the goal still exists");
    assert_eq!(current.status, GoalStatus::Paused);
    assert_eq!(
        host.run_count(),
        1,
        "the first run ran and no continuation started"
    );
    assert_eq!(host.system_input_count(), 0);
    // 中断发生在评估进行期间，在模型声明完成之后：这次 Run 里的那一次 `update_goal` 已经调用过。
    assert_eq!(host.tools().invoked_names(), [UPDATE_GOAL_TOOL]);
}
