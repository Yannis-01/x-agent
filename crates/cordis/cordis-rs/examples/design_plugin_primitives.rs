//! Executable examples of Cordis plugin primitives described in the detailed design.
use cordis_rs::{
    Context, Event, FiberState, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext,
    PreparedPlugin, Runtime,
};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
type DemoResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

// design:start service
#[derive(Default)]
struct NoteStore {
    notes: Mutex<Vec<String>>,
}
impl cordis_rs::Service for NoteStore {
    const NAME: &'static str = "example.notes";
}
impl NoteStore {
    fn add(&self, text: String) {
        self.notes.lock().unwrap().push(text);
    }
    fn count(&self) -> usize {
        self.notes.lock().unwrap().len()
    }
}
// design:end service

struct NotesPlugin;
impl Plugin for NotesPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "example.notes-plugin"
    }
    fn prepare(&self, config: ()) -> Result<(), Infallible> {
        Ok(config)
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        // design:start provide
        ctx.provide(Arc::new(NoteStore::default()))
            .map_err(io::Error::other)?;
        // design:end provide
        Ok(())
    }
}

struct AgentPlugin;
impl Plugin for AgentPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "example.agent"
    }
    fn prepare(&self, config: ()) -> Result<(), Infallible> {
        Ok(config)
    }
    // design:start require
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<NoteStore>()
    }
    // design:end require
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        call_notes(&ctx).map_err(io::Error::other)
    }
}

fn call_notes(ctx: &PluginRunContext) -> DemoResult {
    // design:start get
    let notes = ctx.get::<NoteStore>()?;
    notes.call(|store, _caller| store.add("review src/main.rs".into()))?;
    let count = notes.call(|store, _caller| store.count())?;
    println!("notes: {count}");
    // design:end get
    Ok(())
}

async fn runtime_view() -> DemoResult {
    // design:start runtime
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let same_view = root.clone();
    assert_eq!(runtime.snapshot().fibers.len(), 0);
    // design:end runtime
    drop(same_view);
    Ok(())
}

async fn dependencies() -> DemoResult {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    // design:start pending
    let agent = root.plugin(AgentPlugin, ()).await?;
    assert_eq!(agent.ready().await?.state, FiberState::Pending);
    let notes = root.plugin(NotesPlugin, ()).await?;
    assert_eq!(agent.ready().await?.state, FiberState::Active);
    // design:end pending
    assert_eq!(root.get::<NoteStore>()?.call(|store, _| store.count())?, 1);
    agent.retire().await?;
    notes.retire().await?;
    Ok(())
}

// design:start event-types
struct ToolFinished;
impl Event for ToolFinished {
    const NAME: &'static str = "example/tool-finished";
    type Args = String;
    type Output = ();
}
// design:end event-types
struct FindTool;
impl Event for FindTool {
    const NAME: &'static str = "example/find-tool";
    type Args = String;
    type Output = String;
}
struct BuildPrompt;
impl Event for BuildPrompt {
    const NAME: &'static str = "example/build-prompt";
    type Args = String;
    type Output = String;
}
struct Startup;
impl Event for Startup {
    const NAME: &'static str = "example/startup";
    type Args = ();
    type Output = ();
}
static ONCE_CALLS: AtomicUsize = AtomicUsize::new(0);

async fn event_examples(ctx: &PluginRunContext) -> DemoResult {
    // design:start on
    ctx.on::<ToolFinished>(
        Listener::observer_sync(|_listener, tool| {
            println!("finished: {tool}");
            Ok(())
        })
        .options(ListenerOptions::default()),
    )?;
    // design:end on

    // design:start emit
    ctx.emit::<ToolFinished>("read_file".into())?;
    println!("emit returned");
    // design:end emit

    // design:start parallel
    ctx.parallel::<ToolFinished>("write_file".into()).await?;
    println!("all notifications completed");
    // design:end parallel

    // design:start once
    ctx.once::<Startup>(
        Listener::observer_sync(|_, ()| {
            ONCE_CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .options(ListenerOptions::default()),
    )?;
    ctx.emit::<Startup>(())?;
    ctx.emit::<Startup>(())?;
    assert_eq!(ONCE_CALLS.load(Ordering::SeqCst), 1);
    // design:end once

    // design:start serial
    ctx.on::<FindTool>(
        Listener::responder_sync(|_, name| {
            Ok((name == "read_file").then(|| "builtin/read_file".to_owned()))
        })
        .options(ListenerOptions::default()),
    )?;
    let found = ctx.serial::<FindTool>("read_file".into()).await?;
    assert_eq!(found.as_deref(), Some("builtin/read_file"));
    // design:end serial

    // design:start bail
    let answer = ctx.bail::<FindTool>("read_file".into())?;
    let found = answer.await?;
    assert_eq!(found.as_deref(), Some("builtin/read_file"));
    // design:end bail

    // design:start waterfall
    ctx.on::<BuildPrompt>(
        Listener::around(|_, text, next| {
            Box::pin(async move {
                let answer = next.run(format!("rules | {text}")).await?;
                Ok(format!("{answer} | trace"))
            })
        })
        .options(ListenerOptions::default()),
    )?;
    let prompt = ctx
        .waterfall::<BuildPrompt, _, _>("explain main.rs".into(), |text| async move { Ok(text) })
        .await?;
    assert_eq!(prompt, "rules | explain main.rs | trace");
    // design:end waterfall
    Ok(())
}

struct EventPlugin;
impl Plugin for EventPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "example.events"
    }
    fn prepare(&self, config: ()) -> Result<(), Infallible> {
        Ok(config)
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        event_examples(&ctx).await.map_err(io::Error::other)
    }
}

struct ResourcePlugin {
    live: Arc<AtomicUsize>,
}
impl Plugin for ResourcePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "example.resources"
    }
    fn prepare(&self, config: ()) -> Result<(), Infallible> {
        Ok(config)
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let live = self.live.clone();
        // design:start effect
        ctx.effect_named("owned resource", move |_ctx| {
            live.fetch_add(1, Ordering::SeqCst);
            Ok::<_, io::Error>(move || async move {
                live.fetch_sub(1, Ordering::SeqCst);
                Ok::<(), io::Error>(())
            })
        })
        .map_err(io::Error::other)?;
        // design:end effect

        // design:start task
        let task = ctx.spawn_task(async { 6 * 7 }).map_err(io::Error::other)?;
        let result = task.join().await.map_err(io::Error::other)?;
        assert_eq!(*result, 42);
        // design:end task
        Ok(())
    }
}

struct AppPlugin;
impl Plugin for AppPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "example.app"
    }
    fn prepare(&self, config: ()) -> Result<(), Infallible> {
        Ok(config)
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        // design:start composition
        let notes = ctx
            .plugin(NotesPlugin, ())
            .await
            .map_err(io::Error::other)?;
        let agent = ctx
            .plugin(AgentPlugin, ())
            .await
            .map_err(io::Error::other)?;
        assert_eq!(
            notes.ready().await.map_err(io::Error::other)?.state,
            FiberState::Active
        );
        assert_eq!(
            agent.ready().await.map_err(io::Error::other)?.state,
            FiberState::Active
        );
        // design:end composition
        Ok(())
    }
}

async fn isolated_views() -> DemoResult {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    // design:start isolate
    let workspace_a = root.isolate::<NoteStore>();
    let workspace_b = root.isolate::<NoteStore>();
    let notes_a = workspace_a.plugin(NotesPlugin, ()).await?;
    let notes_b = workspace_b.plugin(NotesPlugin, ()).await?;
    workspace_a
        .get::<NoteStore>()?
        .call(|store, _| store.add("A".into()))?;
    assert_eq!(
        workspace_b
            .get::<NoteStore>()?
            .call(|store, _| store.count())?,
        0
    );
    // design:end isolate
    notes_a.retire().await?;
    notes_b.retire().await?;
    Ok(())
}

// design:start config-plugin
struct LimitPlugin;
impl Plugin for LimitPlugin {
    type Config = usize;
    type Input = usize;
    type PrepareError = io::Error;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "example.limit"
    }
    fn prepare(&self, limit: usize) -> io::Result<usize> {
        if limit == 0 {
            return Err(io::Error::other("limit must be positive"));
        }
        Ok(limit)
    }
    // design:start config-protocol
    fn config_protocol(&self) -> Option<cordis_rs::ConfigProtocol<Self>> {
        Some(
            cordis_rs::ConfigProtocol::new(
                |plugin: &Self, raw| {
                    let value = raw
                        .get::<usize>()
                        .ok_or(cordis_rs::ConfigError::Unsupported)?;
                    plugin
                        .prepare(*value)
                        .map_err(|error| cordis_rs::ConfigError::Message(error.to_string()))
                },
                |input| {
                    Ok(cordis_rs::ConfigValue::from_shared(input.clone()).with_projection(*input))
                },
            )
            .with_metadata(cordis_rs::ConfigValue::new("positive tool limit")),
        )
    }
    // design:end config-protocol
    fn inject(&self, _: &usize) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, _ctx: PluginRunContext, limit: &usize) -> io::Result<()> {
        println!("limit: {limit}");
        Ok(())
    }
}
// design:end config-plugin

async fn configuration() -> DemoResult {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    // design:start update
    let limit = root.plugin(LimitPlugin, 4).await?;
    let before = limit.id();
    let outcome = limit.update::<LimitPlugin>(8).await?; // 校验并提交原始配置，保留实例身份
    assert_eq!(outcome.snapshot().state, FiberState::Active);
    assert_eq!(limit.id(), before);
    limit.restart().await?;
    // design:end update

    // design:start shutdown
    let report = limit.retire().await?;
    assert_eq!(report.final_snapshot.state, FiberState::Disposed);
    assert!(report.cleanup_failures.is_empty());
    // design:end shutdown
    Ok(())
}

async fn single_service_swap() -> DemoResult {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    // design:start slot
    let slot = cordis_rs::sdk::ServiceSlot::<NoteStore>::new(root.clone());
    let first = PreparedPlugin::prepare(NotesPlugin, ())?;
    slot.replace(slot.status().revision(), first).await?;
    let old = slot.lease()?;
    old.add("kept by old version".into());
    let next = PreparedPlugin::prepare(NotesPlugin, ())?;
    slot.replace(slot.status().revision(), next).await?;
    assert_eq!(slot.lease()?.count(), 0);
    assert_eq!(old.count(), 1);
    drop(old);
    // design:end slot
    for report in slot.close().await {
        assert!(report?.cleanup_failures.is_empty());
    }
    Ok(())
}

async fn run_in_plugin<P: Plugin>(root: &Context, plugin: P, config: P::Config) -> DemoResult {
    let fiber = root.plugin(plugin, config).await?;
    assert_eq!(fiber.ready().await?.state, FiberState::Active);
    assert!(fiber.retire().await?.cleanup_failures.is_empty());
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> DemoResult {
    runtime_view().await?;
    dependencies().await?;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    run_in_plugin(&root, EventPlugin, ()).await?;
    let live = Arc::new(AtomicUsize::new(0));
    run_in_plugin(&root, ResourcePlugin { live: live.clone() }, ()).await?;
    assert_eq!(live.load(Ordering::SeqCst), 0);
    run_in_plugin(&root, AppPlugin, ()).await?;
    assert!(runtime.snapshot().fibers.is_empty());
    isolated_views().await?;
    configuration().await?;
    single_service_swap().await?;
    println!("plugin design examples: passed");
    Ok(())
}
