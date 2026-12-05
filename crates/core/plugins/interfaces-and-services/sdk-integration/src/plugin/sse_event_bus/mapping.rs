//! 领域事件映射：白名单订阅、投影、trailing-edge 限速与恐慌隔离。
//!
//! 映射由组合根静态声明（`EventMapping`），经组件装配注册为 Cordis 全局监听。
//! 领域事件自带路由上下文（监听路径零查询）；投影决定目标通知类型与载荷；
//! 限速只合并窗口内中间态，窗口末必发最新一条。

use super::routing::GLOBAL_EVENT_TYPES;
use super::service::{MappingDrop, SseEventBusService};
use cordis_plugin_sdk::{Event, Listener, ListenerOptions, PluginRunContext};
use core_contracts::sse_event::{EventAppendError, EventAppendInput};
use std::{
    collections::HashMap,
    marker::PhantomData,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const TARGET: &str = "codeagent_sse_event_bus";
/// 无会话通知的限速分桶键。
const GLOBAL_BUCKET: &str = "__global__";

/// 通知范围：会话内可携带目录；纯全局类型必须已登记 `GLOBAL_EVENT_TYPES`。
pub enum NotificationScope {
    Session {
        session_id: String,
        directory: Option<String>,
    },
    Global,
}

/// 投影产物：目标通知类型与幂等状态通告载荷。
pub struct Notification {
    /// 目标通知类型（由投影决定；词汇治理收口在映射表）。
    pub event_type: &'static str,
    pub scope: NotificationScope,
    pub parent_session_id: Option<String>,
    /// 幂等状态通告：业务标识 + 当前状态/版本。
    pub payload: serde_json::Value,
}

/// 领域事件参数到通知的投影函数。
type Projection<E: Event> = Arc<dyn Fn(&<E as Event>::Args) -> Option<Notification> + Send + Sync>;

/// 一条领域事件 → 通知的映射声明（组合根静态声明）。
pub struct EventMapping<E>
where
    E: Event<Output = ()>,
{
    /// 映射名（观测计数与日志属性用）。
    pub name: &'static str,
    /// 每(映射,会话)最小发射间隔；`None` 不限。窗口内仅丢弃中间态，
    /// 窗口末必发最新一条（trailing-edge）——末条状态迁移永不丢。
    pub min_interval: Option<Duration>,
    /// 投影：领域事件 → 通知；返回 `None` 表示本条过滤。
    pub project: Projection<E>,
    event: PhantomData<fn() -> E>,
}

impl<E> Clone for EventMapping<E>
where
    E: Event<Output = ()>,
{
    fn clone(&self) -> Self {
        Self {
            name: self.name,
            min_interval: self.min_interval,
            project: self.project.clone(),
            event: PhantomData,
        }
    }
}

impl<E> EventMapping<E>
where
    E: Event<Output = ()>,
{
    /// 新建映射声明。
    pub fn new(
        name: &'static str,
        min_interval: Option<Duration>,
        project: impl Fn(&E::Args) -> Option<Notification> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name,
            min_interval,
            project: Arc::new(project),
            event: PhantomData,
        }
    }

    /// 注册为 Cordis 全局监听：恐慌隔离 → 投影 → trailing-edge 限速 → 通知入总线。
    fn register(
        &self,
        context: &PluginRunContext,
        bus: &SseEventBusService,
    ) -> Result<(), std::io::Error> {
        let bus = bus.clone();
        let throttler = self
            .min_interval
            .map(|interval| Arc::new(Throttler::new(interval)));
        let project = self.project.clone();
        let name = self.name;
        context
            .on(
                Listener::<E>::observer(move |_, args| {
                    let bus = bus.clone();
                    let throttler = throttler.clone();
                    let project = project.clone();
                    async move {
                        let notification =
                            match catch_unwind(AssertUnwindSafe(|| project(&args))) {
                                Ok(Some(notification)) => notification,
                                Ok(None) => {
                                    bus.note_mapping_drop(MappingDrop::Filtered);
                                    return Ok(());
                                }
                                Err(_) => {
                                    bus.note_mapping_drop(MappingDrop::Panicked);
                                    tracing::warn!(target: TARGET, mapping = name, "event_listener_panicked");
                                    return Ok(());
                                }
                            };
                        let Some(input) = to_input(notification) else {
                            bus.note_mapping_drop(MappingDrop::InvalidContext);
                            return Ok(());
                        };
                        let Some(throttler) = throttler else {
                            publish(&bus, input);
                            return Ok(());
                        };
                        match throttler.admit(&input) {
                            Admission::Emit(input) => publish(&bus, input),
                            Admission::Deferred { bucket, deadline } => {
                                if let Some(deadline) = deadline {
                                    let bus = bus.clone();
                                    let throttler = throttler.clone();
                                    tokio::spawn(async move {
                                        tokio::time::sleep_until(deadline).await;
                                        if let Some(input) = throttler.fire(&bucket) {
                                            publish(&bus, input);
                                        }
                                    });
                                }
                            }
                        }
                        Ok(())
                    }
                })
                .options(ListenerOptions::global()),
            )
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}

/// 一条 waterfall 领域事件 → 通知的映射声明。
///
/// waterfall 的监听必须返回事件输出，不能像 observer 一样只旁路消费；这里先发布通知，再把
/// 原参数交给后续处理器，保证压缩主流程的返回值不受事件转发影响。
pub struct WaterfallEventMapping<E>
where
    E: Event,
{
    /// 映射名（观测计数与日志属性用）。
    pub name: &'static str,
    /// 投影：领域事件 → 通知；返回 `None` 表示本条过滤。
    pub project: Projection<E>,
    event: PhantomData<fn() -> E>,
}

impl<E> WaterfallEventMapping<E>
where
    E: Event,
{
    /// 新建 waterfall 映射声明。
    pub fn new(
        name: &'static str,
        project: impl Fn(&E::Args) -> Option<Notification> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name,
            project: Arc::new(project),
            event: PhantomData,
        }
    }

    fn register(
        &self,
        context: &PluginRunContext,
        bus: &SseEventBusService,
    ) -> Result<(), std::io::Error> {
        let bus = bus.clone();
        let project = self.project.clone();
        let name = self.name;
        context
            .on(Listener::<E>::around(move |_, args, next| {
                let bus = bus.clone();
                let project = project.clone();
                Box::pin(async move {
                    let notification = match catch_unwind(AssertUnwindSafe(|| project(&args))) {
                        Ok(Some(notification)) => Some(notification),
                        Ok(None) => {
                            bus.note_mapping_drop(MappingDrop::Filtered);
                            None
                        }
                        Err(_) => {
                            bus.note_mapping_drop(MappingDrop::Panicked);
                            tracing::warn!(
                                target: TARGET,
                                mapping = name,
                                "event_listener_panicked"
                            );
                            None
                        }
                    };
                    let output = next.run(args).await?;
                    if let Some(notification) = notification {
                        if let Some(input) = to_input(notification) {
                            publish(&bus, input);
                        } else {
                            bus.note_mapping_drop(MappingDrop::InvalidContext);
                        }
                    }
                    Ok(output)
                })
            })
            .options(ListenerOptions::global()))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}

/// 擦除事件类型参数的映射（组件装配参数）。
#[derive(Clone)]
pub struct ErasedMapping {
    register: Arc<
        dyn Fn(&PluginRunContext, &SseEventBusService) -> Result<(), std::io::Error> + Send + Sync,
    >,
}

impl<E> From<EventMapping<E>> for ErasedMapping
where
    E: Event<Output = ()>,
{
    fn from(mapping: EventMapping<E>) -> Self {
        Self {
            register: Arc::new(move |context, bus| mapping.register(context, bus)),
        }
    }
}

impl<E> From<WaterfallEventMapping<E>> for ErasedMapping
where
    E: Event,
{
    fn from(mapping: WaterfallEventMapping<E>) -> Self {
        Self {
            register: Arc::new(move |context, bus| mapping.register(context, bus)),
        }
    }
}

impl ErasedMapping {
    /// 注册映射对应的 Cordis 监听。
    pub fn register(
        &self,
        context: &PluginRunContext,
        bus: &SseEventBusService,
    ) -> Result<(), std::io::Error> {
        (self.register)(context, bus)
    }
}

/// 通知 → 总线输入。会话内通知携带路由上下文；纯全局类型未登记白名单时拒绝。
fn to_input(notification: Notification) -> Option<EventAppendInput> {
    let Notification {
        event_type,
        scope,
        parent_session_id,
        mut payload,
    } = notification;
    let session_id = match scope {
        NotificationScope::Session {
            session_id,
            directory,
        } => {
            if let Some(directory) = directory
                && let serde_json::Value::Object(map) = &mut payload
            {
                map.insert("directory".into(), serde_json::json!(directory));
            }
            Some(session_id)
        }
        NotificationScope::Global => {
            if !GLOBAL_EVENT_TYPES.contains(&event_type) {
                return None;
            }
            None
        }
    };
    Some(EventAppendInput {
        event_type: event_type.to_owned(),
        session_id,
        parent_session_id,
        payload,
    })
}

fn publish(bus: &SseEventBusService, input: EventAppendInput) {
    match bus.append(input) {
        Ok(_) => {}
        Err(EventAppendError::InvalidContext) => bus.note_mapping_drop(MappingDrop::InvalidContext),
        // 总线代次退役：通知丢弃。
        Err(EventAppendError::Retired) => {}
        Err(error) => {
            tracing::warn!(target: TARGET, %error, "event_mapping_dropped");
        }
    }
}

enum Admission {
    /// 窗口已过，立即发射。
    Emit(EventAppendInput),
    /// 窗口内：缓存为最新一条。`deadline` 为 `Some` 时需启动窗口末补发定时器
    /// （首个被限速的事件）；`None` 表示定时器已在途，只需缓存。
    Deferred {
        bucket: String,
        deadline: Option<tokio::time::Instant>,
    },
}

/// trailing-edge 限速器：按(映射,会话)分桶。窗口内仅缓存最新一条，
/// 窗口末必发；首个被限速的事件触发补发定时器。
struct Throttler {
    interval: Duration,
    states: Mutex<HashMap<String, Throttle>>,
}

struct Throttle {
    last_sent: Instant,
    /// 窗口内缓存的最新一条（待窗口末补发）。
    pending: Option<EventAppendInput>,
    /// 是否已有窗口末定时器在途。
    armed: bool,
}

impl Throttler {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            states: Mutex::new(HashMap::new()),
        }
    }

    fn admit(&self, input: &EventAppendInput) -> Admission {
        let bucket = input
            .session_id
            .clone()
            .unwrap_or_else(|| GLOBAL_BUCKET.to_owned());
        let mut states = self
            .states
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let now = Instant::now();
        // 新分桶首条立即发射；已发射过才受窗口约束。
        let mut throttle = match states.entry(bucket.clone()) {
            std::collections::hash_map::Entry::Vacant(vacant) => {
                vacant.insert(Throttle {
                    last_sent: now,
                    pending: None,
                    armed: false,
                });
                return Admission::Emit(input.clone());
            }
            std::collections::hash_map::Entry::Occupied(occupied) => occupied.into_mut(),
        };
        if now.duration_since(throttle.last_sent) >= self.interval {
            throttle.last_sent = now;
            throttle.pending = None;
            return Admission::Emit(input.clone());
        }
        throttle.pending = Some(input.clone());
        Admission::Deferred {
            bucket,
            deadline: if throttle.armed {
                None
            } else {
                throttle.armed = true;
                Some(tokio::time::Instant::from_std(
                    throttle.last_sent + self.interval,
                ))
            },
        }
    }

    /// 窗口末取最新一条补发；无缓存则空转（定时器已在途或已被发射取代）。
    fn fire(&self, bucket: &str) -> Option<EventAppendInput> {
        let mut states = self
            .states
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let throttle = states.get_mut(bucket)?;
        throttle.armed = false;
        let pending = throttle.pending.take();
        if pending.is_some() {
            throttle.last_sent = Instant::now();
        }
        pending
    }
}
#[cfg(test)]
#[path = "../../../tests/unit/plugin/sse_event_bus/mapping.rs"]
mod mapping_tests;
