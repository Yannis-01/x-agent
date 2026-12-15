//! 技能和命令执行期间的模型工具限制：在每次模型请求之前去掉被禁用的工具。
//!
//! 对话运行时在每次模型请求提交之前发布
//! `agent-runtime/loop.llm_request_pre_waterfall`，监听方可以改写发给模型的工具
//! 清单。这里订阅它，取出适用于这次请求的工具限制，从清单里去掉被禁用的
//! 工具。限制怎样登记、适用于哪一次运行，见
//! `skill_command_contracts::tool_policy`。
//!
//! 限制由三条加载路径登记：技能的斜杠命令、命令的斜杠命令和 Skill 工具。
//! 监听登记在技能插件里，因为技能插件总是挂载，并且早于另外两个插件。

use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopLlmRequestPreArgs, LoopLlmRequestPreWaterfall, LoopStartedEvent,
};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use permission_contracts::ApplyRunPermissionRules;
use skill_command_contracts::ExtensionError;
use skill_command_contracts::tool_policy;

/// 订阅模型请求提交之前的事件。
pub(crate) fn mount(context: &PluginRunContext) -> Result<(), ExtensionError> {
    // 一次运行开始时，把用户以 `/名称` 调用命令时排队的权限规则登记到这次运行上。
    let lookup = context.context().clone();
    context
        .on::<LoopStartedEvent>(
            Listener::<LoopStartedEvent>::observer(move |_, envelope| {
                let context = lookup.clone();
                async move {
                    let Some(run_id) = envelope.properties.run_id.as_ref() else {
                        return Ok::<(), cordis_plugin_sdk::CallbackError>(());
                    };
                    let session_id = envelope.properties.identity.session_id.to_string();
                    let (allow, deny) =
                        tool_policy::take_permission_rules(&session_id, run_id.as_str());
                    if allow.is_empty() && deny.is_empty() {
                        return Ok(());
                    }
                    let Ok(service) =
                        context.get::<permission_contracts::RunPermissionRulesService>()
                    else {
                        return Ok(());
                    };
                    let rules = permission_contracts::RunPermissionRules {
                        session: session_id.clone(),
                        run: run_id.to_string(),
                        allow,
                        deny,
                    };
                    let _ = service
                        .call_async(|service, _| async move {
                            service.apply_run_permission_rules(rules).await
                        })
                        .await;
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    context
        .on::<LoopLlmRequestPreWaterfall>(
            Listener::around(|_, mut args: LoopLlmRequestPreArgs, next| {
                Box::pin(async move {
                    let disallowed = tool_policy::disallowed_tools(
                        args.session_id.as_str(),
                        args.run_id.as_str(),
                    );
                    if !disallowed.is_empty() {
                        let before = args.request.tools.len();
                        args.request
                            .tools
                            .retain(|tool| !disallowed.contains(tool.name.as_str()));
                        tracing::debug!(
                            session_id = args.session_id.as_str(),
                            removed = before - args.request.tools.len(),
                            "tools withheld from a model request"
                        );
                    }
                    next.run(args).await
                })
            })
            .options(ListenerOptions::global()),
        )
        .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
    Ok(())
}
