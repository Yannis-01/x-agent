//! Runnable checkpoints for the HTML Tutorial. Named regions are embedded verbatim.
use cordis_rs::{
    Event, EventRouting, FiberHandle, FiberState, InjectSpec, Listener, ListenerOptions, Plugin,
    PluginRunContext, PreparedPlugin, Runtime, Service,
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
    use cordis_rs::{InjectSpec, Plugin, PluginRunContext};
    use std::{convert::Infallible, io};

    pub struct AgentBanner;

    impl Plugin for AgentBanner {
        type Config = ();
        type Input = ();
        type PrepareError = Infallible;
        type ApplyError = io::Error;

        fn name(&self) -> &str {
            "agent.banner"
        }
        fn prepare(&self, config: ()) -> Result<(), Infallible> {
            Ok(config)
        }
        fn inject(&self, _: &()) -> InjectSpec {
            InjectSpec::none()
        }
        async fn apply(&self, _ctx: PluginRunContext, _: &()) -> io::Result<()> {
            println!("agent ready");
            Ok(())
        }
    }
    // tutorial:end first-plugin
}

// tutorial:start first-run
async fn chapter_1() -> DemoResult {
    use first::AgentBanner;

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let fiber = root.plugin(AgentBanner, ()).await?;
    let snapshot = fiber.ready().await?;
    assert_eq!(snapshot.state, FiberState::Active);
    assert!(fiber.dispose().await?.cleanup_failures.is_empty());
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
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }
    // tutorial:start cleanup
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        self.open.store(true, Ordering::SeqCst);
        println!("session watch opened");
        let open = self.open.clone();
        ctx.defer_sync("session watch", move || {
            open.store(false, Ordering::SeqCst);
            println!("session watch closed");
            Ok::<(), io::Error>(())
        })
        .map_err(io::Error::other)?;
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
    active(&fiber).await?;
    assert!(open.load(Ordering::SeqCst));
    let report = fiber.dispose().await?;
    assert!(report.cleanup_failures.is_empty());
    assert!(!open.load(Ordering::SeqCst));
    println!("cleanup complete");
    // tutorial:end dispose
    Ok(())
}

// tutorial:start service-contract
#[derive(Default)]
struct SessionNotes {
    notes: Mutex<BTreeMap<String, Vec<String>>>,
}
impl Service for SessionNotes {
    const NAME: &'static str = "tutorial.session-notes";
}
impl SessionNotes {
    fn add(&self, session: &str, text: &str) {
        self.notes
            .lock()
            .unwrap()
            .entry(session.into())
            .or_default()
            .push(text.into());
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
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }
    // tutorial:start publish
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        ctx.publish(Arc::new(SessionNotes::default()))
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
        InjectSpec::none().require::<SessionNotes>()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let notes = ctx.service::<SessionNotes>().map_err(io::Error::other)?;
        notes.add("session-a", "inspect src/main.rs");
        assert_eq!(notes.count("session-a"), 1);
        assert_eq!(notes.count("session-b"), 0);
        println!("session-a notes: {}", notes.count("session-a"));
        println!("session-b notes: {}", notes.count("session-b"));
        Ok(())
    }
    // tutorial:end inject
}

async fn chapter_3() -> DemoResult {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    // tutorial:start dependencies
    let client = root.plugin(NotesClient, ()).await?;
    let pending = client.ready().await?;
    assert_eq!(pending.state, FiberState::Pending);
    println!("waiting for: {}", pending.missing_dependencies.join(", "));
    let provider = root.plugin(NotesProvider, ()).await?;
    active(&provider).await?;
    active(&client).await?;
    // tutorial:end dependencies
    clean(&client).await?;
    clean(&provider).await?;
    assert!(root.lookup_service::<SessionNotes>().is_err());
    Ok(())
}

// tutorial:start event-types
struct ToolFinished;
impl Event for ToolFinished {
    const NAME: &'static str = "tutorial/tool-finished";
    type Args = String;
    type Output = ();
}
struct FindTool;
impl Event for FindTool {
    const NAME: &'static str = "tutorial/find-tool";
    type Args = String;
    type Output = String;
}
struct BuildPrompt;
impl Event for BuildPrompt {
    const NAME: &'static str = "tutorial/build-prompt";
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
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        event_steps(&ctx).await.map_err(io::Error::other)
    }
}

async fn event_steps(ctx: &PluginRunContext) -> DemoResult {
    // tutorial:start notification
    ctx.on::<ToolFinished>(
        ListenerOptions::default(),
        Listener::observer_sync(|_, tool| {
            println!("finished: {tool}");
            Ok(())
        }),
    )?;
    ctx.parallel::<ToolFinished>(EventRouting::Broadcast, "read_file".into())
        .await?;
    // tutorial:end notification
    // tutorial:start query
    ctx.on::<FindTool>(
        ListenerOptions::default(),
        Listener::responder_sync(|_, tool| {
            Ok((tool == "read_file").then(|| "builtin/read_file".into()))
        }),
    )?;
    let found = ctx
        .serial::<FindTool>(EventRouting::Broadcast, "read_file".into())
        .await?;
    assert_eq!(found.as_deref(), Some("builtin/read_file"));
    println!("provider: {}", found.unwrap());
    // tutorial:end query
    // tutorial:start waterfall
    ctx.on::<BuildPrompt>(
        ListenerOptions::default(),
        Listener::<BuildPrompt>::around(|_, text, next| {
            Box::pin(async move {
                let prompt = next.run(format!("rules | {text}")).await?;
                Ok(format!("{prompt} | trace"))
            })
        }),
    )?;
    ctx.on::<BuildPrompt>(
        ListenerOptions::default(),
        Listener::<BuildPrompt>::around(|_, text, next| {
            Box::pin(async move {
                if text.contains("secret") {
                    return Ok("denied".into());
                }
                next.run(text).await
            })
        }),
    )?;
    // tutorial:end waterfall
    let terminal_calls = Arc::new(AtomicUsize::new(0));
    // tutorial:start waterfall-run
    for question in ["explain src/main.rs", "print secret"] {
        let calls = terminal_calls.clone();
        let result = ctx
            .waterfall::<BuildPrompt, _, _>(EventRouting::Broadcast, question.into(), move |text| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(text)
                }
            })
            .await?;
        println!("prompt: {result}");
    }
    assert_eq!(terminal_calls.load(Ordering::SeqCst), 1);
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
    type Config = AgentConfig;
    type Input = AgentConfig;
    type PrepareError = io::Error;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "agent.step-budget"
    }
    fn prepare(&self, config: AgentConfig) -> io::Result<AgentConfig> {
        if config.max_steps == 0 {
            return Err(io::Error::other("max_steps must be greater than zero"));
        }
        Ok(config)
    }
    fn inject(&self, _: &AgentConfig) -> InjectSpec {
        InjectSpec::none()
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
    let invalid = PreparedPlugin::prepare(StepBudget, AgentConfig { max_steps: 0 });
    assert!(invalid.is_err());
    println!("invalid config: rejected before apply");
    let valid = PreparedPlugin::prepare(StepBudget, AgentConfig { max_steps: 4 })?;
    let fiber = runtime.context().spawn(valid).await?;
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
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        composition(&ctx, self.watch_open.clone())
            .await
            .map_err(io::Error::other)
    }
}

async fn composition(ctx: &PluginRunContext, open: Arc<AtomicBool>) -> DemoResult {
    // tutorial:start composition
    let banner = ctx.plugin(first::AgentBanner, ()).await?;
    active(&banner).await?;
    let watch = ctx.plugin(SessionWatch { open }, ()).await?;
    let before = watch.ready().await?;
    let after = watch.restart().await?;
    assert_eq!(after.state, FiberState::Active);
    assert_ne!(before.generation_id, after.generation_id);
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
    clean(&app).await?;
    assert!(!open.load(Ordering::SeqCst));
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
