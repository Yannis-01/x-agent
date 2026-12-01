use crate::{InjectSpec, PluginRunContext, lifecycle::FiberId, panic_boundary};
use futures_util::future::BoxFuture;
use std::{
    any::{Any, TypeId},
    error::Error,
    future::Future,
    marker::PhantomData,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

static NEXT_PLUGIN_IDENTITY: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PluginIdentity {
    family: TypeId,
    instance: u64,
}

impl PluginIdentity {
    pub fn of<P: ?Sized + 'static>() -> Self {
        Self {
            family: TypeId::of::<P>(),
            instance: 0,
        }
    }

    pub fn unique<P: ?Sized + 'static>() -> Self {
        Self {
            family: TypeId::of::<P>(),
            instance: NEXT_PLUGIN_IDENTITY
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
                .expect("plugin identity exhausted"),
        }
    }
}

pub(crate) type BoxError = Box<dyn Error + Send + Sync + 'static>;
type ErasedInput = Arc<dyn Any + Send + Sync>;

/// 插件准备过程在同步环境执行，运行代次的资源由 PluginRunContext 管理。
pub trait Plugin: Send + Sync + 'static {
    type Config;
    type Input: Send + Sync + 'static;
    type PrepareError: Error + Send + Sync + 'static;
    type ApplyError: Error + Send + Sync + 'static;

    fn name(&self) -> &str;
    fn identity(&self) -> PluginIdentity {
        PluginIdentity::of::<Self>()
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError>;
    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    /// Optional raw configuration resolution, projection and schema metadata.
    /// Ordinary installation through `ctx.plugin` retains this declaration.
    fn config_protocol(&self) -> Option<ConfigProtocol<Self>>
    where
        Self: Sized,
    {
        None
    }
    fn apply(
        &self,
        ctx: PluginRunContext,
        input: &Self::Input,
    ) -> impl Future<Output = Result<(), Self::ApplyError>> + Send;
}

#[derive(Debug, thiserror::Error)]
pub enum PreparationError<E: Error + Send + Sync + 'static> {
    #[error("插件名称不能为空")]
    InvalidName,
    #[error("插件服务依赖的名称为空或同名依赖使用了不同的类型")]
    InvalidDependencies,
    #[error("插件配置准备失败")]
    Configuration(#[source] E),
    #[error("插件准备过程发生 panic")]
    Panicked,
}

pub type PrepareError<P> = PreparationError<<P as Plugin>::PrepareError>;

#[derive(Debug, thiserror::Error)]
pub enum UpdatePreparationError<E: Error + Send + Sync + 'static> {
    #[error("该 Fiber 已开始终止")]
    Closing,
    #[error("候选配置的插件类型与 Fiber 不匹配")]
    WrongPluginType,
    #[error("候选配置准备失败")]
    Preparation(#[source] PreparationError<E>),
}

pub type PrepareUpdateError<P> = UpdatePreparationError<<P as Plugin>::PrepareError>;

trait ErasedPlugin: Send + Sync {
    fn as_any(&self) -> &dyn Any;
    fn dependencies(&self, input: &(dyn Any + Send + Sync)) -> InjectSpec;
    fn apply<'a>(
        &'a self,
        ctx: PluginRunContext,
        input: &'a (dyn Any + Send + Sync),
        live_events: bool,
    ) -> BoxFuture<'a, Result<(), BoxError>>;
}

impl<P: Plugin> ErasedPlugin for P {
    fn dependencies(&self, input: &(dyn Any + Send + Sync)) -> InjectSpec {
        self.inject(
            input
                .downcast_ref::<P::Input>()
                .expect("checked configuration input"),
        )
    }
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn apply<'a>(
        &'a self,
        ctx: PluginRunContext,
        input: &'a (dyn Any + Send + Sync),
        live_events: bool,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        let input = input
            .downcast_ref::<P::Input>()
            .expect("准备值始终与插件类型同时封装");
        Box::pin(async move {
            if live_events {
                ctx.publish_events()?;
            }
            Plugin::apply(self, ctx, input)
                .await
                .map_err(BoxError::from)
        })
    }
}

#[derive(Clone)]
pub(crate) struct PluginPayload {
    plugin: Arc<dyn ErasedPlugin>,
    input: ErasedInput,
    base_input: ErasedInput,
    input_name: &'static str,
    codec: Option<Arc<ConfigCodec>>,
    pub(crate) live_events: bool,
    pub(crate) config_metadata: Option<crate::ConfigValue>,
    dependencies: InjectSpec,
    name: Arc<str>,
    identity: PluginIdentity,
}

type ResolveConfig =
    dyn Fn(&dyn Any, crate::ConfigValue) -> Result<ErasedInput, crate::ConfigError> + Send + Sync;
type InspectConfig =
    dyn Fn(ErasedInput) -> Result<crate::ConfigValue, crate::ConfigError> + Send + Sync;
struct ConfigCodec {
    resolve: Box<ResolveConfig>,
    inspect: Box<InspectConfig>,
}

/// Configuration capabilities declared by a plugin, independent of installation.
pub struct ConfigProtocol<P: Plugin> {
    codec: Arc<ConfigCodec>,
    metadata: Option<crate::ConfigValue>,
    marker: PhantomData<fn() -> P>,
}
impl<P: Plugin> ConfigProtocol<P> {
    pub fn new<R, I>(resolve: R, inspect: I) -> Self
    where
        R: Fn(&P, crate::ConfigValue) -> Result<P::Input, crate::ConfigError>
            + Send
            + Sync
            + 'static,
        I: Fn(Arc<P::Input>) -> Result<crate::ConfigValue, crate::ConfigError>
            + Send
            + Sync
            + 'static,
    {
        Self {
            codec: Arc::new(ConfigCodec {
                resolve: Box::new(move |plugin, raw| {
                    resolve(
                        plugin
                            .downcast_ref::<P>()
                            .expect("configuration protocol plugin"),
                        raw,
                    )
                    .map(|input| Arc::new(input) as ErasedInput)
                }),
                inspect: Box::new(move |input| {
                    inspect(
                        input
                            .downcast::<P::Input>()
                            .expect("configuration protocol input"),
                    )
                }),
            }),
            metadata: None,
            marker: PhantomData,
        }
    }
    pub fn with_metadata(mut self, metadata: crate::ConfigValue) -> Self {
        self.metadata = Some(metadata);
        self
    }
}

impl PluginPayload {
    pub(crate) fn inspect_value(
        &self,
        input: ErasedInput,
    ) -> Result<crate::ConfigValue, crate::ConfigError> {
        if input.as_ref().type_id() != self.base_input.as_ref().type_id() {
            return Err(crate::ConfigError::WrongInput {
                expected: self.input_name,
                actual: "different erased input",
            });
        }
        let expected = input.clone();
        let value = match &self.codec {
            Some(codec) => panic_boundary::run(|| (codec.inspect)(input))
                .map_err(|_| crate::ConfigError::Panicked)??,
            None => crate::ConfigValue::erased(input, self.input_name),
        };
        if !Arc::ptr_eq(&value.value, &expected) {
            return Err(crate::ConfigError::InvalidProjection);
        }
        Ok(value)
    }
    pub(crate) fn current_value(&self) -> Result<crate::ConfigValue, crate::ConfigError> {
        self.inspect_value(self.input.clone())
    }
    pub(crate) fn base_value(&self) -> Result<crate::ConfigValue, crate::ConfigError> {
        self.inspect_value(self.base_input.clone())
    }
    pub(crate) fn resolve_raw(
        &self,
        raw: crate::ConfigValue,
    ) -> Result<crate::ConfigValue, crate::ConfigError> {
        let codec = self.codec.as_ref().ok_or(crate::ConfigError::Unsupported)?;
        let input = panic_boundary::run(|| (codec.resolve)(self.plugin.as_any(), raw))
            .map_err(|_| crate::ConfigError::Panicked)??;
        self.inspect_value(input)
    }
    pub(crate) fn with_value(
        &self,
        value: &crate::ConfigValue,
    ) -> Result<Self, crate::ConfigError> {
        if Arc::ptr_eq(&self.input, &value.value) {
            return Ok(self.clone());
        }
        if value.value.as_ref().type_id() != self.base_input.as_ref().type_id() {
            return Err(crate::ConfigError::WrongInput {
                expected: self.input_name,
                actual: value.rust_type(),
            });
        }
        let dependencies = panic_boundary::run(|| self.plugin.dependencies(value.value.as_ref()))
            .map_err(|_| crate::ConfigError::Panicked)?;
        if !dependencies.valid() {
            return Err(crate::ConfigError::Message(
                "invalid dependencies after configuration resolution".into(),
            ));
        }
        let mut payload = self.clone();
        payload.input = value.value.clone();
        payload.dependencies = dependencies;
        Ok(payload)
    }
    pub(crate) fn input<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.input.clone().downcast().ok()
    }
    pub(crate) fn erased_input(&self) -> ErasedInput {
        self.input.clone()
    }
    pub(crate) fn plugin_type(&self) -> TypeId {
        self.plugin.as_any().type_id()
    }
    pub(crate) fn identity(&self) -> PluginIdentity {
        self.identity
    }
    pub(crate) fn is<P: Plugin>(&self) -> bool {
        self.plugin.as_any().is::<P>()
    }
    pub(crate) fn name(&self) -> &Arc<str> {
        &self.name
    }

    pub(crate) fn dependencies(&self) -> &InjectSpec {
        &self.dependencies
    }

    pub(crate) fn apply(&self, ctx: PluginRunContext) -> BoxFuture<'_, Result<(), BoxError>> {
        self.plugin
            .apply(ctx, self.input.as_ref(), self.live_events)
    }

    pub(crate) fn prepare_change<P: Plugin>(
        &self,
        fiber_id: FiberId,
        config_revision: u64,
        config: P::Config,
    ) -> Result<PreparedChange<P>, PrepareUpdateError<P>> {
        Ok(PreparedChange {
            fiber_id,
            config_revision,
            payload: self.prepare_config::<P>(config)?,
            marker: PhantomData,
        })
    }

    pub(crate) fn prepare_config<P: Plugin>(
        &self,
        config: P::Config,
    ) -> Result<Self, PrepareUpdateError<P>> {
        let plugin = self
            .plugin
            .as_any()
            .downcast_ref::<P>()
            .ok_or(UpdatePreparationError::WrongPluginType)?;
        let (input, dependencies) =
            prepare_input(plugin, config).map_err(UpdatePreparationError::Preparation)?;
        let input: ErasedInput = Arc::new(input);
        Ok(Self {
            plugin: self.plugin.clone(),
            input: input.clone(),
            base_input: input,
            input_name: self.input_name,
            codec: self.codec.clone(),
            live_events: self.live_events,
            config_metadata: self.config_metadata.clone(),
            dependencies,
            name: self.name.clone(),
            identity: self.identity,
        })
    }
}

fn prepare_input<P: Plugin>(
    plugin: &P,
    config: P::Config,
) -> Result<(P::Input, InjectSpec), PrepareError<P>> {
    panic_boundary::run(|| {
        let input = plugin
            .prepare(config)
            .map_err(PreparationError::Configuration)?;
        let dependencies = plugin.inject(&input);
        if !dependencies.valid() {
            return Err(PreparationError::InvalidDependencies);
        }
        Ok((input, dependencies))
    })
    .map_err(|_| PreparationError::Panicked)?
}

/// 准备值按值消费，挂载后不暴露其内部输入。
pub struct PreparedPlugin<P: Plugin> {
    pub(crate) payload: PluginPayload,
    marker: PhantomData<fn() -> P>,
}

impl<P: Plugin> PreparedPlugin<P> {
    #[cfg(feature = "loader")]
    pub(crate) fn from_payload(payload: PluginPayload) -> Self {
        assert!(
            payload.is::<P>(),
            "prepared payload retains its plugin type"
        );
        Self {
            payload,
            marker: PhantomData,
        }
    }

    pub fn prepare(plugin: P, config: P::Config) -> Result<Self, PrepareError<P>> {
        let identity =
            panic_boundary::run(|| plugin.identity()).map_err(|_| PreparationError::Panicked)?;
        let name: Arc<str> = panic_boundary::run(|| Arc::from(plugin.name()))
            .map_err(|_| PreparationError::Panicked)?;
        if name.trim().is_empty() {
            return Err(PreparationError::InvalidName);
        }
        let (input, dependencies) = prepare_input(&plugin, config)?;
        let protocol = panic_boundary::run(|| plugin.config_protocol())
            .map_err(|_| PreparationError::Panicked)?;
        let input: ErasedInput = Arc::new(input);
        Ok(Self {
            payload: PluginPayload {
                plugin: Arc::new(plugin),
                input: input.clone(),
                base_input: input,
                input_name: std::any::type_name::<P::Input>(),
                codec: protocol.as_ref().map(|protocol| protocol.codec.clone()),
                live_events: false,
                config_metadata: protocol.and_then(|protocol| protocol.metadata),
                dependencies,
                name,
                identity,
            },
            marker: PhantomData,
        })
    }

    pub fn name(&self) -> &str {
        &self.payload.name
    }

    /// Attach an author-supplied schema/definition without Rust type reflection.
    pub fn with_config_metadata(mut self, metadata: crate::ConfigValue) -> Self {
        self.payload.config_metadata = Some(metadata);
        self
    }
    /// Opt into erased raw resolution and a public projection without requiring
    /// Config: Clone/Send or Input: Serialize on ordinary Plugin implementations.
    /// The inspector must wrap the supplied Arc, preserving its identity.
    pub fn with_config_protocol<R, I>(mut self, resolve: R, inspect: I) -> Self
    where
        R: Fn(&P, crate::ConfigValue) -> Result<P::Input, crate::ConfigError>
            + Send
            + Sync
            + 'static,
        I: Fn(Arc<P::Input>) -> Result<crate::ConfigValue, crate::ConfigError>
            + Send
            + Sync
            + 'static,
    {
        self.payload.codec = Some(ConfigProtocol::<P>::new(resolve, inspect).codec);
        self
    }

    pub fn dependencies(&self) -> &InjectSpec {
        self.payload.dependencies()
    }

    pub fn identity(&self) -> PluginIdentity {
        self.payload.identity
    }
}

/// 同 Fiber 更新携带准备时的配置修订。代次变化不使配置候选失效。
pub struct PreparedChange<P: Plugin> {
    pub(crate) fiber_id: FiberId,
    pub(crate) config_revision: u64,
    pub(crate) payload: PluginPayload,
    marker: PhantomData<fn() -> P>,
}
