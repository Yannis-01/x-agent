//! Two sessions share a Runtime and keep their event delivery separate.
use cordis_rs::{Event, InjectSpec, Listener, Plugin, PluginRunContext, Runtime};
use std::{
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
};

struct ToolFinished;
impl Event for ToolFinished {
    const NAME: &'static str = "example/tool-finished";
    type Args = String;
    type Output = ();
}

#[derive(Clone)]
struct SessionListener {
    received: Arc<Mutex<Vec<String>>>,
}
impl Plugin for SessionListener {
    type Config = &'static str;
    type Input = &'static str;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "example.session-listener"
    }
    fn prepare(&self, name: &'static str) -> Result<&'static str, Infallible> {
        Ok(name)
    }
    fn inject(&self, _: &&'static str) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, name: &&'static str) -> io::Result<()> {
        // design:start session-listener
        let received = self.received.clone(); // 共享收件记录，用于核对谁收到事件
        let session_name = *name; // 保存这个监听所属的会话名
        ctx.on::<ToolFinished>(
            // 监听登记在启动插件所用的事件空间
            Listener::observer_sync(move |_, tool| {
                let message = format!("{session_name}: {tool}"); // 标明收到消息的会话
                println!("{message}"); // 输出本次接收结果
                received.lock().unwrap().push(message); // 保存结果供断言检查
                Ok(()) // 本次处理成功
            }),
        )
        .map_err(io::Error::other)?;
        // design:end session-listener
        Ok(())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // design:start session-dispatch
    let runtime = Runtime::new(tokio::runtime::Handle::current()); // 两个会话共用运行内核
    let root = runtime.context(); // 从根入口分配各会话的事件空间
    let session_a = root.with_event_namespace(root.new_event_namespace())?; // A 的事件入口
    let session_b = root.with_event_namespace(root.new_event_namespace())?; // B 的独立事件入口
    let received = Arc::new(Mutex::new(Vec::new())); // 记录实际收到的消息
    let listener = SessionListener {
        received: received.clone(), // 同一份插件定义，用共享记录观察接收结果
    };
    let a = session_a.plugin(listener.clone(), "A").await?; // 在 A 注册监听
    let b = session_b.plugin(listener, "B").await?; // 在 B 注册同类监听

    session_a.emit::<ToolFinished>("read_file".into())?; // 选择 A 的 Context，只向 A 派发
    assert_eq!(*received.lock().unwrap(), vec!["A: read_file"]); // B 没有收到这条事件
    session_b.emit::<ToolFinished>("write_file".into())?; // 切换到 B 的 Context，向 B 派发
    assert_eq!(
        *received.lock().unwrap(),
        vec!["A: read_file", "B: write_file"]
    ); // A 也没有收到 B 的事件
    // design:end session-dispatch
    assert!(a.retire().await?.cleanup_failures.is_empty());
    assert!(b.retire().await?.cleanup_failures.is_empty());
    assert!(runtime.snapshot().fibers.is_empty());
    Ok(())
}
