//! Executable source for the plugin-author guide. Region markers feed HTML.
use cordis_rs::{
    Event, EventRouting, InjectSpec, InterceptedService, Listener, ListenerOptions,
    LogExporterOptions, ObservationFilter, ObservationTopic, Plugin, PluginRunContext, Runtime,
    Service, UpdateDecision, sdk::FunctionPlugin,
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
    const NAME: &'static str = "agent/tool-finished"; // 工具完成通知的事件名
    type Args = String; // 工具名称
    type Output = (); // 通知不需要返回业务结果
}

struct FindTool;
impl Event for FindTool {
    const NAME: &'static str = "agent/find-tool"; // 询问哪个提供方能处理工具
    type Args = String;
    type Output = String;
}
struct BuildPrompt;
impl Event for BuildPrompt {
    const NAME: &'static str = "agent/build-prompt"; // 让多个监听共同处理提示词
    type Args = String;
    type Output = String;
}
// guide:end event-type

// guide:start service-type
struct Tools;
impl Service for Tools {
    const NAME: &'static str = "guide.tools"; // 服务在运行时的名称
}
impl Tools {
    fn run(&self, name: &str) -> String {
        format!("{name}: completed") // 业务方法，由服务调用方使用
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
    let logger = ctx.logger(); // 日志归属于当前插件
    logger.info("turn started");
    let run = ctx.extend(SessionId("session-a".into())); // 派生携带会话信息的 ctx
    assert_eq!(run.extension::<SessionId>().unwrap().0, "session-a"); // 从派生 ctx 取回会话信息
    // guide:end context
    Ok(())
}

fn listen(ctx: &PluginRunContext) -> GuideResult<Arc<AtomicUsize>> {
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    // guide:start listen
    ctx.on::<ToolFinished>(Listener::sync(move |_, tool| {
        println!("tool finished: {tool}");
        observed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }))?; // 登记监听，插件退出时自动移除
    // guide:end listen
    Ok(count)
}

fn internal_status(ctx: &PluginRunContext) -> GuideResult {
    // guide:start internal-status
    ctx.on::<cordis_rs::InternalStatus>(
        Listener::sync(|_, change: cordis_rs::StatusChange| {
            println!(
                "{}: {:?} -> {:?}",
                change.current.plugin_name, change.previous, change.current.state
            );
            Ok(())
        })
        .options(ListenerOptions::global()), // 接收全局插件状态变化
    )?;
    // guide:end internal-status
    Ok(())
}

fn internal_service(ctx: &PluginRunContext) -> GuideResult {
    // guide:start internal-service
    ctx.on::<cordis_rs::InternalService>(
        Listener::sync(|_, change: cordis_rs::ServiceChange| {
            println!(
                "{}: visible={}, available={}",
                change.name, change.visible, change.available
            );
            let _snapshot = change.value::<Tools>(); // 数据快照；调用服务仍使用 ServiceRef。
            Ok(())
        })
        .options(ListenerOptions::global()), // 观察全局服务目录变化
    )?;
    // guide:end internal-service
    Ok(())
}

fn traceable(ctx: &PluginRunContext) -> GuideResult {
    // guide:start traceable
    let object = cordis_rs::Traceable::new(Arc::new(Tools), ctx.context().clone()); // 记录对象所属的上下文
    let caller = ctx.extend(SessionId("session-b".into()));
    let view = cordis_rs::get_traceable(caller.context(), &object); // 这次调用使用 caller 的上下文
    let result = view.call(|tools, trace| {
        let session = trace.caller().extension::<SessionId>().unwrap(); // 业务方法读取调用方会话
        tools.run(&session.0)
    })?;
    assert_eq!(result, "session-b: completed");
    // guide:end traceable
    Ok(())
}

#[cfg(feature = "loader")]
async fn context_loader(root: &cordis_rs::Context) -> GuideResult {
    use cordis_rs::loader::LiveLoader;
    let manager = root
        .plugin(
            FunctionPlugin::new(
                "guide-loader",
                |ctx: PluginRunContext, _: Arc<()>| async move {
                    // The manager owns cleanup; other plugins consume this same controller.
                    ctx.provide(Arc::new(LiveLoader::owned(&ctx)?))?;
                    Ok::<_, cordis_rs::ResourceError>(())
                },
            ),
            (),
        )
        .await?;
    // guide:start context-loader
    let consumer = FunctionPlugin::new(
        "inventory",
        |ctx: PluginRunContext, _: Arc<()>| async move {
            let loader = ctx.loader().map_err(io::Error::other)?; // 读取宿主发布的加载控制器
            let entries = loader.settle().await.map_err(io::Error::other)?; // 等此前已接收的操作处理完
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
    .inject(InjectSpec::none().require::<LiveLoader>()); // Loader 服务就绪后才启动此插件
    // guide:end context-loader
    let consumer = root.plugin(consumer, ()).await?;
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
    ctx.parallel::<ToolFinished>("grep".into()).await?; // 并发通知，并等待所选监听完成
    // guide:end emit
    Ok(())
}

fn emit_now(ctx: &PluginRunContext) -> GuideResult {
    // guide:start emit-now
    ctx.emit::<ToolFinished>("read_file".into())?; // 立即分发，不等待异步监听完成
    // guide:end emit-now
    Ok(())
}

async fn emit_parallel(ctx: &PluginRunContext) -> GuideResult {
    // guide:start emit-parallel
    ctx.parallel::<ToolFinished>("write_file".into()).await?; // 等待本次通知的全部监听完成
    // guide:end emit-parallel
    Ok(())
}

async fn once(ctx: &PluginRunContext) -> GuideResult {
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    // guide:start once
    ctx.once::<ToolFinished>(
        // 只处理第一次匹配的通知
        Listener::sync(move |_, _| {
            observed.fetch_add(1, Ordering::SeqCst);
            println!("first tool finished in this run");
            Ok(())
        })
        .options(ListenerOptions::default().prepend()), // 放到已有普通监听之前
    )?;
    // guide:end once
    emit(ctx).await?;
    emit(ctx).await?;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    Ok(())
}

async fn query(ctx: &PluginRunContext) -> GuideResult {
    // guide:start query
    ctx.on::<FindTool>(Listener::responder_sync(|_, name| {
        Ok((name == "grep").then(|| "builtin/grep".into())) // 能处理时返回答案，否则返回 None
    }))?;
    let provider = ctx.serial::<FindTool>("grep".into()).await?; // 依次询问，命中后停止
    assert_eq!(provider.as_deref(), Some("builtin/grep"));
    // guide:end query
    assert_eq!(ctx.serial::<FindTool>("missing".into()).await?, None);
    Ok(())
}

fn query_sync(ctx: &PluginRunContext) -> GuideResult {
    // guide:start query-sync
    let provider = ctx
        .bail::<FindTool>("grep".into())? // 以同步方式询问提供方
        .into_value() // 检查这次询问是否已同步完成
        .expect("this event registers synchronous listeners only");
    assert_eq!(provider.as_deref(), Some("builtin/grep"));
    // guide:end query-sync
    Ok(())
}

fn mapper(ctx: &PluginRunContext) -> GuideResult {
    // guide:start mapper
    ctx.on::<BuildPrompt>(Listener::<BuildPrompt>::mapper(|_, text| async move {
        Ok(text.trim().to_owned()) // 清理输入后交给后续环节
    }))?;
    // guide:end mapper
    Ok(())
}

async fn waterfall(ctx: &PluginRunContext) -> GuideResult {
    // guide:start waterfall
    ctx.on::<BuildPrompt>(Listener::<BuildPrompt>::around(|_, text, next| {
        Box::pin(async move {
            let prompt = next.run(format!("rules\n{text}")).await?; // 加上规则，再等待后续处理
            Ok(format!("{prompt}\ntrace")) // 在下游结果返回后补上追踪信息
        })
    }))?;
    let prompt = ctx
        .waterfall::<BuildPrompt, _, _>(" question ".into(), |text| async move { Ok(text) })
        .await?;
    assert_eq!(prompt, "rules\nquestion\ntrace");
    // guide:end waterfall
    Ok(())
}

async fn short_circuit(ctx: &PluginRunContext) -> GuideResult {
    // guide:start short-circuit
    ctx.on::<BuildPrompt>(
        Listener::<BuildPrompt>::around(|_, text, next| {
            Box::pin(async move {
                if text.contains("secret") {
                    return Ok("blocked".into()); // 直接回答，跳过后续监听和默认函数
                }
                next.run(text).await // 允许时继续向后传递
            })
        })
        .options(ListenerOptions::default().prepend()),
    )?;
    let result = ctx
        .waterfall::<BuildPrompt, _, _>("secret".into(), |text| async move { Ok(text) })
        .await?;
    assert_eq!(result, "blocked");
    // guide:end short-circuit
    Ok(())
}

async fn routing(ctx: &PluginRunContext) -> GuideResult {
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    // guide:start routing
    let session = ctx.with_child_event_scope(); // 为会话建立子事件范围
    session.on::<ToolFinished>(Listener::sync(move |_, _| {
        observed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }))?;
    ctx.with_event_routing(EventRouting::Subtree(session.event_scope().clone())) // 只选中该范围及其后代的监听
        .parallel::<ToolFinished>("grep".into())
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
    let regular = dispatch.filter(|listener| !listener.is_once())?; // 排除只执行一次的监听
    regular.emit()?; // 执行筛选后的通知监听
    // guide:end filter
    // guide:start prepared-dispatch
    // 在提交业务状态前执行发送检查并选定监听。
    let dispatch = ctx.dispatch::<ToolFinished>(
        EventRouting::Broadcast,
        "grep".into(),
        cordis_rs::DispatchMode::Emit,
    )?; // 先检查发送请求并选定监听
    // 此处提交业务状态；之后的通知不能否决已经提交的结果。
    let logger = ctx.logger();
    dispatch.emit_contained(move |failure| {
        logger.warn(format!(
            "listener {} failed: {}",
            failure.registration, failure.error
        ));
    })?; // 捕获监听失败，已提交状态不被通知否决
    // guide:end prepared-dispatch
    Ok(())
}

fn checks(ctx: &PluginRunContext) -> GuideResult {
    // guide:start checks
    ctx.on_dispatch::<ToolFinished, _>(ListenerOptions::default(), |request| {
        let tool = request.args().trim().to_owned();
        Ok(request.with_args(tool)) // 把整理后的参数交给本次分发
    })?;
    ctx.on_listen::<ToolFinished, _>(ListenerOptions::default(), |registration| {
        println!("tool notification listener registered");
        Ok(registration)
    })?; // 在监听真正登记前检查
    // guide:end checks
    Ok(())
}

fn publish(ctx: &PluginRunContext) -> GuideResult {
    // guide:start publish
    ctx.provide(Arc::new(Tools))?; // 插件启动成功后才对依赖方可见
    // guide:end publish
    Ok(())
}

fn service(ctx: &PluginRunContext) -> GuideResult {
    // guide:start service
    let tools = ctx.get::<Tools>()?; // 取得服务引用，后续通过它调用
    let output = tools.call(|catalog, _caller| catalog.run("grep"))?; // 调用期间保留提供方所需资源
    assert_eq!(output, "grep: completed");
    // guide:end service
    Ok(())
}

async fn service_ref(ctx: &PluginRunContext) -> GuideResult {
    // guide:start service-ref
    let tools = ctx.get::<Tools>()?; // 保存引用本身不会阻止提供方退出
    let output = tools.call(|catalog, _caller| catalog.run("grep"))?; // 调用时携带调用方上下文并保护资源
    assert_eq!(output, "grep: completed");
    // guide:end service-ref
    Ok(())
}

async fn service_lease(ctx: &PluginRunContext) -> GuideResult {
    // guide:start service-lease
    let tools = ctx.get::<Tools>()?;
    let output = tools
        .call_async(|lease, _caller| async move { lease.run("read_file") }) // 租约覆盖整个异步操作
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
    let realm = ctx.new_realm::<Tools>(); // 为 Tools 创建独立的服务位置
    let session = ctx.with_realm::<Tools>(realm)?; // 后续发布和查询都使用这个位置
    session.provide(Arc::new(Tools))?; // 在该位置发布独立的 Tools 实例
    let tools = session.get::<Tools>()?;
    assert_eq!(tools.call(|tools, _| tools.run("grep"))?, "grep: completed");
    // guide:end realm
    Ok(())
}

fn intercept(ctx: &PluginRunContext) -> GuideResult {
    // guide:start intercept
    let local = ctx.intercept::<Tools>(500); // 给派生 ctx 设置局部调用参数
    let timeout_ms = local.resolve_intercept::<Tools>(100, [])?; // 按 Tools::merge 合并默认值与局部值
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
    })?; // 插件退出时执行连接清理
    cleanup.dispose().await?; // 也可以提前关闭，动作只执行一次。
    // guide:end defer
    assert!(closed.load(Ordering::SeqCst));
    Ok(())
}

async fn acquire(ctx: &PluginRunContext) -> GuideResult {
    // guide:start acquire
    let resources = ctx.effect(|_| {
        println!("open tool connection");
        Ok::<_, io::Error>(|| async {
            println!("close tool connection");
            Ok::<(), io::Error>(())
        })
    })?; // 获取资源，并把返回的清理交给框架
    resources.close().await?; // 提前关闭，退出时不会重复清理
    // guide:end acquire
    Ok(())
}

async fn control_primitives(ctx: &PluginRunContext) -> GuideResult {
    // guide:start effect-body
    let effect = ctx.effect(|_| {
        Ok::<_, Infallible>(cordis_rs::sdk::Effect::iter((0..2).map(|_| {
            // Acquire each resource here, then yield its disposer.
            || async { Ok::<_, Infallible>(()) }
        })))
    })?;
    effect.ready().await?; // 等待所有资源获取完成
    effect.close().await?; // Reverse order, exactly once.
    // Async iteration uses Effect::stream / try_stream in the same effect.
    // guide:end effect-body

    // guide:start listener-control
    let hook = ctx.on_any_listen(ListenerOptions::global(), |registration| {
        // The same wrapper keeps sync, async, mapper and middleware behavior.
        Ok(registration.wrap(|call| call.run())) // 包装后继续执行原监听
        // To take over: register through registration.owner(), then return
        // registration.takeover(disposer). The default registration is skipped.
    })?;
    ctx.once::<ToolFinished>(Listener::observer_sync(|_, _| Ok(())))?;
    ctx.emit::<ToolFinished>("wrapped notification".into())?;
    hook.dispose().await?; // 停止拦截后续监听登记
    // guide:end listener-control

    // guide:start service-control
    let read = ctx.on::<cordis_rs::InternalGet>(Listener::<cordis_rs::InternalGet>::sync(
        |_, request| request.next().map_err(Into::into), // 继续原来的服务读取
    ))?;
    let write = ctx.on::<cordis_rs::InternalSet>(Listener::<cordis_rs::InternalSet>::sync(
        |_, request| {
            // Return false to veto; next() performs the exact owned publication's set.
            request.next().map_err(Into::into) // 允许本次写入；返回 false 可否决
        },
    ))?;
    read.dispose().await?;
    write.dispose().await?;
    // guide:end service-control
    Ok(())
}

async fn resource_group(ctx: &PluginRunContext) -> GuideResult {
    // guide:start resource-group
    let output = Arc::new(Mutex::new(vec!["tool output".to_owned()]));
    let owned = output.clone();
    let turn = ctx.new_resource_group("turn temporary tools")?; // 收集一次工具操作的临时资源
    turn.defer("release tool output buffer", move || async move {
        owned.lock().unwrap().clear(); // 关闭此组时释放缓冲区
        Ok::<(), io::Error>(())
    })?;
    turn.close().await?; // 只结束这个资源组，插件仍可继续处理下一轮。
    assert!(output.lock().unwrap().is_empty());
    assert!(turn.new_child_group("late child").is_err());
    // guide:end resource-group
    // guide:start stable-effect
    let retained = ctx.effect_named("cached registry entry", |_| {
        Ok::<_, io::Error>(|| async { Ok::<(), io::Error>(()) })
    })?; // 等待依赖期间可保留的自定义资源
    retained.close().await?; // 需要时显式结束这份资源
    // Stable Fiber ownership is chosen internally, including Pending custom effects.
    // guide:end stable-effect
    Ok(())
}

async fn task(ctx: &PluginRunContext) -> GuideResult {
    // guide:start task
    let task = ctx.spawn_task(async { "tool output ready".to_owned() })?; // 启动归当前插件管理的任务
    let output = task.join().await?; // 等待任务结束并读取结果
    assert_eq!(output.as_str(), "tool output ready");
    // guide:end task
    Ok(())
}

fn cancellation(ctx: &PluginRunContext) -> GuideResult {
    // guide:start cancellation
    let cancellation = ctx.cancellation(); // 获取本轮运行的取消信号
    ctx.spawn_task(async move {
        tokio::select! {
            _ = cancellation.cancelled() => {}, // 插件停止时结束等待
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
    let detached = resource.detach()?; // 交出原清理责任，等待新 owner 接管
    let adopted = ctx.adopt_cleanup(detached)?; // 接收方使用自己的 ctx 接管。
    adopted.dispose().await?; // 由接管后的句柄执行清理
    // guide:end ownership
    Ok(())
}

fn config(ctx: &PluginRunContext) -> GuideResult {
    // guide:start config-ref
    let config = ctx.config_ref::<FunctionPlugin<usize>>()?; // 取得当前插件配置的稳定引用
    let _current = config.snapshot()?; // 读取这次操作使用的配置快照
    ctx.on_update_decision(|_| async { Ok::<_, io::Error>(UpdateDecision::Restart) })?; // 接受更新，并选择重新初始化
    // guide:end config-ref
    Ok(())
}

fn validation() -> GuideResult {
    use cordis_rs::sdk::validation::{ConfigSchema, ValidationError, ValidationIssue};
    // guide:start validation
    let schema = ConfigSchema::new(|max_tool_calls: usize| {
        if max_tool_calls == 0 {
            // 加载前拒绝无效的工具调用次数
            Err(ValidationError::new([ValidationIssue::new(
                "max_tool_calls must be positive",
            )]))
        } else {
            Ok(max_tool_calls)
        }
    });
    assert_eq!(schema.validate(4)?, 4); // 有效输入得到准备后的值
    assert!(schema.validate(0).is_err());
    // guide:end validation
    Ok(())
}

fn logger(ctx: &PluginRunContext) {
    // guide:start logger
    let logger = ctx.named_logger("tool.grep"); // 为这类工具日志增加可识别名称
    logger.info("tool started");
    logger.warn("tool output truncated"); // 按警告级别记录可恢复的问题
    // guide:end logger
}

fn exporter(ctx: &PluginRunContext) -> GuideResult {
    // guide:start exporter
    ctx.log_exporter(LogExporterOptions::default(), |record| {
        println!("{record:?}")
    })?; // 接收日志记录，随插件清理
    // guide:end exporter
    Ok(())
}

fn observe(ctx: &PluginRunContext) -> GuideResult {
    // guide:start observe
    ctx.observe(
        ObservationFilter::Topic(ObservationTopic::Fiber), // 只订阅插件运行状态相关记录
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
    ctx.accessor::<ToolBudget>(Accessor::readonly(|_caller| Ok(Arc::new(8))))?; // 登记只读的工具预算计算逻辑
    let remaining = ctx.read_property::<ToolBudget>()?; // 按当前调用上下文读取属性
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
            // 延迟后重试，退出时可清理
            println!("retry model request");
        })?;
    task.join().await?; // 等这次定时操作执行完
    // guide:end timer
    // guide:start interval
    let heartbeat = ctx
        .timer()
        .interval(std::time::Duration::from_millis(10), || async {
            // 定期报告当前轮次仍在运行
            println!("turn still running");
        })?;
    heartbeat.dispose().await?; // 主动停止后续心跳
    // guide:end interval
    Ok(())
}

#[cfg(feature = "environment")]
fn environment() -> GuideResult {
    use cordis_rs::sdk::environment::Environment;
    // guide:start environment
    let environment = Environment::from_pairs([("MODEL_NAME", "code-model")])?; // 显式提供本次可用的环境值
    let model = environment.expand("${MODEL_NAME}")?; // 用已提供的值展开模型名称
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
        InjectSpec::none().require::<Tools>() // 缺少 Tools 时保持等待依赖
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), io::Error> {
        let tools = ctx.get::<Tools>().map_err(io::Error::other)?; // 读取本轮绑定的 Tools 服务
        assert_eq!(
            tools
                .call(|tools, _| tools.run("grep"))
                .map_err(io::Error::other)?,
            "grep: completed"
        );
        Ok(())
    }
    // guide:end inject
}

async fn children(ctx: &PluginRunContext) -> GuideResult {
    // guide:start children
    let child = ctx.plugin(ToolConsumer, ()).await?; // 子插件随当前父插件一起清理
    let _state = child.state(); // 读取状态快照，不等待启动完成
    // guide:end children
    // guide:start fiber
    let _state = child.state(); // 查看这次挂载的当前状态
    let _after_restart = child.restart().await?; // 清理旧一轮，再运行同一实现
    let report = child.dispose().await?; // 等待卸载和清理完成
    assert!(report.cleanup_failures.is_empty()); // 确认资源清理没有失败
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
    control_primitives(ctx).await?;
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

// guide:start plugin
fn guide_plugin() -> FunctionPlugin<usize> {
    FunctionPlugin::new(
        "agent-tools-guide", // 用于日志和状态诊断的插件名
        |ctx: PluginRunContext, _max_tool_calls: Arc<usize>| async move {
            run_guide(&ctx).await.map_err(io::Error::other) // 本次运行的 ctx 与配置
        },
    )
}
// guide:end plugin

#[tokio::main(flavor = "current_thread")]
async fn main() -> GuideResult {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let owner = root.plugin(guide_plugin(), 4).await?;
    let state = owner.settle().await?;
    assert_eq!(
        state.state,
        cordis_rs::FiberState::Active,
        "{:?}",
        state.failure
    );
    let consumer = root.plugin(ToolConsumer, ()).await?;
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
