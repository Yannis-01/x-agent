//! Computed properties composed from public service publication and lease APIs.
use crate::{
    Context, PluginRunContext, ResourceError, Service, ServiceLease, ServiceLookupError,
    ServicePublication,
};
use std::sync::Arc;

pub trait Property: Send + Sync + 'static {
    const NAME: &'static str;
    type Value: Send + Sync + 'static;
}
#[derive(Debug, thiserror::Error)]
pub enum ReflectionError {
    #[error(transparent)]
    Lookup(#[from] ServiceLookupError),
    #[error("property callback panicked")]
    Panicked,
    #[error(transparent)]
    Callback(#[from] crate::CallbackError),
}
type Getter<P> =
    dyn Fn(Context) -> Result<Arc<<P as Property>::Value>, ReflectionError> + Send + Sync;
type Setter<P> =
    dyn Fn(Context, Arc<<P as Property>::Value>) -> Result<bool, ReflectionError> + Send + Sync;
pub struct Accessor<P: Property> {
    get: Arc<Getter<P>>,
    set: Option<Arc<Setter<P>>>,
}
impl<P: Property> Service for Accessor<P> {
    const NAME: &'static str = P::NAME;
    const KIND: crate::ServiceKind = crate::ServiceKind::Accessor;
}
impl<P: Property> Accessor<P> {
    pub fn readonly(
        get: impl Fn(Context) -> Result<Arc<P::Value>, ReflectionError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            get: Arc::new(get),
            set: None,
        }
    }
    pub fn with_setter(
        mut self,
        set: impl Fn(Context, Arc<P::Value>) -> Result<bool, ReflectionError> + Send + Sync + 'static,
    ) -> Self {
        self.set = Some(Arc::new(set));
        self
    }
}

fn resolve<P: Property>(context: &Context) -> Result<ServiceLease<Accessor<P>>, ReflectionError> {
    // Resolve the accessor definition directly. TS invokes its getter/setter
    // before internal/get/set; this implementation lookup is not a service read.
    match context
        .service_publication::<Accessor<P>>()
        .and_then(|publication| ServiceLease::new(&publication))
    {
        Ok(lease) => Ok(lease),
        Err(ServiceLookupError::Undeclared { .. }) => Ok(context.lease_visible::<Accessor<P>>()?),
        Err(error) => Err(error.into()),
    }
}
pub trait PropertyContextExt {
    fn reflect(&self) -> ReflectView;
    fn read_property<P: Property>(&self) -> Result<Arc<P::Value>, ReflectionError>;
    fn write_property<P: Property>(&self, value: Arc<P::Value>) -> Result<bool, ReflectionError>;
}
impl PropertyContextExt for Context {
    fn reflect(&self) -> ReflectView {
        ReflectView {
            context: self.clone(),
        }
    }
    fn read_property<P: Property>(&self) -> Result<Arc<P::Value>, ReflectionError> {
        resolve::<P>(self)?.call(|accessor| {
            crate::panic_boundary::run(|| (accessor.get)(self.clone()))
                .map_err(|_| ReflectionError::Panicked)
        })?
    }
    fn write_property<P: Property>(&self, value: Arc<P::Value>) -> Result<bool, ReflectionError> {
        resolve::<P>(self)?.call(|accessor| {
            crate::panic_boundary::run(|| match &accessor.set {
                Some(set) => set(self.clone(), value),
                None => Ok(false),
            })
            .map_err(|_| ReflectionError::Panicked)
        })?
    }
}
#[derive(Clone)]
pub struct ReflectView {
    context: Context,
}
impl ReflectView {
    /// All published properties selected by this view's service positions.
    /// Enumeration never invokes an accessor or a service availability callback.
    pub fn props(&self) -> Vec<crate::ServiceInfo> {
        self.store(crate::ServiceVisibility::Published)
            .into_iter()
            .filter(|row| row.same_position(&self.context))
            .collect()
    }
    /// Inspect all Realms for ownership/leak and startup diagnostics.
    pub fn store(&self, visibility: crate::ServiceVisibility) -> Vec<crate::ServiceInfo> {
        self.context.service_inventory(visibility)
    }
    pub fn get<S: Service>(
        &self,
        visibility: crate::ServiceVisibility,
    ) -> Result<Option<Arc<S>>, ServiceLookupError> {
        self.context.peek_service::<S>(visibility)
    }
    pub fn get_property<P: Property>(&self) -> Result<Arc<P::Value>, ReflectionError> {
        self.context.read_property::<P>()
    }
    pub fn set_property<P: Property>(&self, value: Arc<P::Value>) -> Result<bool, ReflectionError> {
        self.context.write_property::<P>(value)
    }
}
pub trait ReflectionExt {
    fn accessor<P: Property>(
        &self,
        accessor: Accessor<P>,
    ) -> Result<ServicePublication<Accessor<P>>, ResourceError>;
    fn mixin_service<P: Property, S: Service>(
        &self,
        get: impl Fn(&S, Context) -> Result<Arc<P::Value>, ReflectionError> + Send + Sync + 'static,
    ) -> Result<ServicePublication<Accessor<P>>, ResourceError>;
    fn mixin_object<P: Property, T: Send + Sync + 'static>(
        &self,
        source: Arc<T>,
        get: impl Fn(&T, Context) -> Result<Arc<P::Value>, ReflectionError> + Send + Sync + 'static,
    ) -> Result<ServicePublication<Accessor<P>>, ResourceError>;
}
impl ReflectionExt for PluginRunContext {
    fn accessor<P: Property>(
        &self,
        accessor: Accessor<P>,
    ) -> Result<ServicePublication<Accessor<P>>, ResourceError> {
        self.provide(Arc::new(accessor))
    }
    fn mixin_service<P: Property, S: Service>(
        &self,
        get: impl Fn(&S, Context) -> Result<Arc<P::Value>, ReflectionError> + Send + Sync + 'static,
    ) -> Result<ServicePublication<Accessor<P>>, ResourceError> {
        self.accessor(Accessor::<P>::readonly(move |caller| {
            let source = caller.lease::<S>()?;
            source.call(|service| get(service, caller))
        }))
    }
    fn mixin_object<P: Property, T: Send + Sync + 'static>(
        &self,
        source: Arc<T>,
        get: impl Fn(&T, Context) -> Result<Arc<P::Value>, ReflectionError> + Send + Sync + 'static,
    ) -> Result<ServicePublication<Accessor<P>>, ResourceError> {
        self.accessor(Accessor::<P>::readonly(move |caller| get(&source, caller)))
    }
}
