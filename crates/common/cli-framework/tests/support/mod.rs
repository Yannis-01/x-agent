#![allow(dead_code)]
//! Shared Cordis fixtures.

use std::{io, sync::Arc};

use cli_framework::{InvocationParser, OutputFormat, ParseError, ParsedInvocation};
use cmdline_contracts::{
    ArgumentError, CommandFuture, CommandGroupBackend, CommandGroupService, CommandIntent,
    CommandRegistry, CommandResult, CommandSpec,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, ResourceGroup, ServiceRef};

pub fn inspect() -> CommandSpec {
    CommandSpec::subcommand("test.inspect", &["inspect", "show"], "Show an item")
        .with_parent_alias("look")
        .with_positional("item", "Item to inspect", true)
}

pub fn root_help() -> CommandSpec {
    CommandSpec::flag("test.help", &["--help", "-h"], "Show help").as_help()
}

pub async fn registry(root: &Context) -> ServiceRef<CommandRegistry> {
    root.plugin(RegistryPlugin, ()).await.unwrap();
    root.get::<CommandRegistry>().unwrap()
}

pub fn parse(root: &Context, args: &[&str]) -> Result<ParsedInvocation, ParseError> {
    let registry = root.get::<CommandRegistry>().unwrap();
    let specs = registry.call(|api, _| api.list()).unwrap();
    let args = args.iter().map(Into::into).collect::<Vec<_>>();
    InvocationParser::parse(&args, &specs, OutputFormat::Text)
}

struct RegistryPlugin;

impl Plugin for RegistryPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = io::Error;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test-cli-registry"
    }

    fn prepare(&self, _: ()) -> io::Result<()> {
        Ok(())
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        ctx.provide(Arc::new(CommandRegistry::default()))
            .map(|_| ())
            .map_err(io::Error::other)
    }
}

pub struct GroupPlugin;

impl Plugin for GroupPlugin {
    type Config = Vec<CommandSpec>;
    type Input = Vec<CommandSpec>;
    type PrepareError = io::Error;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test-cli-group"
    }

    fn prepare(&self, config: Self::Config) -> io::Result<Self::Input> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<CommandRegistry>()
    }

    async fn apply(&self, ctx: PluginRunContext, specs: &Self::Input) -> io::Result<()> {
        register(&ctx, specs.clone(), Echo)
    }
}

pub fn register(
    ctx: &PluginRunContext,
    specs: Vec<CommandSpec>,
    backend: impl CommandGroupBackend,
) -> io::Result<()> {
    register_with_scope(ctx, specs, backend).map(|_| ())
}

pub fn register_with_scope(
    ctx: &PluginRunContext,
    specs: Vec<CommandSpec>,
    backend: impl CommandGroupBackend,
) -> io::Result<ResourceGroup> {
    let realm = ctx.context().new_realm::<CommandGroupService>();
    ctx.with_realm::<CommandGroupService>(realm)
        .map_err(io::Error::other)?
        .provide(Arc::new(CommandGroupService::new(backend)))
        .map_err(io::Error::other)?;
    let scope = ctx
        .new_resource_group("commands")
        .map_err(io::Error::other)?;
    ctx.get::<CommandRegistry>()
        .map_err(io::Error::other)?
        .call(|registry, _| registry.register_group(&scope, specs, realm))
        .map_err(io::Error::other)?
        .map_err(io::Error::other)?;
    Ok(scope)
}

pub struct Echo;

impl CommandGroupBackend for Echo {
    fn validate(&self, _: &CommandIntent) -> Result<(), ArgumentError> {
        Ok(())
    }

    fn execute<'a>(&'a self, _: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            if intent.id == "test.object" {
                return Ok(CommandResult::new(
                    serde_json::json!({"version": "1.2.3", "product": "CodeAgent"}),
                    "object",
                ));
            }
            if intent.id == "test.array" {
                return Ok(CommandResult::new(serde_json::json!([1, 2]), "array"));
            }
            let item = intent.positionals.get("item").cloned().unwrap_or_default();
            Ok(CommandResult::new(serde_json::json!({"item": item}), item))
        })
    }
}

#[derive(Clone, Copy)]
pub enum Failure {
    Write,
    Flush,
}

#[derive(Default)]
struct BufferState {
    bytes: Vec<u8>,
    failure: Option<Failure>,
    flushed: bool,
}

#[derive(Clone, Default)]
pub struct Buffer(Arc<std::sync::Mutex<BufferState>>);

impl Buffer {
    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().bytes.clone()).unwrap()
    }
    pub fn fail(&self, mode: Failure) {
        self.0.lock().unwrap().failure = Some(mode);
    }
    pub fn flushed(&self) -> bool {
        self.0.lock().unwrap().flushed
    }
}

impl io::Write for Buffer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut state = self.0.lock().unwrap();
        if matches!(state.failure, Some(Failure::Write)) {
            return Err(io::Error::other("fixture write failure"));
        }
        state.bytes.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        let mut state = self.0.lock().unwrap();
        if matches!(state.failure, Some(Failure::Flush)) {
            return Err(io::Error::other("fixture flush failure"));
        }
        state.flushed = true;
        Ok(())
    }
}

pub struct Fixture {
    _runtime: cordis_plugin_sdk::Runtime,
    pub root: Context,
    pub ready: cmdline_contracts::ReadyController,
    pub exit: tokio::sync::oneshot::Receiver<u8>,
    pub stdout: Buffer,
    pub stderr: Buffer,
    handles: Vec<cordis_plugin_sdk::FiberHandle>,
}

impl Fixture {
    pub async fn on<E: cordis_plugin_sdk::Event>(
        &mut self,
        listener: cordis_plugin_sdk::Listener<E>,
    ) {
        let hook = cordis_plugin_sdk::sdk::FunctionPlugin::new(
            E::NAME,
            move |ctx: PluginRunContext, _: Arc<()>| {
                let result = ctx
                    .on(listener.clone())
                    .map(|_| ())
                    .map_err(io::Error::other);
                async { result }
            },
        );
        self.handles.push(self.root.plugin(hook, ()).await.unwrap());
    }
    pub async fn new(args: &[&str]) -> Self {
        let runtime = cordis_plugin_sdk::Runtime::new(tokio::runtime::Handle::current());
        let root = runtime.context();
        let (exit_request, exit) = cmdline_contracts::AppExit::channel();
        let (ready, view) = cmdline_contracts::ReadyController::channel();
        let config = cmdline_host::CmdlineHostConfig::new(
            args.iter().map(Into::into).collect(),
            exit_request,
            view,
        );
        let host = root
            .plugin(cmdline_host::CmdlineHostPlugin, config)
            .await
            .unwrap();
        Self {
            _runtime: runtime,
            root,
            ready,
            exit,
            stdout: Buffer::default(),
            stderr: Buffer::default(),
            handles: vec![host],
        }
    }
    pub fn output(&self) -> cli_framework::Output {
        cli_framework::Output::new(self.stdout.clone(), self.stderr.clone())
    }
    pub async fn start(&mut self) {
        self.start_with_before_execute_exemptions(&[]).await;
    }
    pub async fn start_with_before_execute_exemptions(&mut self, ids: &'static [&'static str]) {
        let cli = self
            .root
            .plugin(
                cli_framework::CliPlugin,
                cli_framework::CliConfig::new(self.output()).with_before_execute_exemptions(ids),
            )
            .await
            .unwrap();
        self.handles.push(cli);
        let specs = vec![
            inspect(),
            root_help(),
            CommandSpec::flag("test.version", &["--version", "-V"], "Show version").as_version(),
            CommandSpec::flag("test.object", &["--object"], "Return object"),
            CommandSpec::flag("test.array", &["--array"], "Return array"),
        ];
        self.handles
            .push(self.root.plugin(GroupPlugin, specs).await.unwrap());
        assert!(self.ready.commit());
    }
    pub async fn exit_code(&mut self) -> u8 {
        tokio::time::timeout(std::time::Duration::from_secs(5), &mut self.exit)
            .await
            .unwrap()
            .unwrap()
    }
    pub async fn stop(&mut self) {
        self.ready.close();
        while let Some(handle) = self.handles.pop() {
            handle.dispose().await.unwrap();
        }
    }
}
