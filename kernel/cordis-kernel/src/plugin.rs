use crate::{ApplyContext, InjectSpec, lifecycle::FiberId, panic_boundary};
use futures_util::future::BoxFuture;
use std::{any::Any, error::Error, future::Future, marker::PhantomData, sync::Arc};

pub(crate) type BoxError = Box<dyn Error + Send + Sync + 'static>;
type ErasedInput = Arc<dyn Any + Send + Sync>;

/// 插件准备过程在同步环境执行，运行代次的资源由 ApplyContext 管理。
pub trait Plugin: Send + Sync + 'static {
    type Config: Send + Sync + 'static;
    type Input: Send + Sync + 'static;
    type PrepareError: Error + Send + Sync + 'static;
    type ApplyError: Error + Send + Sync + 'static;

    fn name(&self) -> &str;
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError>;
    fn inject(&self, input: &Self::Input) -> InjectSpec;
    fn apply(
        &self,
        ctx: ApplyContext,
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
    fn apply<'a>(
        &'a self,
        ctx: ApplyContext,
        input: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, Result<(), BoxError>>;
}

impl<P: Plugin> ErasedPlugin for P {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn apply<'a>(
        &'a self,
        ctx: ApplyContext,
        input: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        let input = input
            .downcast_ref::<P::Input>()
            .expect("准备值始终与插件类型同时封装");
        Box::pin(async move {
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
    dependencies: InjectSpec,
    name: Arc<str>,
}

impl PluginPayload {
    pub(crate) fn name(&self) -> &Arc<str> {
        &self.name
    }

    pub(crate) fn dependencies(&self) -> &InjectSpec {
        &self.dependencies
    }

    pub(crate) fn apply(&self, ctx: ApplyContext) -> BoxFuture<'_, Result<(), BoxError>> {
        self.plugin.apply(ctx, self.input.as_ref())
    }

    pub(crate) fn prepare_change<P: Plugin>(
        &self,
        fiber_id: FiberId,
        config_revision: u64,
        config: P::Config,
    ) -> Result<PreparedChange<P>, PrepareUpdateError<P>> {
        let plugin = self
            .plugin
            .as_any()
            .downcast_ref::<P>()
            .ok_or(UpdatePreparationError::WrongPluginType)?;
        let (input, dependencies) =
            prepare_input(plugin, config).map_err(UpdatePreparationError::Preparation)?;
        Ok(PreparedChange {
            fiber_id,
            config_revision,
            payload: Self {
                plugin: self.plugin.clone(),
                input: Arc::new(input),
                dependencies,
                name: self.name.clone(),
            },
            marker: PhantomData,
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
    pub fn prepare(plugin: P, config: P::Config) -> Result<Self, PrepareError<P>> {
        let name: Arc<str> = panic_boundary::run(|| Arc::from(plugin.name()))
            .map_err(|_| PreparationError::Panicked)?;
        if name.trim().is_empty() {
            return Err(PreparationError::InvalidName);
        }
        let (input, dependencies) = prepare_input(&plugin, config)?;
        Ok(Self {
            payload: PluginPayload {
                plugin: Arc::new(plugin),
                input: Arc::new(input),
                dependencies,
                name,
            },
            marker: PhantomData,
        })
    }

    pub fn name(&self) -> &str {
        &self.payload.name
    }

    pub fn dependencies(&self) -> &InjectSpec {
        self.payload.dependencies()
    }
}

/// 同 Fiber 更新携带准备时的配置修订。代次变化不使配置候选失效。
pub struct PreparedChange<P: Plugin> {
    pub(crate) fiber_id: FiberId,
    pub(crate) config_revision: u64,
    pub(crate) payload: PluginPayload,
    marker: PhantomData<fn() -> P>,
}
