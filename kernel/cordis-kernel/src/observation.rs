//! 运行时事实和日志的只读、尽力分发。

use crate::{FiberId, FiberSnapshot};
use std::{
    collections::BTreeMap,
    error::Error,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::runtime::Handle;

pub type ObservationCallbackError = Box<dyn Error + Send + Sync>;
type ObserverFuture = Pin<Box<dyn Future<Output = Result<(), ObservationCallbackError>> + Send>>;
type Observer = dyn Fn(Arc<ObservationRecord>) -> ObserverFuture + Send + Sync;

tokio::task_local! {
    static DISPATCH_PATH: Vec<Weak<ObservationInner>>;
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObservationTopic {
    Fiber,
    Service,
    Listener,
    Dispatch,
    Log,
}

#[derive(Clone, Debug)]
pub enum ObservationKind {
    FiberAdmitted {
        fiber_id: FiberId,
        plugin_name: Arc<str>,
    },
    FiberStateChanged(FiberSnapshot),
    FiberRemoved {
        fiber_id: FiberId,
    },
    ServiceVisibility {
        name: Arc<str>,
        visible: bool,
    },
    ListenerRegistration {
        event: Arc<str>,
        registered: bool,
    },
    DispatchCompleted {
        event: Arc<str>,
        succeeded: bool,
    },
    Log {
        level: LogLevel,
        channel: Arc<str>,
        message: Arc<str>,
    },
}

impl ObservationKind {
    pub fn topic(&self) -> ObservationTopic {
        match self {
            Self::FiberAdmitted { .. } | Self::FiberStateChanged(_) | Self::FiberRemoved { .. } => {
                ObservationTopic::Fiber
            }
            Self::ServiceVisibility { .. } => ObservationTopic::Service,
            Self::ListenerRegistration { .. } => ObservationTopic::Listener,
            Self::DispatchCompleted { .. } => ObservationTopic::Dispatch,
            Self::Log { .. } => ObservationTopic::Log,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ObservationRecord {
    /// 仅在本 Runtime 内标识发布顺序，异步送达可以乱序。
    pub sequence: u64,
    pub kind: ObservationKind,
}

#[derive(Clone, Debug, Default)]
pub enum ObservationFilter {
    #[default]
    All,
    Topic(ObservationTopic),
    Log {
        channel: Option<Arc<str>>,
        minimum: LogLevel,
    },
}

impl ObservationFilter {
    fn matches(&self, kind: &ObservationKind) -> bool {
        match self {
            Self::All => true,
            Self::Topic(topic) => kind.topic() == *topic,
            Self::Log { channel, minimum } => match kind {
                ObservationKind::Log {
                    level,
                    channel: current,
                    ..
                } => {
                    *level >= *minimum && channel.as_ref().is_none_or(|channel| channel == current)
                }
                _ => false,
            },
        }
    }
}

struct Subscriber {
    filter: ObservationFilter,
    observer: Arc<Observer>,
}

struct ObservationInner {
    executor: Handle,
    sequence: AtomicU64,
    next_subscriber: AtomicU64,
    subscribers: Mutex<BTreeMap<u64, Subscriber>>,
}

#[derive(Clone)]
pub struct ObservationHub(Arc<ObservationInner>);

impl ObservationHub {
    pub fn new(executor: Handle) -> Self {
        Self(Arc::new(ObservationInner {
            executor,
            sequence: AtomicU64::new(0),
            next_subscriber: AtomicU64::new(0),
            subscribers: Mutex::new(BTreeMap::new()),
        }))
    }

    pub fn subscribe<F, Fut>(
        &self,
        filter: ObservationFilter,
        observer: F,
    ) -> ObservationSubscription
    where
        F: Fn(Arc<ObservationRecord>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), ObservationCallbackError>> + Send + 'static,
    {
        let id = self.0.next_subscriber.fetch_add(1, Ordering::Relaxed);
        let subscriber = Subscriber {
            filter,
            observer: Arc::new(move |record| Box::pin(observer(record))),
        };
        self.0.subscribers.lock().unwrap().insert(id, subscriber);
        ObservationSubscription {
            hub: Arc::downgrade(&self.0),
            id,
        }
    }

    pub fn log(&self, level: LogLevel, channel: impl Into<Arc<str>>, message: impl Into<Arc<str>>) {
        self.publish(ObservationKind::Log {
            level,
            channel: channel.into(),
            message: message.into(),
        });
    }

    pub(crate) fn publish(&self, kind: ObservationKind) {
        self.try_publish(kind);
    }

    fn try_publish(&self, kind: ObservationKind) -> bool {
        let current = Arc::downgrade(&self.0);
        let mut path = DISPATCH_PATH.try_with(Clone::clone).unwrap_or_default();
        // 观察者可调用其他运行时的接口，同一路径再次到达当前 Runtime 时停止递归导出。
        if path.iter().any(|previous| Weak::ptr_eq(previous, &current)) {
            return false;
        }
        path.push(current);

        let sequence = self.0.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let observers: Vec<_> = self
            .0
            .subscribers
            .lock()
            .unwrap()
            .values()
            .filter(|subscriber| subscriber.filter.matches(&kind))
            .map(|subscriber| subscriber.observer.clone())
            .collect();
        let record = Arc::new(ObservationRecord { sequence, kind });
        // 各导出独立调度，慢回调、回调错误或 panic 都不会阻止其他导出。
        for observer in observers {
            let record = record.clone();
            self.0
                .executor
                .spawn(DISPATCH_PATH.scope(path.clone(), async move {
                    let _ = observer(record).await;
                }));
        }
        true
    }
}

pub struct ObservationSubscription {
    hub: Weak<ObservationInner>,
    id: u64,
}

impl ObservationSubscription {
    /// 显式撤销注册。已经取得分发快照的观察回调可以完成。
    pub fn unsubscribe(&self) -> bool {
        let Some(hub) = self.hub.upgrade() else {
            return false;
        };
        let removed = hub.subscribers.lock().unwrap().remove(&self.id);
        // 回调捕获值的析构也属于用户代码，必须在锁外发生。
        removed.is_some()
    }
}

#[cfg(test)]
#[path = "../tests/unit/observation/tests.rs"]
mod tests;
