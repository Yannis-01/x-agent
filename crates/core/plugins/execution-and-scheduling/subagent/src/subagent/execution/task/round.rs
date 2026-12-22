//! 「一轮」的登记与收尾：三种执行形态与恢复层共用同一份实现。
//!
//! 一轮指同一子代理身份上的一次运行：同步前台、后台派发、继承型 fork，以及续命/投递唤醒的
//! 新一轮。它们登记的**是同一种任务**——后台形态、`task_id` 就是子代理标识、归属父会话——
//! 差别只在谁在什么时刻等终态。因此登记、进度表项与起步失败收尾都收在这里，执行形态与恢复层
//! 只调用本模块，不再各写一遍。
//!
//! 这份实现单独成模块，是因为「两边各写一份然后漂移」已经发生过高代价故障：唤醒轮次漏登记
//! 任务后，父级既读不到新一轮输出（`TaskOutput` 一直是首轮的旧内容），也收不到完成通知，
//! 台账还停在 `Running`。登记口径只能有一处定义。
//!
//! # 各函数的分工
//!
//! - [`register`]：登记一次任务；同一编号的在册记录仍在运行时，按有界重试吸收「上一轮结算
//!   在途」的微窗口，持续被拒才报错。登记簿把已终态的同 id 记录重开为新轮次（`is_resume`
//!   由登记簿自己置位），因此 `task_id` 不需要为新一轮另取编号。
//! - [`track`]：在提交运行**之前**登记进度表项。晚一步会漏掉运行一开始的工具调用，权限改写
//!   也会把这次运行误判成没有答复方。
//! - [`settle_task`]：任务侧的起步失败结算（`finish` + 固定摘要），不把任务留在 `Running`。
//! - [`abandon`]：起步失败时先删进度表项再 [`settle_task`]，调用点只表达「这一轮没跑起来」。
//!
//! # 载荷口径
//!
//! 登记用的 [`DispatchPlan`] 一律取「这一轮实际生效的计划」：首轮是派发计划，唤醒轮是台账里
//! 冻结的那份计划。描述、工具调用身份、归属会话与 `bubbles_asks` 都从它读，调用点不再单独传，
//! 免得同一轮在不同入口登记出不同字段。

use std::time::Duration;

use core_contracts::SessionId;
use subagent_contracts::ports::{
    CancelHook, TaskError, TaskHandle, TaskRegistrationReceipt, TaskRuntimePort,
    TaskTerminalResult, TaskTerminalStatus,
};
use subagent_contracts::subagent::SubagentForm;

use crate::subagent::execution::task::progress::{InFlightRun, SubagentProgress};
use crate::subagent::execution::task::registration::registration;
use crate::subagent::types::DispatchPlan;

/// 登记被拒时的重试上限：吸收「台账已终态、任务结算在途」的微窗口。
///
/// 首轮监控把派发台账写成终态之后、任务端口结算之前的间隔只有一次 `await`，20ms × 10 足够
/// 覆盖常规调度延迟；翻倍也不会让真正的死锁更快暴露，反而拖慢失败路径。
const REGISTER_ATTEMPTS: usize = 10;

/// 登记被拒时的重试间隔。
const REGISTER_RETRY_INTERVAL: Duration = Duration::from_millis(20);

/// 起步失败时的固定结算摘要：父级据此在任务台账里区分「没跑起来」与「跑完失败」。
///
/// 与派发台账的失败分类同词（`start_failed`）：两处描述的是同一件事，用两个词会让读两张表
/// 的人以为是两种失败。有原因码时摘要写成 `start_failed: <原因码>`。
const START_FAILED_SUMMARY: &str = "start_failed";

/// 同 id 重开持续被拒时的固定说明：上一轮在任务登记簿里还没收场。
const PREVIOUS_ROUND_UNSETTLED_DETAIL: &str =
    "the previous round of the task has not settled in the registry";

/// 登记一轮任务。
///
/// `foreground` 只在首轮派发里有意义：同步形态的父回合在等这次运行（`true`），后台、继承型
/// 与唤醒轮次都不等（`false`）。登记簿据此给事件与列表带上同一个标记。
///
/// `cancel` 让这一轮可以被通用任务取消接口停止：停止请求先经钩子中断运行并结算派发台账，
/// 登记簿随后把任务结算成 `Stopped`。
///
/// 失败约定原样返回端口错误，由调用点按自己的口径处理：后台/继承型把 `Unavailable` 当「端口
/// 反悔」报失败，同步形态只记 WARN（它有同步结果可交），恢复层把任何失败都结算回 `start_failed`。
/// 同一编号在册记录仍在运行（`InvalidInput`）时本函数先按 [`REGISTER_ATTEMPTS`] 次、
/// [`REGISTER_RETRY_INTERVAL`] 间隔重试；持续被拒返回带固定说明的 `InvalidInput`。
///
/// 唤醒轮次因此不需要为新一轮另取编号：登记簿把已终态的同 id 记录重开为新轮次并点亮
/// `is_resume`，界面与 `TaskOutput` 看到的仍是同一个 `task_id`。
pub(crate) async fn register(
    task_runtime: &dyn TaskRuntimePort,
    plan: &DispatchPlan,
    foreground: bool,
    cancel: CancelHook,
) -> Result<TaskRegistrationReceipt, TaskError> {
    let registration = registration(plan, foreground);
    let mut attempts = 0;
    loop {
        match task_runtime.register(registration.clone(), Some(cancel.clone())) {
            Ok(receipt) => return Ok(receipt),
            // 同 id 在册记录仍在运行：多半是上一轮结算的在途窗口，重试吸收。
            Err(TaskError::InvalidInput { .. }) if attempts < REGISTER_ATTEMPTS => {
                attempts += 1;
                tokio::time::sleep(REGISTER_RETRY_INTERVAL).await;
            }
            Err(TaskError::InvalidInput { .. }) => {
                return Err(TaskError::InvalidInput {
                    detail: format!(
                        "agent {} cannot be registered again: {PREVIOUS_ROUND_UNSETTLED_DETAIL}",
                        plan.agent_id
                    ),
                });
            }
            Err(error) => return Err(error),
        }
    }
}

/// 在提交运行之前登记进度表项。
///
/// 三种执行形态与恢复层调用的是同一份：`session_id` 是运行所在的子会话（= 子代理标识），
/// `form` 是**实际**形态（后台降级同步时传 `Sync`，不要沿用计划里的请求形态）。
///
/// 同一个子会话再次登记（续命、重试、唤醒）会覆盖旧条目：旧条目的轮次与最近工具属于上一次运行，
/// 不能带进新运行。
pub(crate) fn track(
    progress: &SubagentProgress,
    plan: &DispatchPlan,
    session_id: &SessionId,
    handle: Option<TaskHandle>,
    form: SubagentForm,
) {
    progress.track(InFlightRun {
        session_id: session_id.clone(),
        handle,
        form,
        caller: plan.caller.session_id.clone(),
        bubbles_asks: plan.bubbles_asks,
    });
}

/// 把任务结算成「起步失败」：运行没有开始，任务不能停在 `Running` 上。
///
/// `cause` 是调用点手里那条失败的可外传原因码（见
/// [`crate::subagent::execution::failure`]）：有它就写进摘要，父级在任务通知里能直接看到
/// “哪一步没跑起来”，而不是只有一句 `start_failed`。原因码只由标识组成，和错误对象的
/// `detail` 不是一回事。
///
/// 结算失败只记一条固定 WARN——错误本身已经要返回给调用方，收尾失败是另一件事。
pub(crate) fn settle_task(
    task_runtime: &dyn TaskRuntimePort,
    handle: &TaskHandle,
    cause: Option<&str>,
) {
    let result = TaskTerminalResult {
        status: TaskTerminalStatus::Failed,
        summary: Some(match cause {
            Some(cause) => format!("{START_FAILED_SUMMARY}: {cause}"),
            None => START_FAILED_SUMMARY.to_owned(),
        }),
        usage: None,
    };
    if task_runtime.finish(handle, result).is_err() {
        agent_telemetry::event!(
            Warn,
            "the task of a round that never started could not be settled",
        );
        tracing::warn!(
            target: crate::LOG_TARGET,
            "the task of a round that never started could not be settled"
        );
    }
}

/// 起步失败的收尾：先删进度表项，再把已登记的任务结算成「起步失败」。
///
/// `cause` 与 [`settle_task`] 同义：调用点把失败原因码一路带到这里，任务摘要因此能说明
/// 卡在哪一步。
///
/// 没有句柄（静默计划、宿主没有任务运行时、装配未注入跟踪端口）时只删表项：没有任务可结算。
pub(crate) fn abandon(
    task_runtime: &dyn TaskRuntimePort,
    progress: &SubagentProgress,
    session_id: &SessionId,
    handle: Option<&TaskHandle>,
    cause: Option<&str>,
) {
    progress.forget(session_id);
    if let Some(handle) = handle {
        settle_task(task_runtime, handle, cause);
    }
}
