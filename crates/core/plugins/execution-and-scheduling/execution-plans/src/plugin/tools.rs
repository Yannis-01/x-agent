//! 两个目标工具的注册、撤回与代次清理。
//!
//! 装配把 `get_goal`、`update_goal` 注册到工具运行时上，作用域是宿主给定的工具授权域的根作用域。
//! 工具运行时是外部的注册表：框架不会替本插件撤掉这些登记，所以插件自己保存两份注册回执，在
//! 装配失败和代次退出时按“先注销、再排空”的顺序撤掉它们（裁决 88）。
//!
//! 写法照 `agent-coordination/src/plugin.rs` 的 `register_tool` 与 `retire_tools`。

use std::sync::Arc;

use cordis_plugin_sdk::PluginRunContext;
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolDefinition, ToolRegistration, ToolRegistrationOptions,
    ToolRegistrationOwner, ToolRuntimeService, ToolSourceId,
};

use crate::goal::service::GoalService;
use crate::goal::tools::{get_goal_definition, update_goal_definition};

/// 代次清理的标签。
const CLEANUP_LABEL: &str = "codeagent.execution-plans.cleanup";

/// 日志 target，与 goal 其余的日志相同。
use crate::LOG_TARGET;

/// 注册一个目标工具失败的原因。
///
/// 分成几种只是为了说明失败发生在哪一步；对调用方来说结果相同：这次装配失败。
#[derive(Debug)]
pub(crate) enum RegistrationError {
    /// 来源标识不合法。来源标识取自常量 `PLUGIN_ID`，实际不会发生。
    Source,
    /// 工具定义不合法。两个定义都是固定的形状，实际不会发生。
    Definition,
    /// 工具运行时拒绝了这次注册，例如名字已经被别的来源占用。
    Rejected,
}

/// 把两个目标工具注册到 `scope` 下，按注册顺序返回回执。
///
/// 每个注册用自己的 owner（回执互相独立）与同一个来源标识。任何一个工具注册失败时，这次调用
/// 已经撤回之前注册的工具，调用方不需要再收拾。
pub(crate) async fn register_goal_tools(
    runtime: &ToolRuntimeService,
    scope: &ScopeKey,
    service: Arc<GoalService>,
) -> Result<Vec<ToolRegistration>, RegistrationError> {
    let source = ToolSourceId::new(crate::PLUGIN_ID).map_err(|_| RegistrationError::Source)?;
    let get_goal =
        get_goal_definition(Arc::clone(&service)).map_err(|_| RegistrationError::Definition)?;
    let update_goal = update_goal_definition(service).map_err(|_| RegistrationError::Definition)?;
    let mut registrations = Vec::with_capacity(2);
    for definition in [get_goal, update_goal] {
        match register_one(runtime, scope, &source, definition) {
            Ok(registration) => registrations.push(registration),
            Err(error) => {
                // 已经注册的工具不能留在注册表里：装配整体失败，它们的服务不会发布。
                retire_tools(runtime, &registrations).await;
                return Err(error);
            }
        }
    }
    Ok(registrations)
}

/// 注册一个工具：每次注册用自己的 owner（回执互相独立）与同一个来源标识。
fn register_one(
    runtime: &ToolRuntimeService,
    scope: &ScopeKey,
    source: &ToolSourceId,
    definition: ToolDefinition,
) -> Result<ToolRegistration, RegistrationError> {
    let options = ToolRegistrationOptions::new(ToolRegistrationOwner::new(), source.clone());
    runtime
        .register(scope, definition, options)
        .map_err(|_| RegistrationError::Rejected)
}

/// 撤回已经注册的工具：先逐个注销、再逐个排空，与代次清理的顺序一致。
///
/// 只注销不排空会留下“注册面已撤、在途调用还没结束”的窗口，所以两步都做。失败只记一条固定的
/// 告警：撤回是尽力而为的收尾，不带上游错误的原文。
pub(crate) async fn retire_tools(runtime: &ToolRuntimeService, registrations: &[ToolRegistration]) {
    for registration in registrations {
        if runtime.unregister(registration).is_err() {
            // 属性只有工具名和是否发生在代次退出时。上游错误的原文不写进日志：它可能含本机路径。
            agent_telemetry::event!(Warn, "a goal tool registration could not be withdrawn");
            tracing::warn!(
                target: LOG_TARGET,
                tool_name = %registration.name(),
                on_dispose = false,
                "a goal tool registration could not be withdrawn"
            );
        }
    }
    for registration in registrations {
        if runtime.drain_registration(registration).await.is_err() {
            agent_telemetry::event!(Warn, "a goal tool registration could not be drained");
            tracing::warn!(
                target: LOG_TARGET,
                tool_name = %registration.name(),
                on_dispose = false,
                "a goal tool registration could not be drained"
            );
        }
    }
}

/// 在插件代次上登记清理动作：注销并排空两个工具，然后清空业务接口的进程内状态（设计 10.5.2 节）。
///
/// 各步互相隔离：一步失败只记一条日志，后面的步骤照常执行，最后返回 `Ok`。这样框架不会把“部分
/// 清理失败”升级成一次代次退出失败，掩盖已经完成的清理。
///
/// 登记失败时返回错误，调用方负责撤回已经注册的工具。
pub(crate) fn defer_cleanup(
    context: &PluginRunContext,
    runtime: Arc<ToolRuntimeService>,
    registrations: Vec<ToolRegistration>,
    service: Arc<GoalService>,
) -> Result<cordis_plugin_sdk::EffectHandle, cordis_plugin_sdk::GenerationClosed> {
    context.defer(CLEANUP_LABEL, move || async move {
        // (a) 注销两个工具：先撤注册面，新的调用不再被受理。
        for registration in &registrations {
            if runtime.unregister(registration).is_err() {
                agent_telemetry::event!(
                    Warn,
                    "a goal tool registration could not be withdrawn on dispose",
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    tool_name = %registration.name(),
                    on_dispose = true,
                    "a goal tool registration could not be withdrawn on dispose"
                );
            }
        }
        // (b) 排空各自的在途调用：注销只撤注册面，不等待已经受理的调用。
        for registration in &registrations {
            if runtime.drain_registration(registration).await.is_err() {
                agent_telemetry::event!(
                    Warn,
                    "a goal tool registration could not be drained on dispose",
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    tool_name = %registration.name(),
                    on_dispose = true,
                    "a goal tool registration could not be drained on dispose"
                );
            }
        }
        // (c) 清空进程内状态：每个会话的激活标记、用量核算进度、连续空转的轮数、暂停请求等。
        //     下一代不能读到上一代的这些记录。两个连续评估计数保存在目标上，随目标一起持久化，
        //     不在这里清空。
        service.clear_in_memory_state();
        Ok::<(), std::io::Error>(())
    })
}
