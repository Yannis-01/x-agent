use cordis_rs::{
    LogExporterOptions, LogValue, Logger, LoggerConfig, LoggerLevel, LoggerService,
    PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

#[tokio::test]
async fn logger_uses_caller_name_intercepts_and_runtime_local_bounded_buffer() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let service = runtime.context().logger_service();
    service.set_buffer_size(2);
    let plugin = FunctionPlugin::new(
        "ModelProvider",
        |ctx: PluginRunContext, _: Arc<()>| async move {
            let logger = ctx.logger();
            assert_eq!(&*logger.name, "model-provider");
            assert_eq!(logger.fiber_id, Some(ctx.fiber().unwrap().id()));
            logger.info("one");
            let parent = ctx.with_intercept::<LoggerService>(LoggerConfig {
                name: Some("session".into()),
                level: Some(LoggerLevel::Debug),
            });
            let child = parent.with_intercept::<LoggerService>(LoggerConfig {
                name: Some("turn".into()),
                level: None,
            });
            child.logger().debug("two");
            child.named_logger("tool").warn("three");
            assert_eq!(&*ctx.logger().name, "model-provider");
            Ok::<_, Infallible>(())
        },
    );
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let buffer = service.buffer();
    assert_eq!(buffer.len(), 2);
    assert_eq!(&*buffer[0].name, "turn");
    assert_eq!(&*buffer[1].name, "tool");
    assert!(buffer[1].sequence > buffer[0].sequence);
    assert!(buffer[1].timestamp_ms > 0);
    assert!(
        Runtime::new(tokio::runtime::Handle::current())
            .context()
            .logger_service()
            .buffer()
            .is_empty()
    );
    service.set_buffer_size(0);
    assert!(service.buffer().is_empty());
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn exporter_thresholds_are_cordis_thresholds_and_plugin_disposal_removes_exporter() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let export = seen.clone();
    let plugin = FunctionPlugin::new("logger", move |ctx: PluginRunContext, _: Arc<()>| {
        let export = export.clone();
        async move {
            let mut options = LogExporterOptions::default();
            options.levels.insert("default".into(), LoggerLevel::Warn);
            options.levels.insert("silent".into(), LoggerLevel::Error);
            ctx.log_exporter(options, move |record| {
                export.lock().unwrap().push(record.level)
            })
            .unwrap();
            Ok::<_, Infallible>(())
        }
    });
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let logger = runtime.context().named_logger("normal");
    logger.error("error");
    logger.info("info");
    logger.warn("warn");
    logger.debug("debug");
    runtime.context().named_logger("silent").info("filtered");
    assert_eq!(
        *seen.lock().unwrap(),
        vec![LoggerLevel::Error, LoggerLevel::Info, LoggerLevel::Warn]
    );
    fiber.dispose().await.unwrap();
    logger.error("after disposal");
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn structured_log_formatting_handles_placeholders_errors_unicode_and_custom_formatters() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let service = runtime.context().logger_service();
    let logger = runtime.context().named_logger("format");
    logger.log(
        LoggerLevel::Info,
        "%% %s %d %f %o %x",
        [
            "hello".into(),
            2.9.into(),
            1.5.into(),
            LogValue::Json("{\"ok\":true}".into()),
            true.into(),
        ],
    );
    let record = service.buffer().pop().unwrap();
    assert_eq!(
        Logger::format(&LogExporterOptions::default(), &record),
        "% hello 2 1.5 {\"ok\":true} %x true"
    );
    logger.error(LogValue::Error("literal %s\n".into()));
    let record = service.buffer().pop().unwrap();
    assert_eq!(
        Logger::format(&LogExporterOptions::default(), &record),
        "literal %s\n"
    );
    logger.info("中文测试");
    let record = service.buffer().pop().unwrap();
    let mut options = LogExporterOptions {
        max_length: 2,
        ..Default::default()
    };
    assert_eq!(Logger::format(&options, &record), "中文...");
    options.max_length = 100;
    options
        .formatters
        .insert('s', Arc::new(|_, _| "custom".into()));
    logger.log(LoggerLevel::Info, "%s", [false.into()]);
    let record = service.buffer().pop().unwrap();
    assert_eq!(Logger::format(&options, &record), "custom");
    assert_eq!(Logger::code("format", 0), None);
    assert_eq!(Logger::color(0, 3, "plain", ""), "plain");
    assert_eq!(
        Logger::color(1, 3, "color", ";1"),
        "\u{1b}[33mcolor\u{1b}[0m"
    );
}

#[tokio::test]
async fn failing_and_reentrant_exporters_do_not_prevent_other_exports() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let service = runtime.context().logger_service();
    let _failure = service.exporter(Default::default(), |_| panic!("export failure"));
    let calls = Arc::new(AtomicUsize::new(0));
    let output = calls.clone();
    let subscription = service.exporter(Default::default(), move |_| {
        output.fetch_add(1, Ordering::SeqCst);
    });
    let logger = runtime.context().logger();
    let once = Arc::new(AtomicBool::new(false));
    let nested = logger.clone();
    let _reentrant = service.exporter(Default::default(), move |_| {
        if !once.swap(true, Ordering::SeqCst) {
            nested.info("nested");
        }
    });
    logger.info("outer");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(service.failed_exports(), 1);
    assert!(subscription.unsubscribe());
    assert!(!subscription.unsubscribe());
}

#[tokio::test]
async fn logger_is_a_builtin_service_with_optional_inject_and_caller_bound_invocation() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    assert!(runtime.context().lookup_service::<LoggerService>().is_ok());
    for require in [false, true] {
        let plugin = FunctionPlugin::new(
            "LoggerOwner",
            |ctx: PluginRunContext, _: Arc<()>| async move {
                assert!(ctx.service_snapshot::<LoggerService>().is_ok());
                let logger = ctx
                    .get::<LoggerService>()
                    .unwrap()
                    .invoke(None)
                    .await
                    .unwrap();
                assert_eq!(&*logger.name, "logger-owner");
                assert_eq!(logger.fiber_id, Some(ctx.fiber().unwrap().id()));
                logger.info("builtin");
                Ok::<_, Infallible>(())
            },
        )
        .inject(if require {
            cordis_rs::InjectSpec::none().require::<LoggerService>()
        } else {
            cordis_rs::InjectSpec::none()
        });
        let fiber = runtime
            .context()
            .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
            .await
            .unwrap();
        assert_eq!(fiber.state().state, cordis_rs::FiberState::Active);
        fiber.dispose().await.unwrap();
    }
    assert_eq!(runtime.context().logger_service().buffer().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retiring_an_exporter_rejects_its_callback_even_from_an_earlier_logger_snapshot() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (send, entered) = tokio::sync::oneshot::channel();
    let send = Mutex::new(Some(send));
    let (release, receive) = std::sync::mpsc::channel();
    let receive = Mutex::new(receive);
    let blocker = root
        .logger_service()
        .exporter(LogExporterOptions::default(), move |_| {
            if let Some(send) = send.lock().unwrap().take() {
                send.send(()).unwrap();
            }
            let _ = receive
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(3));
        });
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let owner = root
        .plugin(
            FunctionPlugin::new(
                "owned-exporter",
                move |ctx: PluginRunContext, _: Arc<()>| {
                    let count = count.clone();
                    ctx.log_exporter(LogExporterOptions::default(), move |_| {
                        count.fetch_add(1, Ordering::SeqCst);
                    })
                    .unwrap();
                    async { Ok::<_, Infallible>(()) }
                },
            ),
            (),
        )
        .await
        .unwrap();
    let logger = root.logger();
    let logging = tokio::task::spawn_blocking(move || logger.info("snapshot"));
    tokio::time::timeout(std::time::Duration::from_secs(2), entered)
        .await
        .unwrap()
        .unwrap();
    let disposed = tokio::time::timeout(std::time::Duration::from_secs(2), owner.dispose()).await;
    release.send(()).unwrap();
    disposed.unwrap().unwrap();
    logging.await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    blocker.unsubscribe();
}
