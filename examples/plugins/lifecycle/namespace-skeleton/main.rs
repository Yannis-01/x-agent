mod business;
mod observer;
mod scopes;
mod turn_work;

use business::{DemoOrigin, SharedTool, SharedToolPlugin};
use cordis_rs::Runtime;
use observer::{ObserverConfig, ObserverPlugin, Receipts};
use scopes::ProcessScope;
use std::{error::Error, sync::Arc};
use turn_work::{TurnWorker, TurnWorkerPlugin};

type DemoResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

struct DemoReport {
    finished: Vec<(&'static str, DemoOrigin)>,
    cancelled: Vec<&'static str>,
    after_dispose: usize,
    output: String,
    task_stopped: bool,
}

async fn demonstrate() -> DemoResult<DemoReport> {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let process = ProcessScope::new(root.clone());
    let workspace = process.workspace("workspace-a")?;
    let session = workspace.session("session-1");
    let session_for_observer = session.clone();
    let turn = session.turn("turn-1", "execution-1");
    let agent = turn.agent("agent-1");
    let tool = agent.tool("tool-1", 1);
    let sibling_tool = agent.tool("tool-2", 1);
    let sibling_agent = turn.agent("agent-2");
    let sibling_turn = session.turn("turn-2", "execution-2");
    let sibling_session = workspace.session("session-2");
    let other_workspace = process.workspace("workspace-b")?;
    let other_session = other_workspace.session("session-1");
    let receipts = Arc::new(Receipts::default());
    let observer = root
        .plugin(
            ObserverPlugin,
            ObserverConfig {
                points: vec![
                    process.node.observation("process"),
                    workspace.node.observation("workspace"),
                    session_for_observer.0.observation("session"),
                    turn.0.observation("turn"),
                    agent.0.observation("agent"),
                    tool.0.observation("tool"),
                    sibling_tool.0.observation("sibling-tool"),
                    sibling_agent.0.observation("sibling-agent"),
                    sibling_turn.0.observation("sibling-turn"),
                    sibling_session.0.observation("sibling-session"),
                    other_workspace.node.observation("other-workspace"),
                    other_session.0.observation("other-session"),
                ],
                receipts: receipts.clone(),
            },
        )
        .await?;
    let provider = root.plugin(SharedToolPlugin, ()).await?;
    let worker = root
        .plugin(TurnWorkerPlugin, turn.0.observation("turn-worker"))
        .await?;
    let feedback = tool.feedback();
    let output = root
        .get::<SharedTool>()?
        .call_async(move |service, _caller| async move {
            service.run("cordis".to_owned(), feedback).await
        })
        .await??;
    turn.request_cancel().await?;
    let task_stopped = root
        .get::<TurnWorker>()?
        .call_async(|worker, _caller| async move { worker.wait().await })
        .await??;
    worker.dispose().await?;
    observer.dispose().await?;
    tool.feedback().finished().await?;
    let after_dispose = receipts.finished.lock().unwrap().len();
    provider.dispose().await?;
    let finished = receipts.finished.lock().unwrap().clone();
    let cancelled = receipts.cancelled.lock().unwrap().clone();
    Ok(DemoReport {
        finished,
        cancelled,
        after_dispose,
        output,
        task_stopped,
    })
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> DemoResult<()> {
    let report = demonstrate().await?;
    let mut finished: Vec<_> = report.finished.iter().map(|(label, _)| *label).collect();
    finished.sort_unstable();
    let mut cancelled = report.cancelled;
    cancelled.sort_unstable();
    println!("output: {}", report.output);
    println!("finished: {}", finished.join(", "));
    println!("cancelled: {}", cancelled.join(", "));
    println!("after observer disposal: {}", report.after_dispose);
    println!("turn task stopped: {}", report.task_stopped);
    Ok(())
}

#[cfg(test)]
#[path = "tests/plugin.rs"]
mod tests;
