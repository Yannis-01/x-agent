//! 命令工具创建进程这一事件的适配：把事件内容转换成编排层的输入，再把
//! 编排层的结果转换回命令工具认可的回答。
//!
//! 业务插件监听命令工具的“创建进程”事件。命令工具每次要创建进程时都会
//! 发出它，前台命令和后台任务都一样。这里只处理回答方式，不做任何取舍：
//! 接管的命令等到它结束，再把最终结果作为事件的回答。

use crate::{
    command,
    orchestrator::{Call, Handling, Orchestrator},
    outcome,
};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use sandbox_execution_contracts::CommandTool;
use shell_contracts::{ShellKind, ShellSpawnEvent, ShellSpawnRequest};
use std::sync::Arc;

/// 注册创建进程事件的处理。
pub fn register(
    ctx: &PluginRunContext,
    orchestrator: Arc<Orchestrator>,
    in_flight: Arc<crate::state::InFlightCalls>,
) -> std::io::Result<()> {
    ctx.on(
        Listener::<ShellSpawnEvent>::around(move |_, request: ShellSpawnRequest, next| {
            let orchestrator = Arc::clone(&orchestrator);
            let in_flight = Arc::clone(&in_flight);
            Box::pin(async move {
                let launch = command::launch_of(&request);
                let Some(permit) = in_flight.admit() else {
                    // 处理名额已满或插件正在停止：不排队，也不改在本地启动。
                    return Ok(outcome::refused(
                        "the sandbox orchestration is busy or retiring; the command was not started".into(),
                    ));
                };
                let handling = match call_from(&request, launch.clone()) {
                    Ok(call) => orchestrator.handle(call).await,
                    Err(reason) => Ok(Handling::Refuse { reason }),
                };
                match handling {
                    Ok(Handling::Host) => {
                        // 不进沙箱：交给后面的监听方和终止节点，终止节点在本地启动。
                        drop(permit);
                        next.run(request).await
                    }
                    Ok(Handling::Refuse { reason }) => Ok(outcome::refused(reason)),
                    Ok(Handling::Confine { process }) => {
                        // 事件只回答一次：等命令结束，再把最终结果交回去。
                        // 命令结束前一直占着处理名额。
                        let settled = process.wait().await;
                        let answer = outcome::settled(settled, &launch).await;
                        drop(permit);
                        Ok(answer)
                    }
                    // 业务插件自己的问题一律不让命令改在本地启动。
                    Err(error) => Ok(outcome::refused(error.to_string())),
                }
            })
        })
        .options(ListenerOptions::global()),
    )
    .map(|_| ())
    .map_err(std::io::Error::other)
}


/// 从事件内容里取出编排层需要的信息。
fn call_from(request: &ShellSpawnRequest, launch: command::Launch) -> Result<Call, String> {
    let session_id = request
        .origin
        .session_id
        .clone()
        .ok_or_else(|| "the call has no session, so its directories are unknown".to_owned())?;
    Ok(Call {
        session_id,
        tool: match request.kind {
            ShellKind::Bash => CommandTool::Bash,
            ShellKind::PowerShell => CommandTool::PowerShell,
        },
        command: command::command_of(request.kind, &request.args),
        launch,
        cancelled: request.cancellation.is_cancelled(),
        cancellation: request.cancellation.clone(),
    })
}
