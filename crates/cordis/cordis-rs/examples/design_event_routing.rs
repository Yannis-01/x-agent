//! Compare subtree and ancestor routing inside one event namespace.
use cordis_rs::{
    Event, EventRouting, Listener, ListenerOptions, PluginRunContext, Runtime, sdk::FunctionPlugin,
};
use std::{
    io,
    sync::{Arc, Mutex},
};

struct ToolFinished;
impl Event for ToolFinished {
    const NAME: &'static str = "example/tool-finished";
    type Args = String;
    type Output = ();
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let session = root.with_child_event_scope(); // 会话 A 的位置
    let turn = session.with_child_event_scope(); // A 下的轮次 T1
    let turn_two = session.with_child_event_scope(); // A 下的轮次 T2
    let other = root.with_child_event_scope(); // 会话 B 的位置
    let other_turn = other.with_child_event_scope(); // B 下的轮次 T3
    let positions = vec![
        ("R", root.clone()),
        ("A", session.clone()),
        ("T1", turn.clone()),
        ("T2", turn_two),
        ("B", other),
        ("T3", other_turn),
    ];
    let received = Arc::new(Mutex::new(Vec::new()));
    let output = received.clone();
    let owner = FunctionPlugin::new(
        "example.route-listeners",
        move |ctx: PluginRunContext, _: Arc<()>| {
            let positions = positions.clone();
            let output = output.clone();
            async move {
                for (label, position) in positions {
                    let output = output.clone();
                    ctx.with_event_scope(position.event_scope().clone())
                        .map_err(io::Error::other)?
                        .on::<ToolFinished>(
                            Listener::observer_sync(move |_, _| {
                                output.lock().unwrap().push(label);
                                Ok(())
                            })
                            .options(ListenerOptions::scoped()), // 登记在这个位置
                        )
                        .map_err(io::Error::other)?;
                }
                ctx.on::<ToolFinished>(
                    Listener::observer_sync(move |_, _| {
                        output.lock().unwrap().push("G");
                        Ok(())
                    })
                    .options(ListenerOptions::global()), // 同一 Namespace 的全局监听
                )
                .map_err(io::Error::other)?;
                Ok::<_, io::Error>(())
            }
        },
    );
    let owner = root.plugin(owner, ()).await?;

    // design:start routing-down
    let down = root.with_event_routing(EventRouting::Subtree(session.event_scope().clone())); // 选择会话及其后代
    down.parallel::<ToolFinished>("read_file".into()).await?; // 等待范围内处理完成
    // design:end routing-down
    let mut seen = received.lock().unwrap().clone();
    seen.sort_unstable(); // parallel 不依赖回调完成顺序
    assert_eq!(seen, vec!["A", "G", "T1", "T2"]);
    println!("Subtree(A): {seen:?}");
    received.lock().unwrap().clear();

    // design:start routing-up
    let up = turn.with_event_routing(EventRouting::TargetAndAncestors(turn.event_scope().clone())); // 选择轮次及其祖先
    up.parallel::<ToolFinished>("read_file".into()).await?; // 使用同一事件类型向上汇报
    // design:end routing-up
    let mut seen = received.lock().unwrap().clone();
    seen.sort_unstable();
    assert_eq!(seen, vec!["A", "G", "R", "T1"]);
    println!("TargetAndAncestors(T1): {seen:?}");

    assert!(owner.dispose().await?.cleanup_failures.is_empty());
    assert!(runtime.snapshot().fibers.is_empty());
    Ok(())
}
