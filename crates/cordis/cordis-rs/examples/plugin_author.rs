//! Executable source for the plugin-author guide. Region markers feed HTML.
use cordis_rs::{
    Event, EventRouting, InjectSpec, InterceptedService, Listener, ListenerOptions,
    LogExporterOptions, ObservationFilter, ObservationTopic, Plugin, PluginRunContext,
    PreparedPlugin, Runtime, Service, UpdateDecision,
};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

type GuideResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

// guide:start event-type
struct ToolFinished;
impl Event for ToolFinished {
    const NAME: &'static str = "agent/tool-finished";
    type Args = String; // 工具名称
    type Output = (); // 通知不需要返回业务结果
}

struct FindTool;
impl Event for FindTool {
    const NAME: &'static str = "agent/find-tool";
    type Args = String;
    type Output = String;
}
struct BuildPrompt;
impl Event for BuildPrompt {
    const NAME: &'static str = "agent/build-prompt";
    type Args = String;
    type Output = String;
}
// guide:end event-type

// guide:start service-type
struct Tools;
impl Service for Tools {
    const NAME: &'static str = "guide.tools";
}
impl Tools {
    fn run(&self, name: &str) -> String {
        format!("{name}: completed")
    }
}
// guide:end service-type

impl InterceptedService for Tools {
    type Config = u64;
    type Intercept = u64;
    fn merge(timeout_ms: &mut u64, local_timeout_ms: &u64) {
        *timeout_ms = *local_timeout_ms;
    }
}

#[derive(Clone)]
struct SessionId(String);

async fn context(ctx: &PluginRunContext) -> GuideResult {
    // guide:start context
    let logger = ctx.logger();
    logger.info("turn started");
    let run = ctx.with_extension(SessionId("session-a".into()));
    assert_eq!(run.extension::<SessionId>().unwrap().0, "session-a");
    // guide:end context
    Ok(())
}

fn listen(ctx: &PluginRunContext) -> GuideResult<Arc<AtomicUsize>> {
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    // guide:start listen
    ctx.on::<ToolFinished>(
        ListenerOptions::default(),
        Listener::sync(move |_, tool| {
            println!("tool finished: {tool}");
            observed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
    )?;
    // guide:end listen
    Ok(count)
}

fn internal_status(ctx: &PluginRunContext) -> GuideResult {
    // guide:start internal-status
    ctx.on::<cordis_rs::InternalStatus>(
        ListenerOptions::global(),
        Listener::sync(|_, change: cordis_rs::StatusChange| {
            println!(
                "{}: {:?} -> {:?}",
                change.current.plugin_name, change.previous, change.current.state
            );
            Ok(())
        }),
    )?;
    // guide:end internal-status
    Ok(())
}

fn internal_service(ctx: &PluginRunContext) -> GuideResult {
    // guide:start internal-service
    ctx.on::<cordis_rs::InternalService>(
        ListenerOptions::global(),
        Listener::sync(|_, change: cordis_rs::ServiceChange| {
            println!(
                "{}: visible={}, available={}",
                change.name, change.visible, change.available
            );
            let _snapshot = change.value::<Tools>(); // 数据快照；调用服务仍使用 ServiceRef。
            Ok(())
        }),
    )?;
    // guide:end internal-service
    Ok(())
}

fn traceable(ctx: &PluginRunContext) -> GuideResult {
    // guide:start traceable
    let object = cordis_rs::Traceable::new(Arc::new(Tools), ctx.context().clone());
    let caller = ctx.with_extension(SessionId("session-b".into()));
    let view = cordis_rs::get_traceable(caller.context(), &object);
    let result = view.call(|tools, trace| {
        let session = trace.caller().extension::<SessionId>().unwrap();
        tools.run(&session.0)
    })?;
    assert_eq!(result, "session-b: completed");
    // guide:end traceable
    Ok(())
}

#[cfg(feature = "loader")]
async fn context_loader(root: &cordis_rs::Context) -> GuideResult {
    use cordis_rs::{loader::LiveLoader, sdk::FunctionPlugin};
    let manager = root
        .spawn(PreparedPlugin::prepare(
            FunctionPlugin::new(
                "guide-loader",
                |ctx: PluginRunContext, _: Arc<()>| async move {
                    // The manager owns cleanup; other plugins consume this same controller.
                    ctx.provide(Arc::new(LiveLoader::owned(&ctx)?))?;
                    Ok::<_, cordis_rs::ResourceError>(())
                },
            ),
            (),
        )?)
        .await?;
    // guide:start context-loader
    let consumer = FunctionPlugin::new(
        "inventory",
        |ctx: PluginRunContext, _: Arc<()>| async move {
            let loader = ctx.loader().map_err(io::Error::other)?;
            let entries = loader.settle().await.map_err(io::Error::other)?;
            for entry in entries {
                println!(
                    "{}: enabled={}, state={:?}",
                    entry.plugin_name,
                    entry.enabled,
                    entry.fiber.map(|f| f.state)
                );
            }
            Ok::<_, io::Error>(())
        },
    )
    .inject(InjectSpec::none().require::<LiveLoader>());
    // guide:end context-loader
    let consumer = root.spawn(PreparedPlugin::prepare(consumer, ())?).await?;
    assert_eq!(
        consumer.settle().await?.state,
        cordis_rs::FiberState::Active
    );
    consumer.dispose().await?;
    manager.dispose().await?;
    Ok(())
}

async fn emit(ctx: &PluginRunContext) -> GuideResult {
    // guide:start emit
    ctx.parallel::<ToolFinished>(EventRouting::Broadcast, "grep".into())
        .await?;
    // 返回时，这次选中的通知监听已执行完。
    // guide:end emit
    Ok(())
}

fn emit_now(ctx: &PluginRunContext) -> GuideResult {
    // guide:start emit-now
    ctx.emit::<ToolFinished>(EventRouting::Broadcast, "read_file".into())?;
    // 异步监听进入等待后，后续工作由框架继续调度。
    // guide:end emit-now
    Ok(())
}

async fn emit_parallel(ctx: &PluginRunContext) -> GuideResult {
    // guide:start emit-parallel
    ctx.parallel::<ToolFinished>(EventRouting::Broadcast, "write_file".into())
        .await?;
    // guide:end emit-parallel
    Ok(())
}

async fn once(ctx: &PluginRunContext) -> GuideResult {
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    // guide:start once
    ctx.once::<ToolFinished>(
        ListenerOptions::default().prepend(),
        Listener::sync(move |_, _| {
            observed.fetch_add(1, Ordering::SeqCst);
            println!("first tool finished in this run");
            Ok(())
        }),
    )?;
    // guide:end once
    emit(ctx).await?;
    emit(ctx).await?;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    Ok(())
}

async fn query(ctx: &PluginRunContext) -> GuideResult {
    // guide:start query
    ctx.on::<FindTool>(
        ListenerOptions::default(),
        Listener::responder_sync(|_, name| Ok((name == "grep").then(|| "builtin/grep".into()))),
    )?;
    let provider = ctx
        .serial::<FindTool>(EventRouting::Broadcast, "grep".into())
        .await?;
    assert_eq!(provider.as_deref(), Some("builtin/grep"));
    // guide:end query
    assert_eq!(
        ctx.serial::<FindTool>(EventRouting::Broadcast, "missing".into())
            .await?,
        None
    );
    Ok(())
}

fn query_sync(ctx: &PluginRunContext) -> GuideResult {
    // guide:start query-sync
    let provider = ctx
        .bail::<FindTool>(EventRouting::Broadcast, "grep".into())?
        .into_value()
        .expect("this event registers synchronous listeners only");
    assert_eq!(provider.as_deref(), Some("builtin/grep"));
    // guide:end query-sync
    Ok(())
}

fn mapper(ctx: &PluginRunContext) -> GuideResult {
    // guide:start mapper
    ctx.on::<BuildPrompt>(
        ListenerOptions::default(),
        Listener::<BuildPrompt>::mapper(|_, text| async move { Ok(text.trim().to_owned()) }),
    )?;
    // guide:end mapper
    Ok(())
}

async fn waterfall(ctx: &PluginRunContext) -> GuideResult {
    // guide:start waterfall
    ctx.on::<BuildPrompt>(
        ListenerOptions::default(),
        Listener::<BuildPrompt>::around(|_, text, next| {
            Box::pin(async move {
                let prompt = next.run(format!("rules\n{text}")).await?;
                Ok(format!("{prompt}\ntrace"))
            })
        }),
    )?;
    let prompt = ctx
        .waterfall::<BuildPrompt, _, _>(
            EventRouting::Broadcast,
            " question ".into(),
            |text| async move { Ok(text) },
        )
        .await?;
    assert_eq!(prompt, "rules\nquestion\ntrace");
    // guide:end waterfall
    Ok(())
}

async fn short_circuit(ctx: &PluginRunContext) -> GuideResult {
    // guide:start short-circuit
    ctx.on::<BuildPrompt>(
        ListenerOptions::default().prepend(),
        Listener::<BuildPrompt>::around(|_, text, next| {
            Box::pin(async move {
                if text.contains("secret") {
                    return Ok("blocked".into());
                }
                next.run(text).await
            })
        }),
    )?;
    let result = ctx
        .waterfall::<BuildPrompt, _, _>(
            EventRouting::Broadcast,
            "secret".into(),
            |text| async move { Ok(text) },
        )
        .await?;
    assert_eq!(result, "blocked");
    // guide:end short-circuit
    Ok(())
}

async fn routing(ctx: &PluginRunContext) -> GuideResult {
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    // guide:start routing
    let session = ctx.with_child_event_scope();
    session.on::<ToolFinished>(
        ListenerOptions::default(),
        Listener::sync(move |_, _| {
            observed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
    )?;
    ctx.parallel::<ToolFinished>(
        EventRouting::Subtree(session.event_scope().clone()),
        "grep".into(),
    )
    .await?;
    // guide:end routing
    assert_eq!(count.load(Ordering::SeqCst), 1);
    Ok(())
}

async fn filter(ctx: &PluginRunContext) -> GuideResult {
    // guide:start filter
    let dispatch = ctx.dispatch::<ToolFinished>(
        EventRouting::Broadcast,
        "grep".into(),
        cordis_rs::DispatchMode::Emit,
    )?;
    let regular = dispatch.filter(|listener| !listener.is_once())?;
    regular.emit()?;
    // guide:end filter
    // guide:start prepared-dispatch
    // 在提交业务状态前执行发送检查并选定监听。
    let dispatch = ctx.dispatch::<ToolFinished>(
        EventRouting::Broadcast,
        "grep".into(),
        cordis_rs::DispatchMode::Emit,
    )?;
    // 此处提交业务状态；之后的通知不能否决已经提交的结果。
    let logger = ctx.logger();
    dispatch.emit_contained(move |failure| {
        logger.warn(format!(
            "listener {} failed: {}",
            failure.registration, failure.error
        ));
    })?;
    // guide:end prepared-dispatch
    Ok(())
}

fn checks(ctx: &PluginRunContext) -> GuideResult {
    // guide:start checks
    ctx.on_dispatch::<ToolFinished, _>(ListenerOptions::default(), |request| {
        let tool = request.args().trim().to_owned();
        Ok(request.with_args(tool))
    })?;
    ctx.on_listen::<ToolFinished, _>(ListenerOptions::default(), |registration| {
        println!("tool notification listener registered");
        Ok(registration)
    })?;
    // guide:end checks
    Ok(())
}

fn publish(ctx: &PluginRunContext) -> GuideResult {
    // guide:start publish
    ctx.provide(Arc::new(Tools))?;
    // 这份插件启动成功后，其他已声明 Tools 依赖的插件才能使用它。
    // guide:end publish
    Ok(())
}

fn service(ctx: &PluginRunContext) -> GuideResult {
    // guide:start service
    let tools = ctx.service::<Tools>()?;
    let output = tools.run("grep");
    assert_eq!(output, "grep: completed");
    // guide:end service
    Ok(())
}

async fn service_ref(ctx: &PluginRunContext) -> GuideResult {
    // guide:start service-ref
    let tools = ctx.get::<Tools>()?;
    let output = tools.call(|catalog, _caller| catalog.run("grep"))?;
    assert_eq!(output, "grep: completed");
    // guide:end service-ref
    Ok(())
}

async fn service_lease(ctx: &PluginRunContext) -> GuideResult {
    // guide:start service-lease
    let tools = ctx.get::<Tools>()?;
    let output = tools
        .call_async(|lease, _caller| async move { lease.run("read_file") })
        .await?;
    assert_eq!(output, "read_file: completed");
    // guide:end service-lease
    // CORDIS-FU-005: the original nested invocation must also remain safe.
    let nested = tools
        .call_async(|lease, _| async move { lease.call(|catalog| catalog.run("read_file")) })
        .await?;
    assert_eq!(nested, "read_file: completed");
    Ok(())
}

fn realm(ctx: &PluginRunContext) -> GuideResult {
    // guide:start realm
    let realm = ctx.new_realm::<Tools>();
    let session = ctx.with_realm::<Tools>(realm)?;
    session.publish(Arc::new(Tools))?;
    let tools = session.service::<Tools>()?;
    assert_eq!(tools.run("grep"), "grep: completed");
    // guide:end realm
    Ok(())
}

fn intercept(ctx: &PluginRunContext) -> GuideResult {
    // guide:start intercept
    let local = ctx.with_service_intercept::<Tools>(500);
    let timeout_ms = local.resolve_intercept::<Tools>(100, [])?;
    assert_eq!(timeout_ms, 500);
    // Tools 自己实现 merge，决定如何解释这些局部设置。
    // guide:end intercept
    Ok(())
}

async fn cleanup(ctx: &PluginRunContext) -> GuideResult {
    let closed = Arc::new(AtomicBool::new(false));
    let on_close = closed.clone();
    // guide:start defer
    let cleanup = ctx.defer("session tool connection", move || async move {
        on_close.store(true, Ordering::SeqCst);
        Ok::<(), io::Error>(()) // 在这里关闭连接或释放会话临时资源。
    })?;
    cleanup.dispose().await?; // 也可以提前关闭，动作只执行一次。
    // guide:end defer
    assert!(closed.load(Ordering::SeqCst));
    Ok(())
}

async fn acquire(ctx: &PluginRunContext) -> GuideResult {
    // guide:start acquire
    let resources = ctx.effect("tool connection", |_| {
        println!("open tool connection");
        Ok::<_, io::Error>(|| async {
            println!("close tool connection");
            Ok::<(), io::Error>(())
        })
    })?;
    resources.close().await?;
    // guide:end acquire
    Ok(())
}

async fn resource_group(ctx: &PluginRunContext) -> GuideResult {
    // guide:start resource-group
    let output = Arc::new(Mutex::new(vec!["tool output".to_owned()]));
    let owned = output.clone();
    let turn = ctx.new_resource_group("turn temporary tools")?;
    turn.defer("release tool output buffer", move || async move {
        owned.lock().unwrap().clear();
        Ok::<(), io::Error>(())
    })?;
    turn.close().await?; // 只结束这个资源组，插件仍可继续处理下一轮。
    assert!(output.lock().unwrap().is_empty());
    // guide:end resource-group
    // guide:start stable-effect
    let retained = ctx.effect("cached registry entry", |_| {
        Ok::<_, io::Error>(|| async { Ok::<(), io::Error>(()) })
    })?;
    retained.close().await?;
    // Stable Fiber ownership is chosen internally, including Pending custom effects.
    // guide:end stable-effect
    Ok(())
}

async fn task(ctx: &PluginRunContext) -> GuideResult {
    // guide:start task
    let task = ctx.spawn_task(async { "tool output ready".to_owned() })?;
    let output = task.join().await?;
    assert_eq!(output.as_str(), "tool output ready");
    // guide:end task
    Ok(())
}

fn cancellation(ctx: &PluginRunContext) -> GuideResult {
    // guide:start cancellation
    let cancellation = ctx.cancellation();
    ctx.spawn_task(async move {
        tokio::select! {
            _ = cancellation.cancelled() => {},
            _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => {},
        }
    })?;
    // guide:end cancellation
    Ok(())
}

async fn ownership(ctx: &PluginRunContext) -> GuideResult {
    // guide:start ownership
    let resource =
        ctx.owned_cleanup("session tool channel", || async { Ok::<(), io::Error>(()) })?;
    let detached = resource.detach()?;
    let adopted = ctx.adopt_cleanup(detached)?; // 接收方使用自己的 ctx 接管。
    adopted.dispose().await?;
    // guide:end ownership
    Ok(())
}

fn config(ctx: &PluginRunContext) -> GuideResult {
    // guide:start config-ref
    let config = ctx.config_ref::<GuidePlugin>()?;
    let _current = config.snapshot()?;
    ctx.on_update_decision(|_| async { Ok::<_, io::Error>(UpdateDecision::Restart) })?;
    // guide:end config-ref
    Ok(())
}

fn validation() -> GuideResult {
    use cordis_rs::sdk::validation::{ConfigSchema, ValidationError, ValidationIssue};
    // guide:start validation
    let schema = ConfigSchema::new(|max_tool_calls: usize| {
        if max_tool_calls == 0 {
            Err(ValidationError::new([ValidationIssue::new(
                "max_tool_calls must be positive",
            )]))
        } else {
            Ok(max_tool_calls)
        }
    });
    assert_eq!(schema.validate(4)?, 4);
    assert!(schema.validate(0).is_err());
    // guide:end validation
    Ok(())
}

fn logger(ctx: &PluginRunContext) {
    // guide:start logger
    let logger = ctx.named_logger("tool.grep");
    logger.info("tool started");
    logger.warn("tool output truncated");
    // guide:end logger
}

fn exporter(ctx: &PluginRunContext) -> GuideResult {
    // guide:start exporter
    ctx.log_exporter(LogExporterOptions::default(), |record| {
        println!("{record:?}")
    })?;
    // guide:end exporter
    Ok(())
}

fn observe(ctx: &PluginRunContext) -> GuideResult {
    // guide:start observe
    ctx.observe(
        ObservationFilter::Topic(ObservationTopic::Fiber),
        |record| async move {
            println!("plugin state changed: {:?}", record.kind);
            Ok(())
        },
    )?;
    // guide:end observe
    Ok(())
}

fn property(ctx: &PluginRunContext) -> GuideResult {
    use cordis_rs::sdk::{Accessor, Property, PropertyContextExt, ReflectionExt};
    // guide:start property
    struct ToolBudget;
    impl Property for ToolBudget {
        const NAME: &'static str = "agent.tool-budget";
        type Value = u32;
    }
    ctx.accessor::<ToolBudget>(Accessor::readonly(|_caller| Ok(Arc::new(8))))?;
    let remaining = ctx.read_property::<ToolBudget>()?;
    assert_eq!(*remaining, 8);
    // guide:end property
    Ok(())
}

#[cfg(feature = "timer")]
async fn timer(ctx: &PluginRunContext) -> GuideResult {
    // guide:start timer
    let task = ctx
        .timer()
        .timeout(std::time::Duration::from_millis(1), || async {
            println!("retry model request");
        })?;
    task.join().await?;
    // guide:end timer
    // guide:start interval
    let heartbeat = ctx
        .timer()
        .interval(std::time::Duration::from_millis(10), || async {
            println!("turn still running");
        })?;
    heartbeat.dispose().await?;
    // guide:end interval
    Ok(())
}

#[cfg(feature = "environment")]
fn environment() -> GuideResult {
    use cordis_rs::sdk::environment::Environment;
    // guide:start environment
    let environment = Environment::from_pairs([("MODEL_NAME", "code-model")])?;
    let model = environment.expand("${MODEL_NAME}")?;
    assert_eq!(model, "code-model");
    // guide:end environment
    Ok(())
}

struct ToolConsumer;
impl Plugin for ToolConsumer {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "tool-consumer"
    }
    fn prepare(&self, config: ()) -> Result<(), Infallible> {
        Ok(config)
    }
    // guide:start inject
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<Tools>()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), io::Error> {
        let tools = ctx.service::<Tools>().map_err(io::Error::other)?;
        assert_eq!(tools.run("grep"), "grep: completed");
        Ok(())
    }
    // guide:end inject
}

async fn children(ctx: &PluginRunContext) -> GuideResult {
    // guide:start children
    let child = ctx.plugin(ToolConsumer, ()).await?;
    let _state = child.state();
    // 父插件退出时也会清理这个子插件。
    // guide:end children
    // guide:start fiber
    let _state = child.state();
    let _after_restart = child.restart().await?;
    let report = child.dispose().await?;
    assert!(report.cleanup_failures.is_empty());
    // guide:end fiber
    Ok(())
}

async fn run_guide(ctx: &PluginRunContext) -> GuideResult {
    context(ctx).await?;
    publish(ctx)?;
    service(ctx)?;
    service_ref(ctx).await?;
    service_lease(ctx).await?;
    realm(ctx)?;
    intercept(ctx)?;
    let count = listen(ctx)?;
    internal_status(ctx)?;
    internal_service(ctx)?;
    traceable(ctx)?;
    emit(ctx).await?;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    emit_now(ctx)?;
    assert_eq!(count.load(Ordering::SeqCst), 2);
    emit_parallel(ctx).await?;
    assert_eq!(count.load(Ordering::SeqCst), 3);
    once(ctx).await?;
    query(ctx).await?;
    query_sync(ctx)?;
    mapper(ctx)?;
    waterfall(ctx).await?;
    short_circuit(ctx).await?;
    routing(ctx).await?;
    filter(ctx).await?;
    checks(ctx)?;
    cleanup(ctx).await?;
    acquire(ctx).await?;
    resource_group(ctx).await?;
    task(ctx).await?;
    cancellation(ctx)?;
    ownership(ctx).await?;
    config(ctx)?;
    validation()?;
    exporter(ctx)?;
    logger(ctx);
    observe(ctx)?;
    property(ctx)?;
    children(ctx).await?;
    #[cfg(feature = "timer")]
    timer(ctx).await?;
    #[cfg(feature = "environment")]
    environment()?;
    Ok(())
}

struct GuidePlugin;
// guide:start plugin
impl Plugin for GuidePlugin {
    type Config = usize;
    type Input = usize;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "agent-tools-guide"
    }
    fn prepare(&self, max_tool_calls: usize) -> Result<usize, Infallible> {
        Ok(max_tool_calls)
    }
    fn inject(&self, _: &usize) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &usize) -> Result<(), io::Error> {
        run_guide(&ctx).await.map_err(io::Error::other)
    }
}
// guide:end plugin

#[tokio::main(flavor = "current_thread")]
async fn main() -> GuideResult {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let owner = root.spawn(PreparedPlugin::prepare(GuidePlugin, 4)?).await?;
    let state = owner.settle().await?;
    assert_eq!(
        state.state,
        cordis_rs::FiberState::Active,
        "{:?}",
        state.failure
    );
    let consumer = root
        .spawn(PreparedPlugin::prepare(ToolConsumer, ())?)
        .await?;
    assert_eq!(
        consumer.settle().await?.state,
        cordis_rs::FiberState::Active
    );
    assert!(consumer.dispose().await?.cleanup_failures.is_empty());
    let report = owner.dispose().await?;
    assert!(
        report.cleanup_failures.is_empty(),
        "{:?}",
        report.cleanup_failures
    );
    #[cfg(feature = "loader")]
    context_loader(&runtime.context()).await?;
    println!("Plugin author guide: all examples passed");
    Ok(())
}
