//! SSE 流适配器：转换 + 路由 + 编码 + 生命周期。
//!
//! 流程：先订阅开窗（订阅先于一切，之后的新事件必在实时流中）→ 推送
//! `server.connected{epoch}` → 实时循环（全局广播 + per-session 定向通道 + 心跳）。
//! 恢复由客户端拉权威快照完成，本流不做回放；广播或定向通道 Lagged 时
//! 推 `server.stream_reset` 信号触发快照对齐。

use super::{
    encode,
    routing::{EventRouting, matches_global, matches_instance},
    transform,
};
use axum::response::sse::{Event as SseEvent, Sse};
use core_contracts::sse_event::ServerEvent;
use futures_util::{Future, FutureExt, Stream, stream};
use sdk_integration_contracts::services::sse_event::SseEventBusService;
use std::{io, pin::Pin, time::Duration};
use tokio::{
    sync::broadcast::{Receiver, error::RecvError},
    time::{Instant, interval_at},
};

/// 默认心跳间隔（毫秒）。
pub const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 15_000;
/// 单流连续事件转换失败阈值：达到即判结构性错误断流。
const MAX_CONSECUTIVE_EVENT_ERRORS: u32 = 10;

const TARGET: &str = "codeagent_sse_event_bus";

/// 外部终止信号：任一触发即结束流（服务停机、Edge 退役等）。
/// 组合根把多个信号合成一个 Future 注入，插件不感知具体信号源。
pub type Termination = Pin<Box<dyn Future<Output = ()> + Send>>;

/// SSE 流创建参数。含一次性终止信号 Future，不可克隆。
#[derive(Default)]
pub struct SseStreamOptions {
    /// 实例级流的路由参数；全局级流忽略 directory 过滤。
    pub routing: EventRouting,
    /// 心跳间隔；`None` 使用默认值。
    pub heartbeat_interval: Option<Duration>,
    /// 外部终止信号：触发后服务端主动收流（优雅停机不等待空闲 SSE）。
    pub termination: Option<Termination>,
}

impl SseStreamOptions {
    fn heartbeat_interval(&self) -> Duration {
        self.heartbeat_interval
            .unwrap_or(Duration::from_millis(DEFAULT_HEARTBEAT_INTERVAL_MS))
    }
}

/// 创建实例级 SSE 流（扁平格式 `{ id, type, properties }`，directory 硬过滤）。
pub fn create_instance_sse_stream(
    bus: SseEventBusService,
    options: SseStreamOptions,
) -> Sse<impl Stream<Item = Result<SseEvent, io::Error>>> {
    Sse::new(open_stream(bus, options, false))
}

/// 创建全局级 SSE 流（嵌套格式 `{ directory, payload: { id, type, properties } }`）。
pub fn create_global_sse_stream(
    bus: SseEventBusService,
    options: SseStreamOptions,
) -> Sse<impl Stream<Item = Result<SseEvent, io::Error>>> {
    Sse::new(open_stream(bus, options, true))
}

struct StreamingSubscription {
    session_id: String,
    receiver: Receiver<ServerEvent>,
}

#[derive(PartialEq)]
enum StreamEnd {
    ClientAborted,
    ConsumerCancelled,
    ServerShutdown,
    StructuralError,
}

struct SseStreamState {
    _observation: core_contracts::sse_event::EventRegistration,
    bus: SseEventBusService,
    routing: EventRouting,
    global: bool,
    live: Receiver<ServerEvent>,
    streaming: Option<StreamingSubscription>,
    heartbeat: tokio::time::Interval,
    heartbeat_interval: Duration,
    termination: Option<Termination>,
    retirement: tokio::sync::watch::Receiver<bool>,
    connected: bool,
    consecutive_errors: u32,
    finished: bool,
    end_reason: StreamEnd,
    started_at: Instant,
}

fn open_stream(
    bus: SseEventBusService,
    options: SseStreamOptions,
    global: bool,
) -> impl Stream<Item = Result<SseEvent, io::Error>> {
    let heartbeat_interval = options.heartbeat_interval();
    // 先订阅开窗：订阅先于一切；客户端恢复时"先订阅再拉快照"的缝合依赖这一开窗。
    let live = bus.subscribe();
    let streaming = options.routing.session_id.as_ref().map(|session_id| {
        let receiver = bus.subscribe_streaming(session_id);
        StreamingSubscription {
            session_id: session_id.clone(),
            receiver,
        }
    });
    tracing::info!(
        target: TARGET,
        scope = if global { "global" } else { "instance" },
        directory = options.routing.directory.as_deref().unwrap_or_default(),
        epoch = bus.epoch(),
        heartbeat_interval_ms = heartbeat_interval.as_millis() as u64,
        "sse_stream_connected"
    );
    let state = SseStreamState {
        _observation: bus.stream_registration(),
        retirement: bus.retirement(),
        bus,
        routing: options.routing,
        global,
        live,
        streaming,
        heartbeat: interval_at(Instant::now() + heartbeat_interval, heartbeat_interval),
        heartbeat_interval,
        termination: options.termination,
        connected: false,
        consecutive_errors: 0,
        finished: false,
        end_reason: StreamEnd::ClientAborted,
        started_at: Instant::now(),
    };
    stream::unfold(state, |mut state| async move {
        let frame = state.next_frame().await;
        frame.map(|frame| (frame, state))
    })
}

impl Drop for SseStreamState {
    fn drop(&mut self) {
        if let Some(subscription) = self.streaming.take() {
            // 先释放 Receiver 再退订，空通道才能被清理。
            drop(subscription.receiver);
            self.bus.unsubscribe_streaming(&subscription.session_id);
        }
        tracing::info!(
            target: TARGET,
            scope = if self.global { "global" } else { "instance" },
            directory = self.routing.directory.as_deref().unwrap_or_default(),
            uptime_ms = self.started_at.elapsed().as_millis() as u64,
            reason = match self.end_reason {
                StreamEnd::ClientAborted => "client_aborted",
                StreamEnd::ConsumerCancelled => "consumer_cancel",
                StreamEnd::ServerShutdown => "server_shutdown",
                StreamEnd::StructuralError => "structural_error",
            },
            "sse_stream_disconnected"
        );
    }
}

impl SseStreamState {
    fn stop_requested(&mut self) -> bool {
        self.bus.is_retired()
            || *self.retirement.borrow()
            || self
                .termination
                .as_mut()
                .is_some_and(|signal| signal.as_mut().now_or_never().is_some())
    }

    async fn next_frame(&mut self) -> Option<Result<SseEvent, io::Error>> {
        loop {
            if self.finished {
                return None;
            }
            if self.stop_requested() {
                self.finished = true;
                self.end_reason = StreamEnd::ServerShutdown;
                return None;
            }
            if !self.connected {
                self.connected = true;
                let epoch = self.bus.epoch();
                match self.frame(encode::connected(&epoch)) {
                    Frame::Yield(item) => return Some(item),
                    Frame::Skip => continue,
                    Frame::End => return None,
                }
            }
            // 实时循环。分支 future 借用存活于整个 select 块，因此帧编码在块内
            // 产出、计数与收尾在块外执行。
            enum LiveFrame {
                Skip,
                End(StreamEnd),
                Encoded(encode::EncodeResult),
            }
            let outcome: LiveFrame = {
                let live = &mut self.live;
                let streaming = &mut self.streaming;
                let heartbeat = &mut self.heartbeat;
                let termination = &mut self.termination;
                let retirement = &mut self.retirement;
                tokio::select! {
                    biased;
                    _ = retirement.changed() => {
                        LiveFrame::End(StreamEnd::ServerShutdown)
                    }
                    _ = wait_termination(termination), if termination.is_some() => {
                        LiveFrame::End(StreamEnd::ServerShutdown)
                    }
                    _ = heartbeat.tick() => {
                        let interval_ms = self.heartbeat_interval.as_millis() as u64;
                        LiveFrame::Encoded(encode::heartbeat(interval_ms))
                    }
                    result = live.recv() => match result {
                        Ok(event) => {
                            if transform::is_transport_event(&event.event_type) {
                                LiveFrame::Skip
                            } else {
                                let passes = if self.global {
                                    matches_global(&event) && matches_instance(&event, &self.routing)
                                } else {
                                    matches_instance(&event, &self.routing)
                                };
                                if passes {
                                    LiveFrame::Encoded(if self.global {
                                        encode::global_event(&event)
                                    } else {
                                        encode::data_event(&event)
                                    })
                                } else {
                                    LiveFrame::Skip
                                }
                            }
                        }
                        Err(RecvError::Lagged(missed)) => {
                            self.bus.note_lag();
                            // 消费太慢：不再静默吞掉，推重置信号让客户端拉快照。
                            tracing::warn!(target: TARGET, missed, "sse_broadcast_lagged");
                            LiveFrame::Encoded(encode::stream_reset(
                                "lagging_receiver",
                                &self.bus.current_event_id(),
                            ))
                        }
                        Err(RecvError::Closed) => LiveFrame::End(StreamEnd::ConsumerCancelled),
                    },
                    result = recv_streaming(streaming), if streaming.is_some() => match result {
                        Ok(event) => {
                            if matches_instance(&event, &self.routing) {
                                LiveFrame::Encoded(encode::data_event(&event))
                            } else { LiveFrame::Skip }
                        }
                        Err(RecvError::Lagged(missed)) => {
                            self.bus.note_lag();
                            // 定向通道落后同样触发快照对齐：被丢的 message.part.updated
                            // 就是 part 终态本身，静默丢会冻结消息。
                            tracing::warn!(target: TARGET, missed, "sse_streaming_lagged");
                            LiveFrame::Encoded(encode::stream_reset(
                                "streaming_lagged",
                                &self.bus.current_event_id(),
                            ))
                        }
                        Err(RecvError::Closed) => {
                            *streaming = None;
                            LiveFrame::Skip
                        }
                    },
                }
            };
            match outcome {
                LiveFrame::Skip => continue,
                LiveFrame::End(reason) => {
                    self.finished = true;
                    self.end_reason = reason;
                    return None;
                }
                LiveFrame::Encoded(result) => match self.frame(result) {
                    Frame::Yield(item) => return Some(item),
                    Frame::Skip => continue,
                    Frame::End => return None,
                },
            }
        }
    }

    /// 编码一帧：失败按单条事件转换失败计数、跳过该事件（不产生帧），
    /// 连续达阈值才判结构性错误断流。
    fn frame(&mut self, result: encode::EncodeResult) -> Frame {
        match result {
            Ok(event) => {
                self.consecutive_errors = 0;
                Frame::Yield(Ok(event))
            }
            Err(error) => {
                self.consecutive_errors += 1;
                tracing::warn!(
                    target: TARGET,
                    attempt = self.consecutive_errors,
                    threshold = MAX_CONSECUTIVE_EVENT_ERRORS,
                    %error,
                    "sse_event_transform_failed"
                );
                if self.consecutive_errors >= MAX_CONSECUTIVE_EVENT_ERRORS {
                    self.finished = true;
                    self.end_reason = StreamEnd::StructuralError;
                    Frame::End
                } else {
                    // 跳过该事件（不产出帧），不断流。
                    Frame::Skip
                }
            }
        }
    }
}

/// 一帧编码的处置结果：产出 / 跳过（取下一帧）/ 终止流。
enum Frame {
    Yield(Result<SseEvent, io::Error>),
    Skip,
    End,
}

async fn recv_streaming(
    streaming: &mut Option<StreamingSubscription>,
) -> Result<ServerEvent, RecvError> {
    match streaming.as_mut() {
        Some(subscription) => subscription.receiver.recv().await,
        None => std::future::pending().await,
    }
}

async fn wait_termination(termination: &mut Option<Termination>) {
    match termination.as_mut() {
        Some(signal) => signal.await,
        None => std::future::pending().await,
    }
}
