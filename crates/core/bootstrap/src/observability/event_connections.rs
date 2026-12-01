//! 按传输统计进程内的活动事件连接和累计建立次数。统计与接入决策独立。

use opentelemetry::{KeyValue, metrics::Meter};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

#[cfg(test)]
use futures_util::{Stream, StreamExt};

mod backlog;
pub(crate) use backlog::EventBacklog;

static CONNECTIONS: Connections = Connections::new();

#[derive(Clone, Copy)]
pub(crate) enum Transport {
    Sse,
    NativeWebSocket,
    BrowserWebSocket,
}

impl Transport {
    const ALL: [Self; 3] = [Self::Sse, Self::NativeWebSocket, Self::BrowserWebSocket];

    fn attributes(self) -> [KeyValue; 1] {
        let name = match self {
            Self::Sse => "sse",
            Self::NativeWebSocket => "native_websocket",
            Self::BrowserWebSocket => "browser_websocket",
        };
        [KeyValue::new("transport", name)]
    }
}

struct Counts {
    active: AtomicI64,
    opened: AtomicU64,
}

struct Connections([Counts; Transport::ALL.len()]);

impl Connections {
    const fn new() -> Self {
        Self(
            [const {
                Counts {
                    active: AtomicI64::new(0),
                    opened: AtomicU64::new(0),
                }
            }; Transport::ALL.len()],
        )
    }

    fn connect(&'static self, transport: Transport) -> Connection {
        let counts = &self.0[transport as usize];
        // 同一连接内重订沿用租约。只有重新建立连接才累加，断开只减少活动数。
        counts.opened.fetch_add(1, Ordering::Relaxed);
        counts.active.fetch_add(1, Ordering::Relaxed);
        Connection {
            active: &counts.active,
            cursor: None,
        }
    }

    fn install(&'static self, meter: &Meter) {
        let _ = meter
            .i64_observable_up_down_counter("codeagent.events.active_connections")
            .with_unit("{connection}")
            .with_callback(move |observer| {
                for transport in Transport::ALL {
                    observer.observe(
                        self.0[transport as usize].active.load(Ordering::Relaxed),
                        &transport.attributes(),
                    );
                }
            })
            .build();
        let _ = meter
            .u64_observable_counter("codeagent.events.connections_opened")
            .with_unit("{connection}")
            .with_callback(move |observer| {
                for transport in Transport::ALL {
                    observer.observe(
                        self.0[transport as usize].opened.load(Ordering::Relaxed),
                        &transport.attributes(),
                    );
                }
            })
            .build();
    }
}

#[must_use]
pub(crate) struct Connection {
    active: &'static AtomicI64,
    cursor: Option<backlog::CursorLease>,
}

impl Connection {
    pub(crate) fn durable_sent(&self, sequence: i64) {
        if let Some(cursor) = &self.cursor {
            cursor.advance(sequence);
        }
    }

    pub(crate) fn subscription_rebased(&self, sequence: i64) {
        if let Some(cursor) = &self.cursor {
            cursor.rebase(sequence);
        }
    }

    #[cfg(test)]
    fn bind_stream<S: Stream>(self, stream: S) -> impl Stream<Item = S::Item> {
        stream.map(move |item| {
            // Guard 随响应体释放，即使客户端在首次读取前已经断开。
            let _connection = &self;
            item
        })
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(crate) fn connect(
    transport: Transport,
    backlog: Option<&EventBacklog>,
    session: &str,
    start: i64,
) -> Connection {
    let mut connection = CONNECTIONS.connect(transport);
    connection.cursor = backlog.and_then(|backlog| backlog.track(transport, session, start));
    connection
}

pub(super) fn install(meter: &Meter) {
    CONNECTIONS.install(meter);
}

#[cfg(test)]
#[path = "../../tests/unit/observability/event_connections/tests.rs"]
mod tests;
