//! Runnable checkpoints for the HTML Tutorial. Named regions are embedded verbatim.
use cordis_rs::{
    Event, FiberHandle, FiberState, InjectSpec, Listener, Plugin, PluginRunContext, Runtime,
    Service,
};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

type DemoResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

mod first {
    // tutorial:start first-plugin
    use cordis_rs::{PluginRunContext, sdk::FunctionPlugin};
    use std::{io, sync::Arc};

    pub fn agent_banner() -> FunctionPlugin<()> {
        FunctionPlugin::new(
            "agent.banner", // 这份插件在状态和日志中的名称
            |_ctx: PluginRunContext, _config: Arc<()>| async {
                println!("agent ready"); // 插件每次启动时执行此函数
                Ok::<(), io::Error>(())
            },
        )
    }
    // tutorial:end first-plugin
}

// tutorial:start first-run
async fn chapter_1() -> DemoResult {
    use first::agent_banner;

    let runtime = Runtime::new(tokio::runtime::Handle::current()); // 启动器创建共享运行时
    let root = runtime.context();
    let fiber = root.plugin(agent_banner(), ()).await?; // 挂载插件，取得控制句柄
    let snapshot = fiber.ready().await?; // 等待本轮启动判断完成
    assert_eq!(snapshot.state, FiberState::Active); // 确认插件真正启动成功
    assert!(fiber.dispose().await?.cleanup_failures.is_empty()); // 退出示例前完成资源清理
    Ok(())
}
// tutorial:end first-run

struct SessionWatch {
    open: Arc<AtomicBool>,
}
impl Plugin for SessionWatch {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "agent.session-watch"
    }
    fn prepare(&self, config: ()) -> Result<(), Infallible> {
        Ok(config)
    }
    // tutorial:start cleanup
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let open = self.open.clone();
        ctx.effect(move |_| {
            open.store(true, Ordering::SeqCst); // 初始化监听，与返回的清理一起登记
            println!("session watch opened");
            Ok::<_, io::Error>(move || async move {
                open.store(false, Ordering::SeqCst); // 插件结束时关闭监听
                println!("session watch closed");
                Ok::<(), io::Error>(())
            })
        })
        .map_err(io::Error::other)?; // 框架接管返回的清理动作
        Ok(())
    }
    // tutorial:end cleanup
}

async fn chapter_2() -> DemoResult {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    // tutorial:start dispose
    let open = Arc::new(AtomicBool::new(false));
    let fiber = runtime
        .context()
        .plugin(SessionWatch { open: open.clone() }, ())
        .await?;
    active(&fiber).await?; // 先确认插件已进入 Active
    assert!(open.load(Ordering::SeqCst));
    let report = fiber.dispose().await?; // 等待插件退出和清理完成
    assert!(report.cleanup_failures.is_empty());
    assert!(!open.load(Ordering::SeqCst)); // 验证没有遗留打开的监听
    println!("cleanup complete");
    // tutorial:end dispose
    Ok(())
}

// tutorial:start service-contract
#[derive(Default)]
struct SessionNotes {
    notes: Mutex<BTreeMap<String, Vec<String>>>, // 用会话 ID 分开保存笔记
}
impl Service for SessionNotes {
    const NAME: &'static str = "tutorial.session-notes";
}
impl SessionNotes {
    fn add(&self, session: &str, text: &str) {
        self.notes
            .lock()
            .unwrap()
            .entry(session.into()) // 只选择这一个会话的数据
            .or_default()
            .push(text.into()); // 把笔记追加到该会话
    }
    fn count(&self, session: &str) -> usize {
        self.notes.lock().unwrap().get(session).map_or(0, Vec::len)
    }
}
// tutorial:end service-contract

struct NotesProvider;
impl Plugin for NotesProvider {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "agent.notes-provider"
    }
    fn prepare(&self, config: ()) -> Result<(), Infallible> {
        Ok(config)
    }
    // tutorial:start publish
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        ctx.provide(Arc::new(SessionNotes::default())) // 本次启动创建并发布一份服务
            .map_err(io::Error::other)?;
        Ok(())
    }
    // tutorial:end publish
}

struct NotesClient;
impl Plugin for NotesClient {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "agent.notes-client"
    }
    fn prepare(&self, config: ()) -> Result<(), Infallible> {
        Ok(config)
    }
    // tutorial:start inject
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<SessionNotes>() // 笔记服务就绪后才运行 apply
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let notes = ctx.get::<SessionNotes>().map_err(io::Error::other)?; // 取得调用笔记服务的引用
        notes
            .call(|notes, _caller| {
                notes.add("session-a", "inspect src/main.rs"); // 写入 session-a 的笔记
                assert_eq!(notes.count("session-a"), 1);
                assert_eq!(notes.count("session-b"), 0); // 确认没有写进另一个会话
                println!("session-a notes: {}", notes.count("session-a"));
                println!("session-b notes: {}", notes.count("session-b"));
            })
            .map_err(io::Error::other)?;
        Ok(())
    }
    // tutorial:end inject
}

async fn chapter_3() -> DemoResult {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    // tutorial:start dependencies
    let client = root.plugin(NotesClient, ()).await?; // 故意先挂载服务调用方
    let pending = client.ready().await?;
    assert_eq!(pending.state, FiberState::Pending); // 缺少服务时暂不执行 apply
    println!("waiting for: {}", pending.missing_dependencies.join(", "));
    let provider = root.plugin(NotesProvider, ()).await?; // 随后加载服务提供方
    active(&provider).await?;
    active(&client).await?; // 依赖满足后调用方自动启动
    // tutorial:end dependencies
    clean(&client).await?;
    clean(&provider).await?;
    assert!(root.get::<SessionNotes>().is_err());
    Ok(())
}

// tutorial:start event-types
struct ToolFinished;
impl Event for ToolFinished {
    const NAME: &'static str = "tutorial/tool-finished"; // 通知工具执行完毕
    type Args = String;
    type Output = ();
}
struct FindTool;
impl Event for FindTool {
    const NAME: &'static str = "tutorial/find-tool"; // 请求一个工具提供方
    type Args = String;
    type Output = String;
}
struct BuildPrompt;
impl Event for BuildPrompt {
    const NAME: &'static str = "tutorial/build-prompt"; // 共同处理一段提示词
    type Args = String;
    type Output = String;
}
// tutorial:end event-types

struct EventDemo;
impl Plugin for EventDemo {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "agent.event-demo"
    }
    fn prepare(&self, config: ()) -> Result<(), Infallible> {
        Ok(config)
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        event_steps(&ctx).await.map_err(io::Error::other)
    }
}

async fn event_steps(ctx: &PluginRunContext) -> DemoResult {
    // tutorial:start notification
    ctx.on::<ToolFinished>(Listener::sync(|_, tool| {
        println!("finished: {tool}");
        Ok(())
    }))?; // 监听工具完成消息，随插件移除
    ctx.parallel::<ToolFinished>("read_file".into()).await?; // 通知并等待本次监听完成
    // tutorial:end notification
    // tutorial:start query
    ctx.on::<FindTool>(Listener::responder_sync(|_, tool| {
        Ok((tool == "read_file").then(|| "builtin/read_file".into())) // 处理该工具时返回答案
    }))?;
    let found = ctx.serial::<FindTool>("read_file".into()).await?; // 按顺序询问，得到答案后停止
    assert_eq!(found.as_deref(), Some("builtin/read_file"));
    println!("provider: {}", found.unwrap());
    // tutorial:end query
    // tutorial:start waterfall
    ctx.on::<BuildPrompt>(Listener::<BuildPrompt>::around(|_, text, next| {
        Box::pin(async move {
            let prompt = next.run(format!("rules | {text}")).await?; // 先加规则，再继续后续处理
            Ok(format!("{prompt} | trace")) // 下游返回后，再补追踪信息
        })
    }))?;
    ctx.on::<BuildPrompt>(Listener::<BuildPrompt>::around(|_, text, next| {
        Box::pin(async move {
            if text.contains("secret") {
                return Ok("denied".into()); // 直接返回，跳过后续和默认处理
            }
            next.run(text).await // 允许时继续传递输入
        })
    }))?;
    // tutorial:end waterfall
    let terminal_calls = Arc::new(AtomicUsize::new(0));
    // tutorial:start waterfall-run
    for question in ["explain src/main.rs", "print secret"] {
        let calls = terminal_calls.clone();
        let result = ctx
            .waterfall::<BuildPrompt, _, _>(question.into(), move |text| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst); // 记录默认函数实际执行次数
                    Ok(text)
                }
            })
            .await?;
        println!("prompt: {result}");
    }
    assert_eq!(terminal_calls.load(Ordering::SeqCst), 1); // 被拒绝的问题没有执行默认函数
    // tutorial:end waterfall-run
    Ok(())
}

async fn chapter_4() -> DemoResult {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let fiber = runtime.context().plugin(EventDemo, ()).await?;
    active(&fiber).await?;
    clean(&fiber).await
}

// tutorial:start config
#[derive(Clone)]
struct AgentConfig {
    max_steps: usize,
}
struct StepBudget;
impl Plugin for StepBudget {
    type Config = AgentConfig; // 外部传入的配置类型
    type Input = AgentConfig; // 检查后交给 apply 的值
    type PrepareError = io::Error;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "agent.step-budget"
    }
    fn prepare(&self, config: AgentConfig) -> io::Result<AgentConfig> {
        if config.max_steps == 0 {
            // 加载前拒绝无效的步数上限
            return Err(io::Error::other("max_steps must be greater than zero"));
        }
        Ok(config)
    }
    async fn apply(&self, _ctx: PluginRunContext, config: &AgentConfig) -> io::Result<()> {
        println!("max steps: {}", config.max_steps);
        Ok(())
    }
}
// tutorial:end config

async fn chapter_5() -> DemoResult {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    // tutorial:start config-run
    let invalid = runtime
        .context()
        .plugin(StepBudget, AgentConfig { max_steps: 0 })
        .await;
    assert!(invalid.is_err()); // 无效配置还未进入 apply
    println!("invalid config: rejected before apply");
    let fiber = runtime
        .context()
        .plugin(StepBudget, AgentConfig { max_steps: 4 })
        .await?; // 内部校验配置，通过后启动插件
    active(&fiber).await?;
    // tutorial:end config-run
    clean(&fiber).await
}

struct AgentApp {
    watch_open: Arc<AtomicBool>,
}
impl Plugin for AgentApp {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "agent.app"
    }
    fn prepare(&self, config: ()) -> Result<(), Infallible> {
        Ok(config)
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        composition(&ctx, self.watch_open.clone())
            .await
            .map_err(io::Error::other)
    }
}

async fn composition(ctx: &PluginRunContext, open: Arc<AtomicBool>) -> DemoResult {
    // tutorial:start composition
    let banner = ctx.plugin(first::agent_banner(), ()).await?; // 将启动提示挂为子插件
    active(&banner).await?;
    let watch = ctx.plugin(SessionWatch { open }, ()).await?; // 会话监听也归这个父插件管理
    let before = watch.ready().await?;
    let after = watch.restart().await?; // 旧监听先关闭，再打开新一轮
    assert_eq!(after.state, FiberState::Active);
    assert_ne!(before.generation_id, after.generation_id); // 确认已经换到新的运行轮次
    println!("child restarted: new generation");
    // tutorial:end composition
    Ok(())
}

async fn chapter_6() -> DemoResult {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    // tutorial:start composition-run
    let open = Arc::new(AtomicBool::new(false));
    let app = runtime
        .context()
        .plugin(
            AgentApp {
                watch_open: open.clone(),
            },
            (),
        )
        .await?;
    active(&app).await?;
    println!("parent active");
    clean(&app).await?; // 仅卸载父插件，也会清理子插件
    assert!(!open.load(Ordering::SeqCst)); // 验证子插件的监听已经关闭
    println!("children cleaned: true");
    // tutorial:end composition-run
    Ok(())
}

async fn active(fiber: &FiberHandle) -> DemoResult {
    let snapshot = fiber.ready().await?;
    assert_eq!(snapshot.state, FiberState::Active, "{:?}", snapshot.failure);
    Ok(())
}
async fn clean(fiber: &FiberHandle) -> DemoResult {
    let report = fiber.dispose().await?;
    assert!(
        report.cleanup_failures.is_empty(),
        "{:?}",
        report.cleanup_failures
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> DemoResult {
    let selected = std::env::args().nth(1).unwrap_or_else(|| "all".into());
    if !matches!(selected.as_str(), "all" | "1" | "2" | "3" | "4" | "5" | "6") {
        return Err(io::Error::other("choose a chapter: 1..6 or all").into());
    }
    for chapter in 1..=6 {
        if selected == "all" || selected == chapter.to_string() {
            match chapter {
                1 => chapter_1().await?,
                2 => chapter_2().await?,
                3 => chapter_3().await?,
                4 => chapter_4().await?,
                5 => chapter_5().await?,
                6 => chapter_6().await?,
                _ => unreachable!(),
            }
            println!("chapter {chapter}: passed");
        }
    }
    Ok(())
}
