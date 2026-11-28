//! Framework scenarios for the fixed DSH Gateway/Remote context contract.
//! Transport authentication and the QR/pairing business are outside this test.
use cordis_rs::{
    Context, FiberHandle, GenerationCancellation, PluginRunContext, PreparedPlugin, ResourceGroup,
    Runtime, Service, ServiceLookupError, TraceContext, get_traceable,
    sdk::{Accessor, FunctionPlugin, Property, PropertyContextExt, ReflectionExt},
};
use futures_util::{StreamExt, stream::BoxStream};
use std::{
    collections::VecDeque,
    convert::Infallible,
    sync::{Arc, Mutex},
};

struct Request {
    namespace: &'static str,
    method: &'static str,
    args: Vec<u8>,
}
struct Invocation {
    request: Request,
    service: &'static str,
    owner: bool,
    signal: GenerationCancellation,
    uplink_window: usize,
    uplink: Mutex<Option<VecDeque<u8>>>,
}
impl Invocation {
    fn take_uplink(&self) -> Result<BoxStream<'static, u8>, &'static str> {
        let values = self.uplink.lock().unwrap().take().ok_or("already taken")?;
        Ok(futures_util::stream::unfold(
            (values, self.signal.clone()),
            |(mut values, signal)| async move {
                if signal.is_cancelled() {
                    return None;
                }
                values.pop_front().map(|value| (value, (values, signal)))
            },
        )
        .boxed())
    }
}
struct CurrentInvocation;
impl Property for CurrentInvocation {
    const NAME: &'static str = "invocation";
    type Value = Option<Arc<Invocation>>;
}
struct RemoteMethods;
impl Service for RemoteMethods {
    const NAME: &'static str = "remoteConnection";
}
impl RemoteMethods {
    fn owner_only(&self, trace: &TraceContext) -> Result<&'static str, &'static str> {
        let invocation = trace
            .caller()
            .extension::<Invocation>()
            .ok_or("owner required")?;
        if !invocation.owner {
            return Err("owner required");
        }
        Ok(invocation.request.method)
    }
}

async fn scope(root: &Context) -> (FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let fiber = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("carrier", move |ctx: PluginRunContext, _: Arc<()>| {
                    *out.lock().unwrap() = Some(ctx);
                    async { Ok::<_, Infallible>(()) }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let ctx = saved.lock().unwrap().take().unwrap();
    (fiber, ctx)
}
fn request(
    ctx: &PluginRunContext,
    method: &'static str,
    owner: bool,
    bytes: Vec<u8>,
) -> (Context, ResourceGroup) {
    let resources = ctx.new_resource_group(method).unwrap();
    let caller = ctx.with_extension(Invocation {
        request: Request {
            namespace: "remoteConnection",
            method,
            args: bytes.clone(),
        },
        service: RemoteMethods::NAME,
        owner,
        signal: resources.cancellation(),
        uplink_window: 32,
        uplink: Mutex::new(Some(bytes.into())),
    });
    (caller.context().clone(), resources)
}

#[tokio::test]
async fn nullable_base_accessor_and_request_shadow_are_distinct_and_do_not_leak() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, ctx) = scope(&root).await;
    ctx.accessor(Accessor::<CurrentInvocation>::readonly(|caller| {
        Ok(Arc::new(caller.extension::<Invocation>()))
    }))
    .unwrap();
    assert!(root.read_property::<CurrentInvocation>().unwrap().is_none());
    let (first, first_resources) = request(&ctx, "status", true, vec![1, 2]);
    let (second, second_resources) = request(&ctx, "cancel", false, vec![3]);
    let read = first.read_property::<CurrentInvocation>().unwrap();
    let invocation = read.as_ref().as_ref().unwrap();
    assert_eq!(invocation.request.namespace, "remoteConnection");
    assert_eq!(invocation.request.method, "status");
    assert_eq!(invocation.request.args, [1, 2]);
    assert_eq!(invocation.service, RemoteMethods::NAME);
    assert!(invocation.owner);
    assert_eq!(invocation.uplink_window, 32);
    assert!(!invocation.signal.is_cancelled());
    assert_eq!(
        second
            .read_property::<CurrentInvocation>()
            .unwrap()
            .as_ref()
            .as_ref()
            .unwrap()
            .request
            .method,
        "cancel"
    );
    assert!(root.read_property::<CurrentInvocation>().unwrap().is_none());
    assert!(ctx.extension::<Invocation>().is_none());
    first_resources.close().await.unwrap();
    second_resources.close().await.unwrap();
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn service_rebinding_keeps_owner_checks_and_async_callers_isolated() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, ctx) = scope(&root).await;
    ctx.publish(Arc::new(RemoteMethods)).unwrap();
    let definition = ctx.with_extension(String::from("host-definition"));
    let target = root
        .service_ref::<RemoteMethods>()
        .unwrap()
        .trace(definition.context().clone());
    assert_eq!(
        target
            .call(|service, trace| service.owner_only(trace))
            .unwrap(),
        Err("owner required")
    );
    let (a, ga) = request(&ctx, "create", true, vec![1]);
    let (b, gb) = request(&ctx, "decidePairing", false, vec![2]);
    let a = get_traceable(&a, &target);
    let b = get_traceable(&b, &target);
    let work = |service: Arc<RemoteMethods>, trace: TraceContext| async move {
        tokio::task::yield_now().await;
        assert_eq!(
            &**trace.definition().extension::<String>().unwrap(),
            "host-definition"
        );
        let nested = trace.caller().with_extension(7_u32);
        assert!(Arc::ptr_eq(
            &trace.caller().extension::<Invocation>().unwrap(),
            &nested.extension::<Invocation>().unwrap()
        ));
        service.owner_only(&trace)
    };
    let (first, second) = tokio::join!(a.call_async(work), b.call_async(work));
    assert_eq!(first.unwrap(), Ok("create"));
    assert_eq!(second.unwrap(), Err("owner required"));
    ga.close().await.unwrap();
    gb.close().await.unwrap();
    owner.dispose().await.unwrap();
    assert!(matches!(
        a.call(|_, _| ()),
        Err(ServiceLookupError::InactiveContext)
    ));
}

#[tokio::test]
async fn uplink_is_once_per_call_and_cancelling_one_request_does_not_cancel_another() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, ctx) = scope(&runtime.context()).await;
    let (a, ga) = request(&ctx, "upload-a", true, vec![1, 2]);
    let (b, gb) = request(&ctx, "upload-b", true, vec![8, 9]);
    let a = a.extension::<Invocation>().unwrap();
    let b = b.extension::<Invocation>().unwrap();
    let mut stream = a.take_uplink().unwrap();
    assert_eq!(stream.next().await, Some(1));
    assert!(a.take_uplink().is_err());
    ga.close().await.unwrap();
    assert!(a.signal.is_cancelled());
    assert_eq!(stream.next().await, None);
    assert!(!b.signal.is_cancelled());
    assert_eq!(b.take_uplink().unwrap().collect::<Vec<_>>().await, [8, 9]);
    gb.close().await.unwrap();
    owner.dispose().await.unwrap();
}
